//! Civil engineering authoring: TIN/DEM terrain, 3D alignments, earthworks, and detention stormwater.

pub mod alignment;
pub mod earthworks;
pub mod error;
pub mod stormwater;
pub mod tin;

pub use alignment::{Alignment3D, AlignmentSample, HorizontalElement, TurnSign, VerticalElement};
pub use earthworks::{EarthworkSummary, compute_cut_fill_tin, earthwork_to_cost_inputs};
pub use error::CivilError;
pub use stormwater::{
    CatchmentSpec, GreenAmptSoilSpec, IdfCurve, OsdEvaluationResult, OsdPondSpec,
    evaluate_detention_pond,
};
pub use tin::{CivilDomain, DemGrid, GradingPad, TinSurface};
