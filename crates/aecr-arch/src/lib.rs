//! Parametric architectural authoring (walls, slabs, roofs, openings, stairs, spaces).

/// Architectural element category anchored to PIG semantic datums.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchCategory {
    /// Multi-layer compound wall.
    Wall,
    /// Structural or architectural floor slab.
    Slab,
    /// Roof assembly.
    Roof,
    /// Hosted door or window opening.
    Opening,
    /// Enclosed room or fire compartment space.
    Space,
}

#[cfg(test)]
mod tests {
    use super::ArchCategory;

    #[test]
    fn arch_categories_are_distinct() {
        assert_ne!(ArchCategory::Wall, ArchCategory::Space);
    }
}
