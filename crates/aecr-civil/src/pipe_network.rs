//! Gravity stormwater and sanitary pipe network hydraulics, backwater HGL/EGL, and rule checks.
//!
//! The hydraulics live in [`hydr::drainage::sewer`]. This module re-exports its data types and
//! wraps [`PipeNetwork`] so construction and analysis return [`CivilError`].

use std::ops::Deref;

use hydr::drainage::sewer::{self, SewerError};
use serde::{Deserialize, Serialize};

pub use hydr::drainage::sewer::{
    GravityPipe, Manhole, PipeCheckRule, PipeHydraulicResult, PipeNetworkReport, PipeViolation,
    PipeViolationKind,
};

use crate::error::CivilError;

/// Maps a gravity pipe network [`SewerError`] to [`CivilError::InvalidPipeNetwork`].
pub(crate) fn pipe_error(error: SewerError) -> CivilError {
    CivilError::InvalidPipeNetwork(error.to_string())
}

/// Directed acyclic gravity pipe network composed of [`Manhole`] nodes and [`GravityPipe`] edges.
///
/// Wraps [`hydr::drainage::sewer::PipeNetwork`] and dereferences to it, so `manholes` and `pipes`
/// remain readable fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PipeNetwork(sewer::PipeNetwork);

impl Deref for PipeNetwork {
    type Target = sewer::PipeNetwork;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl From<sewer::PipeNetwork> for PipeNetwork {
    fn from(network: sewer::PipeNetwork) -> Self {
        Self(network)
    }
}

impl PipeNetwork {
    /// Constructs and validates a [`PipeNetwork`], verifying unique IDs, valid references,
    /// finite inputs, positive diameters and roughness, and acyclic topology.
    pub fn new(manholes: Vec<Manhole>, pipes: Vec<GravityPipe>) -> Result<Self, CivilError> {
        sewer::PipeNetwork::new(manholes, pipes)
            .map(Self)
            .map_err(pipe_error)
    }

    /// Returns the underlying engine network.
    #[must_use]
    pub fn into_inner(self) -> sewer::PipeNetwork {
        self.0
    }

    /// Solves normal depth, backwater HGL/EGL from the outfalls, and checks every pipe
    /// against `rules`. `outfall_tailwater_m` optionally fixes the HGL (`m`) at outfalls.
    pub fn analyze(
        &self,
        rules: &PipeCheckRule,
        outfall_tailwater_m: Option<f64>,
    ) -> Result<PipeNetworkReport, CivilError> {
        self.0
            .analyze(rules, outfall_tailwater_m)
            .map_err(pipe_error)
    }
}

#[cfg(test)]
mod tests {
    use super::{GravityPipe, Manhole, PipeCheckRule, PipeNetwork};
    use crate::error::CivilError;

    fn manhole(id: &str, invert_m: f64) -> Manhole {
        Manhole {
            id: id.to_owned(),
            rim_elevation_m: invert_m + 3.0,
            invert_elevation_m: invert_m,
            x: 0.0,
            y: 0.0,
            diameter_m: 1.2,
        }
    }

    #[test]
    fn invalid_network_maps_to_civil_pipe_network_error() {
        let pipe = GravityPipe {
            id: "P1".to_owned(),
            from_manhole: "A".to_owned(),
            to_manhole: "MISSING".to_owned(),
            diameter_m: 0.3,
            manning_n: 0.013,
            upstream_invert_m: 1.0,
            downstream_invert_m: 0.5,
            design_flow_m3s: 0.05,
        };
        let result = PipeNetwork::new(vec![manhole("A", 1.0)], vec![pipe]);
        assert!(matches!(result, Err(CivilError::InvalidPipeNetwork(_))));
    }

    #[test]
    fn invalid_rules_map_to_civil_pipe_network_error() -> Result<(), CivilError> {
        let network = PipeNetwork::new(vec![manhole("A", 1.0)], Vec::new())?;
        let rules = PipeCheckRule {
            min_velocity_ms: f64::NAN,
            ..PipeCheckRule::default()
        };
        assert!(matches!(
            network.analyze(&rules, None),
            Err(CivilError::InvalidPipeNetwork(_))
        ));
        Ok(())
    }

    #[test]
    fn serde_is_transparent_over_engine_network() -> Result<(), Box<dyn std::error::Error>> {
        let network = PipeNetwork::new(vec![manhole("A", 1.0)], Vec::new())?;
        let json = serde_json::to_value(&network)?;
        assert!(json.get("manholes").is_some());
        let back: PipeNetwork = serde_json::from_value(json)?;
        assert_eq!(back, network);
        Ok(())
    }
}
