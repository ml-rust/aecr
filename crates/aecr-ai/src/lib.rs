//! Bounded spatial MCP tools, GBNF command schemas, and Spatial Diff Staging.

use serde::{Deserialize, Serialize};

/// Review state of one staged AI proposal group in Spatial Diff Mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiffReviewStatus {
    /// Awaiting engineer review in 3D/2D ghost overlay.
    Pending,
    /// Accepted by the engineer for commit onto the Command Bus.
    Accepted,
    /// Rejected and discarded without mutating the PIG.
    Rejected,
}

#[cfg(test)]
mod tests {
    use super::DiffReviewStatus;

    #[test]
    fn diff_review_statuses_are_distinct() {
        assert_ne!(DiffReviewStatus::Pending, DiffReviewStatus::Accepted);
    }
}
