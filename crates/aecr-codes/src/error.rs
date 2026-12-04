//! Error types for statutory rule pack loading and building compliance evaluation.

use thiserror::Error;

/// Errors returned while loading statutory rule packs or evaluating building compliance.
#[derive(Debug, Error)]
pub enum CodeError {
    /// Statutory JSON rule pack failed structural or threshold validation.
    #[error("invalid statutory rule pack: {0}")]
    InvalidRulePack(String),

    /// Requested jurisdiction identifier or local authority overlay is invalid or unsupported.
    #[error("unsupported jurisdiction configuration: {0}")]
    UnsupportedJurisdiction(String),

    /// Required building metric or geometric parameter is missing, negative, or non-finite.
    #[error("missing or invalid building metric: {0}")]
    MissingBuildingMetric(String),

    /// Error encountered while evaluating a statutory compliance rule.
    #[error("rule evaluation error: {0}")]
    RuleEvalError(String),

    /// JSON rule pack parsing or compliance report serialization error.
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

#[cfg(test)]
mod tests {
    use super::CodeError;

    #[test]
    fn error_variants_format_cleanly() {
        let pack = CodeError::InvalidRulePack("missing office threshold".to_owned());
        assert!(pack.to_string().contains("missing office threshold"));

        let jurisdiction = CodeError::UnsupportedJurisdiction("nyc-dob on iso-baseline".to_owned());
        assert!(jurisdiction.to_string().contains("nyc-dob on iso-baseline"));

        let metric = CodeError::MissingBuildingMetric("ramp run_mm <= 0".to_owned());
        assert!(metric.to_string().contains("ramp run_mm <= 0"));

        let eval = CodeError::RuleEvalError("missing purpose group rule".to_owned());
        assert!(eval.to_string().contains("missing purpose group rule"));

        let json_res: Result<serde_json::Value, _> = serde_json::from_str("{invalid");
        assert!(matches!(
            json_res.map_err(CodeError::from),
            Err(CodeError::Json(_))
        ));
    }
}
