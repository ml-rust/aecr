//! Global, jurisdiction-agnostic sanitary sewerage design: population equivalent routing, peak
//! flow formulas, gravity sewer hydraulics, backdrop detection, schedule tables, and sewage
//! pumping station / rising main sizing.
//!
//! The calculations live in [`hydr::drainage::sewer`]. This module re-exports its data types and
//! wraps [`SewerNetwork`] and [`analyze_pumping_station`] so construction and analysis return
//! [`CivilError`].

use std::ops::Deref;

use hydr::drainage::sewer::{self, SewerError};
use serde::{Deserialize, Serialize};

pub use hydr::drainage::sewer::{
    ManholeInflow, ManholeScheduleRow, PeakFlowFormula, PumpingStationReport, PumpingStationSpec,
    PumpingStationViolation, SewerDesignCode, SewerFlowConfig, SewerNetworkReport, SewerPipe,
    SewerPipeMaterial, SewerPipeScheduleRow, SewerViolation, SewerViolationKind,
};

use crate::error::CivilError;
use crate::pipe_network::Manhole;

/// Maps a sanitary sewer or pumping station [`SewerError`] to [`CivilError::InvalidSewerage`].
fn sewer_error(error: SewerError) -> CivilError {
    CivilError::InvalidSewerage(error.to_string())
}

/// Directed acyclic gravity sanitary sewer network composed of [`Manhole`] nodes,
/// [`SewerPipe`] conduits, and [`ManholeInflow`] tributary loads.
///
/// Wraps [`hydr::drainage::sewer::SewerNetwork`] and dereferences to it, so `manholes`, `pipes`,
/// and `inflows` remain readable fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SewerNetwork(sewer::SewerNetwork);

impl Deref for SewerNetwork {
    type Target = sewer::SewerNetwork;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl From<sewer::SewerNetwork> for SewerNetwork {
    fn from(network: sewer::SewerNetwork) -> Self {
        Self(network)
    }
}

impl SewerNetwork {
    /// Constructs and validates a [`SewerNetwork`], checking manhole/pipe validity, pipe
    /// materials, acyclic topology, and that every inflow references a known manhole.
    pub fn new(
        manholes: Vec<Manhole>,
        pipes: Vec<SewerPipe>,
        inflows: Vec<ManholeInflow>,
    ) -> Result<Self, CivilError> {
        sewer::SewerNetwork::new(manholes, pipes, inflows)
            .map(Self)
            .map_err(sewer_error)
    }

    /// Returns the underlying engine network.
    #[must_use]
    pub fn into_inner(self) -> sewer::SewerNetwork {
        self.0
    }

    /// Routes loads, solves hydraulics, flags backdrops, and evaluates all [`SewerDesignCode`]
    /// compliance rules. `outfall_tailwater_m` optionally fixes the HGL (`m`) at outfalls.
    pub fn analyze(
        &self,
        code: &SewerDesignCode,
        outfall_tailwater_m: Option<f64>,
    ) -> Result<SewerNetworkReport, CivilError> {
        self.0
            .analyze(code, outfall_tailwater_m)
            .map_err(sewer_error)
    }
}

/// Analyzes a sewage pumping station wet well, Hazen-Williams rising main headloss,
/// Total Dynamic Head (`TDH`), hydraulic/motor power (`kW`), and velocity bounds.
pub fn analyze_pumping_station(
    spec: &PumpingStationSpec,
) -> Result<PumpingStationReport, CivilError> {
    sewer::analyze_pumping_station(spec).map_err(sewer_error)
}

#[cfg(test)]
mod tests {
    use super::{
        ManholeInflow, PumpingStationSpec, SewerDesignCode, SewerNetwork, SewerPipe,
        SewerPipeMaterial, analyze_pumping_station,
    };
    use crate::error::CivilError;
    use crate::pipe_network::Manhole;

    fn manhole(id: &str, invert_m: f64) -> Manhole {
        Manhole {
            id: id.to_owned(),
            x: 0.0,
            y: 0.0,
            rim_elevation_m: invert_m + 3.0,
            invert_elevation_m: invert_m,
            diameter_m: 1.2,
        }
    }

    fn pipe(to: &str) -> SewerPipe {
        SewerPipe {
            id: "S-1".to_owned(),
            from_manhole: "MH-1".to_owned(),
            to_manhole: to.to_owned(),
            diameter_m: 0.225,
            material: SewerPipeMaterial::Upvc,
            upstream_invert_m: 10.0,
            downstream_invert_m: 9.5,
        }
    }

    #[test]
    fn network_errors_map_to_civil_sewerage_error() {
        let result = SewerNetwork::new(vec![manhole("MH-1", 10.0)], vec![pipe("MISSING")], vec![]);
        assert!(matches!(result, Err(CivilError::InvalidSewerage(_))));
    }

    #[test]
    fn analyze_errors_map_to_civil_sewerage_error() -> Result<(), CivilError> {
        let network = SewerNetwork::new(
            vec![
                manhole("MH-1", 10.0),
                Manhole {
                    x: 50.0,
                    ..manhole("OUT", 9.5)
                },
            ],
            vec![pipe("OUT")],
            vec![ManholeInflow {
                manhole_id: "MH-1".to_owned(),
                population_equivalent: 100.0,
                point_flow_l_s: 0.0,
            }],
        )?;
        let report = network.analyze(&SewerDesignCode::en_752(), None);
        assert!(report.is_ok());
        let bad = network.analyze(&SewerDesignCode::en_752(), Some(f64::NAN));
        assert!(matches!(bad, Err(CivilError::InvalidSewerage(_))));
        Ok(())
    }

    #[test]
    fn pumping_station_errors_map_to_civil_sewerage_error() {
        let spec = PumpingStationSpec {
            pump_flow_m3s: 0.0,
            max_starts_per_hour: 6.0,
            static_lift_m: 10.0,
            rising_main_length_m: 100.0,
            rising_main_diameter_m: 0.1,
            rising_main_material: SewerPipeMaterial::Hdpe,
            minor_loss_k_total: 1.0,
            pump_efficiency: 0.65,
            motor_efficiency: 0.9,
            duty_pumps: 1,
            standby_pumps: 1,
            min_velocity_ms: 0.8,
            max_velocity_ms: 2.5,
        };
        assert!(matches!(
            analyze_pumping_station(&spec),
            Err(CivilError::InvalidSewerage(_))
        ));
    }
}
