//! ISO 19650 Workset CDE and element-borrow synchronization.

use serde::{Deserialize, Serialize};

/// ISO 19650 container lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CdeState {
    /// Work in Progress (discipline-private authoring with element borrowing).
    WorkInProgress,
    /// Shared across disciplines after passing automated clash and rule checks.
    Shared,
    /// Approved and published for submission or construction.
    Published,
    /// Immutable historical record.
    Archived,
}

#[cfg(test)]
mod tests {
    use super::CdeState;

    #[test]
    fn cde_states_are_distinct() {
        assert_ne!(CdeState::WorkInProgress, CdeState::Published);
    }
}
