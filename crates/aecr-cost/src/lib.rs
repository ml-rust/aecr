//! Live 5D quantity takeoff and BoM/BQ compiler (SMM2, MyCESMM2, versioned rate books).

use serde::{Deserialize, Serialize};

/// Measurement standard applied when compiling geometry into Bill of Quantities items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MeasurementStandard {
    /// Malaysian Standard Method of Measurement of Building Works (SMM2).
    Smm2,
    /// Malaysian Civil Engineering Standard Method of Measurement (MyCESMM2 / MS 2701).
    MyCesmm2,
}

#[cfg(test)]
mod tests {
    use super::MeasurementStandard;

    #[test]
    fn measurement_standards_are_distinct() {
        assert_ne!(MeasurementStandard::Smm2, MeasurementStandard::MyCesmm2);
    }
}
