//! Civil engineering authoring (TIN, earthworks, road alignments) and `hydr` stormwater bridge.

/// Civil infrastructure domain layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CivilDomain {
    /// Survey TIN and cut-and-fill earthworks grading.
    Earthworks,
    /// Horizontal and vertical road corridor alignments.
    RoadCorridor,
    /// Stormwater runoff, detention storage, and open/piped drainage via `hydr`.
    StormwaterDrainage,
    /// Gravity sewerage network.
    Sewerage,
    /// Pressurized water reticulation network.
    WaterReticulation,
}

#[cfg(test)]
mod tests {
    use super::CivilDomain;

    #[test]
    fn civil_domains_are_distinct() {
        assert_ne!(CivilDomain::Earthworks, CivilDomain::StormwaterDrainage);
    }
}
