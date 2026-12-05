//! Keynote database with CSV persistence and per-sheet legend compilation.

use std::collections::BTreeMap;

use aecr_pig::NodeId;
use serde::{Deserialize, Serialize};

use crate::error::DrawError;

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
}
