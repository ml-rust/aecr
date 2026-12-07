//! Keynote database with CSV persistence and per-sheet legend compilation.

use std::collections::BTreeMap;

use aecr_pig::NodeId;
use serde::{Deserialize, Serialize};

use crate::annotation::{ArrowheadStyle, TagFrame, emit_callout_primitives};
use crate::error::DrawError;
use crate::layers::DrawingLayer;
use crate::paper::{SheetPrimitive, TextAlign};

/// Single master keynote specification entry.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct KeynoteEntry {
    /// Unique keynote identifier code (for example, `"03.30.01"`).
    pub key: String,
    /// Concise specification description printed in the sheet legend.
    pub description: String,
    /// Specification division or category (for example, `"Concrete"`).
    pub category: String,
}

/// Ordered in-memory keynote database supporting RFC 4180 CSV import and export.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeynoteDatabase {
    entries: BTreeMap<String, KeynoteEntry>,
}

impl KeynoteDatabase {
    /// Creates an empty [`KeynoteDatabase`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or updates a [`KeynoteEntry`], rejecting empty keys or descriptions.
    pub fn insert(&mut self, entry: KeynoteEntry) -> Result<(), DrawError> {
        if entry.key.trim().is_empty() {
            return Err(DrawError::InvalidSheet(
                "keynote key must not be empty".to_owned(),
            ));
        }
        if entry.description.trim().is_empty() {
            return Err(DrawError::InvalidSheet(format!(
                "keynote '{}' description must not be empty",
                entry.key
            )));
        }
        self.entries.insert(entry.key.clone(), entry);
        Ok(())
    }

    /// Looks up a [`KeynoteEntry`] by exact `key`.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&KeynoteEntry> {
        self.entries.get(key)
    }

    /// Returns the number of keynote entries stored in the database.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when the database contains no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns all keynote entries ordered by key.
    #[must_use]
    pub fn entries(&self) -> &BTreeMap<String, KeynoteEntry> {
        &self.entries
    }

    /// Parses a CSV table (`key,description,category`) into a [`KeynoteDatabase`].
    pub fn load_csv(csv: &str) -> Result<Self, DrawError> {
        let mut db = Self::new();
        let mut saw_first = false;
        for (line_idx, raw_line) in csv.lines().enumerate() {
            let line = raw_line.trim_end_matches('\r');
            if line.trim().is_empty() {
                continue;
            }
            let fields = parse_csv_line(line).map_err(|msg| {
                DrawError::InvalidSheet(format!("keynote CSV line {}: {msg}", line_idx + 1))
            })?;
            if fields.len() != 3 {
                return Err(DrawError::InvalidSheet(format!(
                    "keynote CSV line {}: expected 3 columns, got {}",
                    line_idx + 1,
                    fields.len()
                )));
            }
            if !saw_first {
                saw_first = true;
                if fields[0].trim().eq_ignore_ascii_case("key")
                    && fields[1].trim().eq_ignore_ascii_case("description")
                    && fields[2].trim().eq_ignore_ascii_case("category")
                {
                    continue;
                }
            }
            let key = fields[0].trim().to_owned();
            if db.entries.contains_key(&key) {
                return Err(DrawError::InvalidSheet(format!(
                    "keynote CSV line {}: duplicate key '{key}'",
                    line_idx + 1
                )));
            }
            db.insert(KeynoteEntry {
                key,
                description: fields[1].trim().to_owned(),
                category: fields[2].trim().to_owned(),
            })?;
        }
        Ok(db)
    }

    /// Serializes all entries to deterministic RFC 4180 CSV ordered by key.
    #[must_use]
    pub fn to_csv(&self) -> String {
        let mut out = String::from("key,description,category\n");
        for entry in self.entries.values() {
            push_csv_field(&mut out, &entry.key);
            out.push(',');
            push_csv_field(&mut out, &entry.description);
            out.push(',');
            push_csv_field(&mut out, &entry.category);
            out.push('\n');
        }
        out
    }
}

/// Keynote callout placement bound to a sheet and optional PIG element.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeynoteTag {
    /// Referenced [`KeynoteEntry::key`].
    pub key: String,
    /// Optional referenced PIG element identifier.
    pub node_id: Option<NodeId>,
    /// Sheet number where this keynote tag is placed (for example, `"A-101"`).
    pub sheet_number: String,
    /// Tag placement coordinates `[x_mm, y_mm]` in sheet millimeters.
    pub position_mm: [f64; 2],
}

/// Compiles a sorted, deduplicated keynote legend strictly for tags placed on `sheet_number`.
///
/// Rejects tags on `sheet_number` whose `key` is absent from `db` or whose coordinates are non-finite.
pub fn compile_sheet_keynote_legend(
    db: &KeynoteDatabase,
    tags: &[KeynoteTag],
    sheet_number: &str,
) -> Result<Vec<KeynoteEntry>, DrawError> {
    let mut legend: BTreeMap<String, KeynoteEntry> = BTreeMap::new();
    for tag in tags {
        if tag.sheet_number != sheet_number {
            continue;
        }
        if !tag.position_mm[0].is_finite() || !tag.position_mm[1].is_finite() {
            return Err(DrawError::InvalidSheet(format!(
                "keynote tag '{}' on sheet '{}' has non-finite position_mm",
                tag.key, sheet_number
            )));
        }
        let entry = db.get(&tag.key).ok_or_else(|| {
            DrawError::InvalidSheet(format!(
                "unknown keynote key '{}' on sheet '{}'",
                tag.key, sheet_number
            ))
        })?;
        legend
            .entry(entry.key.clone())
            .or_insert_with(|| entry.clone());
    }
    Ok(legend.into_values().collect())
}

/// Placed sheet keynote callout with leader polyline, arrowhead, geometric frame, and specification key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Keynote {
    /// Referenced [`KeynoteEntry::key`] (for example, `"03.30.01"`).
    pub key: String,
    /// Optional bound PIG element identifier.
    pub node_id: Option<NodeId>,
    /// Target drawing sheet number (for example, `"A-101"`).
    pub sheet_number: String,
    /// Ordered leader polyline vertices `[x_mm, y_mm]` from anchor tip (`[0]`) to callout head (last point).
    pub leader_points_mm: Vec<[f64; 2]>,
    /// Arrowhead style drawn at `leader_points_mm[0]`.
    pub arrowhead: ArrowheadStyle,
    /// Arrowhead length or diameter in sheet millimeters.
    pub arrowhead_size_mm: f64,
    /// Enclosing callout frame (`TagFrame::Hexagon` or `TagFrame::Box` are standard for keynotes).
    pub frame: TagFrame,
    /// Text cap height in sheet millimeters.
    pub text_height_mm: f64,
    /// Assigned drawing layer.
    pub layer: DrawingLayer,
}

/// Emits vector [`SheetPrimitive`]s for a placed [`Keynote`] callout.
pub fn emit_keynote(keynote: &Keynote) -> Result<Vec<SheetPrimitive>, DrawError> {
    if keynote.key.trim().is_empty() {
        return Err(DrawError::InvalidSheet(
            "keynote key must not be empty".to_owned(),
        ));
    }
    emit_callout_primitives(
        &keynote.leader_points_mm,
        keynote.arrowhead,
        keynote.arrowhead_size_mm,
        keynote.frame,
        &keynote.key,
        keynote.text_height_mm,
        keynote.layer,
    )
}

/// Deterministic CAD table builder for a per-sheet keynote legend.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeynoteLegend {
    /// Table title banner text (for example, `"KEYNOTE LEGEND"`).
    pub title: String,
    /// Top-left anchor `[x_mm, y_mm]` in sheet millimeters (`+Y` up; rows extend downward).
    pub origin_mm: [f64; 2],
    /// Total table width in sheet millimeters.
    pub width_mm: f64,
    /// Width of the left `"KEY"` column in sheet millimeters.
    pub key_column_width_mm: f64,
    /// Height of each data row in sheet millimeters.
    pub row_height_mm: f64,
    /// Text cap height in sheet millimeters.
    pub text_height_mm: f64,
    /// Sorted deduplicated keynote entries rendered in the table body.
    pub entries: Vec<KeynoteEntry>,
}

impl KeynoteLegend {
    /// Builds a [`KeynoteLegend`] from [`KeynoteTag`] placements on `sheet_number`.
    pub fn from_sheet_tags(
        title: impl Into<String>,
        origin_mm: [f64; 2],
        width_mm: f64,
        db: &KeynoteDatabase,
        tags: &[KeynoteTag],
        sheet_number: &str,
    ) -> Result<Self, DrawError> {
        let entries = compile_sheet_keynote_legend(db, tags, sheet_number)?;
        Self::new(title, origin_mm, width_mm, entries)
    }

    /// Builds a [`KeynoteLegend`] from placed [`Keynote`] callouts on `sheet_number`.
    pub fn from_keynotes(
        title: impl Into<String>,
        origin_mm: [f64; 2],
        width_mm: f64,
        db: &KeynoteDatabase,
        keynotes: &[Keynote],
        sheet_number: &str,
    ) -> Result<Self, DrawError> {
        let mut tags = Vec::with_capacity(keynotes.len());
        for kn in keynotes {
            let pos = kn.leader_points_mm.first().copied().ok_or_else(|| {
                DrawError::InvalidSheet(format!(
                    "keynote '{}' on sheet '{}' has empty leader_points_mm",
                    kn.key, kn.sheet_number
                ))
            })?;
            tags.push(KeynoteTag {
                key: kn.key.clone(),
                node_id: kn.node_id,
                sheet_number: kn.sheet_number.clone(),
                position_mm: pos,
            });
        }
        Self::from_sheet_tags(title, origin_mm, width_mm, db, &tags, sheet_number)
    }

    /// Creates a [`KeynoteLegend`] with standard column proportions for `entries`.
    pub fn new(
        title: impl Into<String>,
        origin_mm: [f64; 2],
        width_mm: f64,
        entries: Vec<KeynoteEntry>,
    ) -> Result<Self, DrawError> {
        if !origin_mm[0].is_finite() || !origin_mm[1].is_finite() {
            return Err(DrawError::InvalidSheet(
                "keynote legend origin_mm must be finite".to_owned(),
            ));
        }
        if !width_mm.is_finite() || width_mm <= 20.0 {
            return Err(DrawError::InvalidSheet(format!(
                "keynote legend width_mm must be finite and > 20.0, got {width_mm}"
            )));
        }
        let key_column_width_mm = (width_mm * 0.25).clamp(16.0, width_mm - 10.0);
        Ok(Self {
            title: title.into(),
            origin_mm,
            width_mm,
            key_column_width_mm,
            row_height_mm: 6.0,
            text_height_mm: 2.2,
            entries,
        })
    }

    /// Renders this [`KeynoteLegend`] into deterministic vector [`SheetPrimitive`]s.
    pub fn to_primitives(&self) -> Result<Vec<SheetPrimitive>, DrawError> {
        if !self.origin_mm[0].is_finite() || !self.origin_mm[1].is_finite() {
            return Err(DrawError::InvalidSheet(
                "keynote legend origin_mm must be finite".to_owned(),
            ));
        }
        if !self.width_mm.is_finite()
            || !self.key_column_width_mm.is_finite()
            || !self.row_height_mm.is_finite()
            || !self.text_height_mm.is_finite()
            || self.width_mm <= self.key_column_width_mm
            || self.key_column_width_mm <= 0.0
            || self.row_height_mm <= 0.0
            || self.text_height_mm <= 0.0
        {
            return Err(DrawError::InvalidSheet(
                "keynote legend dimensions must be finite and positive".to_owned(),
            ));
        }

        let x0 = self.origin_mm[0];
        let x1 = x0 + self.width_mm;
        let x_split = x0 + self.key_column_width_mm;
        let y_top = self.origin_mm[1];
        let title_h = self.row_height_mm * 1.25;
        let hdr_h = self.row_height_mm;
        let y_after_title = y_top - title_h;
        let y_after_hdr = y_after_title - hdr_h;
        let y_bottom = y_after_hdr - (self.entries.len() as f64) * self.row_height_mm;

        let mut out = Vec::with_capacity(self.entries.len() * 3 + 12);

        // Outer border rectangle.
        out.push(SheetPrimitive::Polygon {
            rings: vec![vec![
                [x0, y_bottom],
                [x1, y_bottom],
                [x1, y_top],
                [x0, y_top],
            ]],
            layer: DrawingLayer::TitleBlk,
            fill: false,
        });

        // Horizontal dividers beneath title and column headers.
        out.push(SheetPrimitive::Line {
            a: [x0, y_after_title],
            b: [x1, y_after_title],
            layer: DrawingLayer::TitleBlk,
        });
        out.push(SheetPrimitive::Line {
            a: [x0, y_after_hdr],
            b: [x1, y_after_hdr],
            layer: DrawingLayer::TitleBlk,
        });

        // Vertical column divider between KEY and DESCRIPTION.
        out.push(SheetPrimitive::Line {
            a: [x_split, y_bottom],
            b: [x_split, y_after_title],
            layer: DrawingLayer::TitleBlk,
        });

        // Title and column header text.
        out.push(SheetPrimitive::Text {
            pos: [x0 + 2.0, y_after_title + 0.35 * title_h],
            height_mm: self.text_height_mm * 1.15,
            content: self.title.clone(),
            layer: DrawingLayer::AnnoText,
            align: TextAlign::Left,
        });
        out.push(SheetPrimitive::Text {
            pos: [x0 + 2.0, y_after_hdr + 0.32 * hdr_h],
            height_mm: self.text_height_mm,
            content: "KEY".to_owned(),
            layer: DrawingLayer::AnnoText,
            align: TextAlign::Left,
        });
        out.push(SheetPrimitive::Text {
            pos: [x_split + 2.0, y_after_hdr + 0.32 * hdr_h],
            height_mm: self.text_height_mm,
            content: "DESCRIPTION".to_owned(),
            layer: DrawingLayer::AnnoText,
            align: TextAlign::Left,
        });

        // Body rows.
        for (idx, entry) in self.entries.iter().enumerate() {
            let row_bottom = y_after_hdr - ((idx + 1) as f64) * self.row_height_mm;
            if idx + 1 < self.entries.len() {
                out.push(SheetPrimitive::Line {
                    a: [x0, row_bottom],
                    b: [x1, row_bottom],
                    layer: DrawingLayer::TitleBlk,
                });
            }
            let text_y = row_bottom + 0.32 * self.row_height_mm;
            out.push(SheetPrimitive::Text {
                pos: [x0 + 2.0, text_y],
                height_mm: self.text_height_mm,
                content: entry.key.clone(),
                layer: DrawingLayer::AnnoText,
                align: TextAlign::Left,
            });
            out.push(SheetPrimitive::Text {
                pos: [x_split + 2.0, text_y],
                height_mm: self.text_height_mm,
                content: entry.description.clone(),
                layer: DrawingLayer::AnnoText,
                align: TextAlign::Left,
            });
        }

        Ok(out)
    }
}

pub(crate) fn push_csv_field(out: &mut String, field: &str) {
    if field.contains([',', '"', '\n', '\r']) {
        out.reserve(field.len() + 2);
        out.push('"');
        for ch in field.chars() {
            if ch == '"' {
                out.push('"');
            }
            out.push(ch);
        }
        out.push('"');
    } else {
        out.push_str(field);
    }
}

fn parse_csv_line(line: &str) -> Result<Vec<String>, String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut chars = line.chars().peekable();
    let mut in_quotes = false;
    let mut field_started = false;

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    let _ = chars.next();
                    current.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                current.push(ch);
            }
        } else {
            match ch {
                '"' if !field_started => {
                    in_quotes = true;
                    field_started = true;
                }
                '"' => {
                    return Err("unexpected quote inside unquoted field".to_owned());
                }
                ',' => {
                    fields.push(std::mem::take(&mut current));
                    field_started = false;
                }
                other => {
                    current.push(other);
                    field_started = true;
                }
            }
        }
    }
    if in_quotes {
        return Err("unterminated quoted field".to_owned());
    }
    fields.push(current);
    Ok(fields)
}

#[cfg(test)]
mod tests {
    use aecr_pig::NodeId;

    use super::{KeynoteDatabase, KeynoteEntry, KeynoteTag, compile_sheet_keynote_legend};
    use crate::error::DrawError;

    #[test]
    fn keynote_csv_roundtrip_with_quoted_commas() -> Result<(), DrawError> {
        let mut db = KeynoteDatabase::new();
        db.insert(KeynoteEntry {
            key: "09.29.01".to_owned(),
            description: "16 mm Type X gypsum board, 2-hour rated".to_owned(),
            category: "Finishes".to_owned(),
        })?;
        db.insert(KeynoteEntry {
            key: "03.30.01".to_owned(),
            description: "Cast-in-place \"C35\" concrete slab".to_owned(),
            category: "Concrete".to_owned(),
        })?;

        let csv = db.to_csv();
        let reloaded = KeynoteDatabase::load_csv(&csv)?;
        assert_eq!(db, reloaded);
        assert_eq!(reloaded.len(), 2);
        Ok(())
    }

    #[test]
    fn sheet_keynote_legend_filters_deduplicates_sorts_and_rejects_unknown() -> Result<(), DrawError>
    {
        let csv = "\
key,description,category
09.29.01,Gypsum partition,Finishes
03.30.01,Concrete slab,Concrete
08.11.01,Hollow metal door,Openings
";
        let db = KeynoteDatabase::load_csv(csv)?;
        let tags = vec![
            KeynoteTag {
                key: "09.29.01".to_owned(),
                node_id: Some(NodeId(1)),
                sheet_number: "A-101".to_owned(),
                position_mm: [120.0, 80.0],
            },
            KeynoteTag {
                key: "03.30.01".to_owned(),
                node_id: Some(NodeId(2)),
                sheet_number: "A-101".to_owned(),
                position_mm: [150.0, 90.0],
            },
            KeynoteTag {
                key: "09.29.01".to_owned(),
                node_id: Some(NodeId(3)),
                sheet_number: "A-101".to_owned(),
                position_mm: [200.0, 110.0],
            },
            KeynoteTag {
                key: "08.11.01".to_owned(),
                node_id: Some(NodeId(4)),
                sheet_number: "A-102".to_owned(),
                position_mm: [50.0, 50.0],
            },
        ];

        let legend = compile_sheet_keynote_legend(&db, &tags, "A-101")?;
        assert_eq!(legend.len(), 2);
        assert_eq!(legend[0].key, "03.30.01");
        assert_eq!(legend[1].key, "09.29.01");

        // Unknown key on target sheet must error.
        let bad_tags = vec![KeynoteTag {
            key: "99.99.99".to_owned(),
            node_id: None,
            sheet_number: "A-101".to_owned(),
            position_mm: [10.0, 10.0],
        }];
        assert!(compile_sheet_keynote_legend(&db, &bad_tags, "A-101").is_err());

        // Unknown key on a DIFFERENT sheet does not affect A-101.
        let other_sheet_bad = vec![KeynoteTag {
            key: "99.99.99".to_owned(),
            node_id: None,
            sheet_number: "A-999".to_owned(),
            position_mm: [10.0, 10.0],
        }];
        assert!(compile_sheet_keynote_legend(&db, &other_sheet_bad, "A-101")?.is_empty());
        Ok(())
    }

    #[test]
    fn keynote_callout_and_legend_table_builder_emit_deterministic_primitives()
    -> Result<(), DrawError> {
        use super::{Keynote, KeynoteLegend, emit_keynote};
        use crate::annotation::{ArrowheadStyle, TagFrame};
        use crate::layers::DrawingLayer;
        use crate::paper::SheetPrimitive;

        let csv = "\
key,description,category
09.29.01,Gypsum partition,Finishes
03.30.01,Concrete slab,Concrete
";
        let db = KeynoteDatabase::load_csv(csv)?;
        let keynotes = vec![
            Keynote {
                key: "09.29.01".to_owned(),
                node_id: Some(NodeId(1)),
                sheet_number: "A-101".to_owned(),
                leader_points_mm: vec![[40.0, 40.0], [55.0, 50.0]],
                arrowhead: ArrowheadStyle::ClosedFilled,
                arrowhead_size_mm: 2.5,
                frame: TagFrame::Hexagon,
                text_height_mm: 2.2,
                layer: DrawingLayer::AnnoText,
            },
            Keynote {
                key: "03.30.01".to_owned(),
                node_id: Some(NodeId(2)),
                sheet_number: "A-101".to_owned(),
                leader_points_mm: vec![[80.0, 40.0], [95.0, 50.0]],
                arrowhead: ArrowheadStyle::Open,
                arrowhead_size_mm: 2.5,
                frame: TagFrame::Box,
                text_height_mm: 2.2,
                layer: DrawingLayer::AnnoText,
            },
        ];

        let kn_prims = emit_keynote(&keynotes[0])?;
        assert!(kn_prims.iter().any(|p| matches!(
            p,
            SheetPrimitive::Text { content, .. } if content == "09.29.01"
        )));

        let legend = KeynoteLegend::from_keynotes(
            "KEYNOTE LEGEND",
            [280.0, 260.0],
            120.0,
            &db,
            &keynotes,
            "A-101",
        )?;
        assert_eq!(legend.entries.len(), 2);
        assert_eq!(legend.entries[0].key, "03.30.01");

        let table_prims = legend.to_primitives()?;
        assert!(table_prims.iter().any(|p| matches!(
            p,
            SheetPrimitive::Text { content, .. } if content == "KEYNOTE LEGEND"
        )));
        assert!(table_prims.iter().any(|p| matches!(
            p,
            SheetPrimitive::Text { content, .. } if content == "Concrete slab"
        )));
        assert!(
            table_prims
                .iter()
                .any(|p| matches!(p, SheetPrimitive::Polygon { fill: false, .. }))
        );
        Ok(())
    }
}
