//! Typed error definitions for the `aecr-app` desktop workbench.

use aecr_ai::AiError;
use aecr_cost::CostError;
use aecr_pig::PigError;
use aecr_view::ViewError;
use thiserror::Error;

/// Errors returned by `aecr-app` state mutations, scene rebuilds, and viewport operations.
#[derive(Debug, Error)]
pub enum AppError {
    /// Parametric Intent Graph or Command Bus error.
    #[error("PIG error: {0}")]
    Pig(#[from] PigError),
    /// 3D viewport, camera, section box, or scene build error.
    #[error("view error: {0}")]
    View(#[from] ViewError),
    /// Quantity takeoff or BOQ compilation error.
    #[error("cost error: {0}")]
    Cost(#[from] CostError),
    /// Spatial Diff Staging or AI tool error.
    #[error("AI staging error: {0}")]
    Ai(#[from] AiError),
    /// Invalid numeric or textual user input in an inspector control.
    #[error("invalid input: {0}")]
    InvalidInput(String),
    /// Operation requested on a selected node when no node is selected.
    #[error("no element selected")]
    NoSelection,
}
