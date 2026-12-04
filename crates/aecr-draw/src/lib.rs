//! Live 2D sheet engine, symbolic slicing, analytic HLR, and submission export.

/// Supported 2D drawing sheet export formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SheetFormat {
    /// Vector PDF/A-2b ready for PAdES digital signing.
    PdfA2b,
    /// Deterministic ASCII DXF (R2010/R2018).
    AsciiDxf,
    /// Binary DWG verified against target CAD plot tables.
    BinaryDwg,
}

#[cfg(test)]
mod tests {
    use super::SheetFormat;

    #[test]
    fn sheet_formats_are_distinct() {
        assert_ne!(SheetFormat::PdfA2b, SheetFormat::AsciiDxf);
    }
}
