//! Live parametric schedules compiled from [`PigGraph`] with safe formula evaluation and
//! atomic two-way [`CommandBus`] writeback.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt::Write as _;

use aecr_pig::{
    ActorId, Command, CommandBus, CommandRecord, NodeId, NodeKind, NodePayload, PigError, PigGraph,
    PigNode,
};
use serde::{Deserialize, Serialize};

use crate::error::DrawError;
use crate::keynote::push_csv_field;

/// Typed cell value stored in a compiled [`ScheduleRow`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ScheduleValue {
    /// Textual cell value.
    Text(String),
    /// Floating-point numeric cell value.
    Number(f64),
    /// Signed integer cell value.
    Integer(i64),
}

impl ScheduleValue {
    /// Returns this cell as an `f64` when it holds [`Self::Number`] or [`Self::Integer`].
    #[must_use]
    pub fn as_f64(&self) -> Option<f64> {
        match *self {
            Self::Number(v) => Some(v),
            Self::Integer(i) => Some(i as f64),
            Self::Text(_) => None,
        }
    }

    /// Formats this cell value using `decimals` fractional digits for floating-point numbers.
    #[must_use]
    pub fn format_cell(&self, decimals: usize) -> String {
        match self {
            Self::Text(s) => s.clone(),
            Self::Integer(i) => i.to_string(),
            Self::Number(v) => format!("{v:.decimals$}"),
        }
    }
}

/// Column definition for a [`ScheduleSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleColumn {
    /// Column header text displayed in the schedule table.
    pub header: String,
    /// PIG field key or computed formula output key.
    pub field_key: String,
    /// Optional arithmetic formula referencing extracted numeric fields or earlier formula columns.
    pub formula: Option<String>,
    /// Number of decimal places used when formatting floating-point values.
    pub format_decimals: usize,
    /// When `true`, sums numeric values in this column into [`ScheduleTable::totals`].
    pub show_total: bool,
}

/// Specification controlling which [`PigGraph`] nodes and columns compile into a [`ScheduleTable`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleSpec {
    /// Schedule title (for example, `"DOOR SCHEDULE"`).
    pub title: String,
    /// Optional [`NodeKind`] filter (`None` matches all node kinds).
    pub node_kind_filter: Option<NodeKind>,
    /// Optional case-insensitive match against `CustomJson` `"category"` or `"type"` fields.
    pub category_filter: Option<String>,
    /// Ordered columns to extract or compute.
    pub columns: Vec<ScheduleColumn>,
    /// Optional column `field_key` to sort rows by.
    pub sort_by: Option<String>,
    /// When `true`, sorts descending; when `false`, sorts ascending.
    pub sort_descending: bool,
}

/// Single row in a compiled [`ScheduleTable`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduleRow {
    /// Source [`NodeId`] when the row maps to a PIG node.
    pub node_id: Option<NodeId>,
    /// Cell values keyed by [`ScheduleColumn::field_key`].
    pub cells: BTreeMap<String, ScheduleValue>,
}

/// Compiled schedule table with sorted rows and optional column totals.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduleTable {
    /// Schedule title.
    pub title: String,
    /// Ordered column definitions.
    pub columns: Vec<ScheduleColumn>,
    /// Compiled schedule rows.
    pub rows: Vec<ScheduleRow>,
    /// Summed column totals keyed by `field_key` for columns with `show_total == true`.
    pub totals: BTreeMap<String, f64>,
}

impl ScheduleTable {
    /// Serializes the schedule table (including a `TOTAL` footer row when totals exist) to CSV.
    #[must_use]
    pub fn to_csv(&self) -> String {
        let mut out = String::new();
        for (idx, col) in self.columns.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            push_csv_field(&mut out, &col.header);
        }
        out.push('\n');

        let mut cell_buf = String::new();
        for row in &self.rows {
            for (idx, col) in self.columns.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                if let Some(val) = row.cells.get(&col.field_key) {
                    match val {
                        ScheduleValue::Text(s) => push_csv_field(&mut out, s),
                        ScheduleValue::Integer(i) => {
                            cell_buf.clear();
                            let _ = write!(cell_buf, "{i}");
                            push_csv_field(&mut out, &cell_buf);
                        }
                        ScheduleValue::Number(v) => {
                            let dec = col.format_decimals;
                            cell_buf.clear();
                            let _ = write!(cell_buf, "{v:.dec$}");
                            push_csv_field(&mut out, &cell_buf);
                        }
                    }
                }
            }
            out.push('\n');
        }

        if !self.totals.is_empty() {
            for (idx, col) in self.columns.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                if let Some(total) = self.totals.get(&col.field_key) {
                    let dec = col.format_decimals;
                    let _ = write!(out, "{total:.dec$}");
                } else if idx == 0 {
                    out.push_str("TOTAL");
                }
            }
            out.push('\n');
        }
        out
    }
}

/// Evaluates a deterministic arithmetic and conditional expression supporting `+`, `-`, `*`, `/`,
/// unary `-`/`+`, parentheses, comparisons (`>`, `<`, `>=`, `<=`, `==`, `!=` returning `1.0` or
/// `0.0`), built-in functions (`SUM`, `AVG`, `MIN`, `MAX`, `ABS`, `ROUND`, `IF`), numeric
/// literals, and variable identifiers from `vars`.
///
/// Rejects syntax errors, unknown variables/functions, division by zero, and non-finite
/// (`NaN`/`Inf`) results.
pub fn evaluate_formula(expr: &str, vars: &BTreeMap<String, f64>) -> Result<f64, DrawError> {
    let tokens = tokenize_formula(expr)?;
    if tokens.is_empty() {
        return Err(DrawError::InvalidSheet(
            "schedule formula must not be empty".to_owned(),
        ));
    }
    let mut parser = FormulaParser {
        tokens: &tokens,
        pos: 0,
        vars,
        depth: 0,
    };
    let result = parser.parse_expr()?;
    if parser.pos < parser.tokens.len() {
        return Err(DrawError::InvalidSheet(format!(
            "unexpected trailing token in formula '{expr}'"
        )));
    }
    if !result.is_finite() {
        return Err(DrawError::InvalidSheet(format!(
            "formula '{expr}' produced non-finite value"
        )));
    }
    Ok(result)
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Number(f64),
    Ident(String),
    Plus,
    Minus,
    Star,
    Slash,
    LParen,
    RParen,
    Comma,
    Gt,
    Lt,
    Ge,
    Le,
    EqEq,
    Ne,
}

fn tokenize_formula(expr: &str) -> Result<Vec<Token>, DrawError> {
    let bytes = expr.as_bytes();
    let mut i = 0_usize;
    let mut tokens = Vec::new();

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        match b {
            b'+' => {
                tokens.push(Token::Plus);
                i += 1;
            }
            b'-' => {
                tokens.push(Token::Minus);
                i += 1;
            }
            b'*' => {
                tokens.push(Token::Star);
                i += 1;
            }
            b'/' => {
                tokens.push(Token::Slash);
                i += 1;
            }
            b'(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            b')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            b',' => {
                tokens.push(Token::Comma);
                i += 1;
            }
            b'>' => {
                if bytes.get(i + 1) == Some(&b'=') {
                    tokens.push(Token::Ge);
                    i += 2;
                } else {
                    tokens.push(Token::Gt);
                    i += 1;
                }
            }
            b'<' => {
                if bytes.get(i + 1) == Some(&b'=') {
                    tokens.push(Token::Le);
                    i += 2;
                } else {
                    tokens.push(Token::Lt);
                    i += 1;
                }
            }
            b'=' => {
                if bytes.get(i + 1) == Some(&b'=') {
                    tokens.push(Token::EqEq);
                    i += 2;
                } else {
                    return Err(DrawError::InvalidSheet(format!(
                        "unexpected '=' in formula '{expr}'; use '==' for equality"
                    )));
                }
            }
            b'!' => {
                if bytes.get(i + 1) == Some(&b'=') {
                    tokens.push(Token::Ne);
                    i += 2;
                } else {
                    return Err(DrawError::InvalidSheet(format!(
                        "unexpected '!' in formula '{expr}'; use '!=' for inequality"
                    )));
                }
            }
            b'0'..=b'9' | b'.' => {
                let start = i;
                let mut seen_dot = b == b'.';
                i += 1;
                while i < bytes.len() {
                    let c = bytes[i];
                    if c.is_ascii_digit() {
                        i += 1;
                    } else if c == b'.' && !seen_dot {
                        seen_dot = true;
                        i += 1;
                    } else {
                        break;
                    }
                }
                if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
                    i += 1;
                    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
                        i += 1;
                    }
                    let exp_start = i;
                    while i < bytes.len() && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                    if i == exp_start {
                        return Err(DrawError::InvalidSheet(format!(
                            "malformed exponent in formula '{expr}'"
                        )));
                    }
                }
                let slice = &expr[start..i];
                let value: f64 = slice.parse().map_err(|_| {
                    DrawError::InvalidSheet(format!(
                        "invalid numeric literal '{slice}' in formula '{expr}'"
                    ))
                })?;
                if !value.is_finite() {
                    return Err(DrawError::InvalidSheet(format!(
                        "non-finite numeric literal '{slice}' in formula '{expr}'"
                    )));
                }
                tokens.push(Token::Number(value));
            }
            b'A'..=b'Z' | b'a'..=b'z' | b'_' => {
                let start = i;
                i += 1;
                while i < bytes.len() {
                    let c = bytes[i];
                    if c.is_ascii_alphanumeric() || c == b'_' || c == b'.' {
                        i += 1;
                    } else {
                        break;
                    }
                }
                tokens.push(Token::Ident(expr[start..i].to_owned()));
            }
            _ => {
                return Err(DrawError::InvalidSheet(format!(
                    "unexpected character '{}' in formula '{expr}'",
                    char::from(b)
                )));
            }
        }
    }

    Ok(tokens)
}

const MAX_FORMULA_DEPTH: usize = 64;

struct FormulaParser<'a> {
    tokens: &'a [Token],
    pos: usize,
    vars: &'a BTreeMap<String, f64>,
    depth: usize,
}

impl<'a> FormulaParser<'a> {
    fn peek(&self) -> Option<&'a Token> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<&'a Token> {
        let tok = self.tokens.get(self.pos)?;
        self.pos += 1;
        Some(tok)
    }

    fn parse_expr(&mut self) -> Result<f64, DrawError> {
        self.parse_comparison()
    }

    fn parse_comparison(&mut self) -> Result<f64, DrawError> {
        let lhs = self.parse_additive()?;
        let op = match self.peek() {
            Some(Token::Gt) => Some(Token::Gt),
            Some(Token::Lt) => Some(Token::Lt),
            Some(Token::Ge) => Some(Token::Ge),
            Some(Token::Le) => Some(Token::Le),
            Some(Token::EqEq) => Some(Token::EqEq),
            Some(Token::Ne) => Some(Token::Ne),
            _ => None,
        };
        let Some(op) = op else {
            return Ok(lhs);
        };
        let _ = self.next();
        let rhs = self.parse_additive()?;
        let matched = match op {
            Token::Gt => lhs > rhs,
            Token::Lt => lhs < rhs,
            Token::Ge => lhs >= rhs,
            Token::Le => lhs <= rhs,
            Token::EqEq => (lhs - rhs).abs() <= 1e-12,
            Token::Ne => (lhs - rhs).abs() > 1e-12,
            _ => false,
        };
        Ok(if matched { 1.0 } else { 0.0 })
    }

    fn parse_additive(&mut self) -> Result<f64, DrawError> {
        let mut lhs = self.parse_term()?;
        while let Some(tok) = self.peek() {
            match tok {
                Token::Plus => {
                    let _ = self.next();
                    let rhs = self.parse_term()?;
                    lhs += rhs;
                }
                Token::Minus => {
                    let _ = self.next();
                    let rhs = self.parse_term()?;
                    lhs -= rhs;
                }
                _ => break,
            }
            if !lhs.is_finite() {
                return Err(DrawError::InvalidSheet(
                    "formula arithmetic overflowed to non-finite value".to_owned(),
                ));
            }
        }
        Ok(lhs)
    }

    fn parse_term(&mut self) -> Result<f64, DrawError> {
        let mut lhs = self.parse_unary()?;
        while let Some(tok) = self.peek() {
            match tok {
                Token::Star => {
                    let _ = self.next();
                    let rhs = self.parse_unary()?;
                    lhs *= rhs;
                }
                Token::Slash => {
                    let _ = self.next();
                    let rhs = self.parse_unary()?;
                    if rhs == 0.0 {
                        return Err(DrawError::InvalidSheet(
                            "division by zero in schedule formula".to_owned(),
                        ));
                    }
                    lhs /= rhs;
                }
                _ => break,
            }
            if !lhs.is_finite() {
                return Err(DrawError::InvalidSheet(
                    "formula arithmetic overflowed to non-finite value".to_owned(),
                ));
            }
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<f64, DrawError> {
        if self.depth >= MAX_FORMULA_DEPTH {
            return Err(DrawError::InvalidSheet(
                "schedule formula exceeds maximum nesting depth".to_owned(),
            ));
        }
        self.depth += 1;
        let res = match self.peek() {
            Some(Token::Minus) => {
                let _ = self.next();
                Ok(-self.parse_unary()?)
            }
            Some(Token::Plus) => {
                let _ = self.next();
                self.parse_unary()
            }
            _ => self.parse_primary(),
        };
        self.depth -= 1;
        res
    }

    fn parse_primary(&mut self) -> Result<f64, DrawError> {
        match self.next() {
            Some(Token::Number(v)) => Ok(*v),
            Some(Token::Ident(name)) => {
                if matches!(self.peek(), Some(Token::LParen)) {
                    let _ = self.next();
                    let mut args = Vec::new();
                    if !matches!(self.peek(), Some(Token::RParen)) {
                        loop {
                            args.push(self.parse_expr()?);
                            match self.peek() {
                                Some(Token::Comma) => {
                                    let _ = self.next();
                                }
                                Some(Token::RParen) => break,
                                _ => {
                                    return Err(DrawError::InvalidSheet(format!(
                                        "expected ',' or ')' in call to '{name}'"
                                    )));
                                }
                            }
                        }
                    }
                    match self.next() {
                        Some(Token::RParen) => eval_builtin_function(name, &args),
                        _ => Err(DrawError::InvalidSheet(format!(
                            "missing closing ')' in call to '{name}'"
                        ))),
                    }
                } else {
                    let Some(&val) = self.vars.get(name) else {
                        return Err(DrawError::InvalidSheet(format!(
                            "unknown variable '{name}' in schedule formula"
                        )));
                    };
                    if !val.is_finite() {
                        return Err(DrawError::InvalidSheet(format!(
                            "variable '{name}' has non-finite value"
                        )));
                    }
                    Ok(val)
                }
            }
            Some(Token::LParen) => {
                let val = self.parse_expr()?;
                match self.next() {
                    Some(Token::RParen) => Ok(val),
                    _ => Err(DrawError::InvalidSheet(
                        "missing closing ')' in schedule formula".to_owned(),
                    )),
                }
            }
            _ => Err(DrawError::InvalidSheet(
                "unexpected token in schedule formula".to_owned(),
            )),
        }
    }
}

fn eval_builtin_function(name: &str, args: &[f64]) -> Result<f64, DrawError> {
    let upper = name.to_ascii_uppercase();
    let val = match upper.as_str() {
        "SUM" => {
            if args.is_empty() {
                return Err(DrawError::InvalidSheet(
                    "SUM() requires at least 1 argument".to_owned(),
                ));
            }
            args.iter().copied().sum()
        }
        "AVG" => {
            if args.is_empty() {
                return Err(DrawError::InvalidSheet(
                    "AVG() requires at least 1 argument".to_owned(),
                ));
            }
            let sum: f64 = args.iter().copied().sum();
            sum / (args.len() as f64)
        }
        "MIN" => {
            if args.is_empty() {
                return Err(DrawError::InvalidSheet(
                    "MIN() requires at least 1 argument".to_owned(),
                ));
            }
            args.iter().copied().fold(f64::INFINITY, f64::min)
        }
        "MAX" => {
            if args.is_empty() {
                return Err(DrawError::InvalidSheet(
                    "MAX() requires at least 1 argument".to_owned(),
                ));
            }
            args.iter().copied().fold(f64::NEG_INFINITY, f64::max)
        }
        "ABS" => {
            if args.len() != 1 {
                return Err(DrawError::InvalidSheet(format!(
                    "ABS() requires exactly 1 argument, got {}",
                    args.len()
                )));
            }
            args[0].abs()
        }
        "ROUND" => match args.len() {
            1 => args[0].round(),
            2 => {
                let places = args[1].round() as i32;
                if !(-15..=15).contains(&places) {
                    return Err(DrawError::InvalidSheet(format!(
                        "ROUND() decimal places {places} out of supported range -15..=15"
                    )));
                }
                let factor = 10_f64.powi(places);
                (args[0] * factor).round() / factor
            }
            n => {
                return Err(DrawError::InvalidSheet(format!(
                    "ROUND() requires 1 or 2 arguments, got {n}"
                )));
            }
        },
        "IF" => {
            if args.len() != 3 {
                return Err(DrawError::InvalidSheet(format!(
                    "IF() requires exactly 3 arguments, got {}",
                    args.len()
                )));
            }
            if args[0] != 0.0 { args[1] } else { args[2] }
        }
        _ => {
            return Err(DrawError::InvalidSheet(format!(
                "unknown function '{name}' in schedule formula"
            )));
        }
    };
    if !val.is_finite() {
        return Err(DrawError::InvalidSheet(format!(
            "function '{name}' produced non-finite value"
        )));
    }
    Ok(val)
}

/// Comparison predicate operator used by a [`ConditionalFormatRule`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ConditionalFormatOp {
    /// Matches numeric cells strictly greater than the given threshold.
    Gt(f64),
    /// Matches numeric cells strictly less than the given threshold.
    Lt(f64),
    /// Matches numeric cells inclusively between `min` and `max` (`min <= value <= max`).
    Between {
        /// Inclusive lower bound.
        min: f64,
        /// Inclusive upper bound.
        max: f64,
    },
    /// Matches cells equal to the given [`ScheduleValue`] (within `1e-12` for numbers).
    Equals(ScheduleValue),
    /// Matches text cells containing the given substring (case-insensitive).
    Contains(String),
}

/// Visual styling applied to a schedule cell when a [`ConditionalFormatRule`] matches.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConditionalCellStyle {
    /// Optional foreground text color `[r, g, b]`.
    pub text_rgb: Option<[u8; 3]>,
    /// Optional cell background fill color `[r, g, b]`.
    pub fill_rgb: Option<[u8; 3]>,
    /// Whether matched cell text is rendered bold.
    pub bold: bool,
    /// Optional semantic tag or badge attached to matched cells.
    pub label: Option<String>,
}

/// Conditional formatting rule targeting a single schedule column `field_key`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConditionalFormatRule {
    /// Target column [`ScheduleColumn::field_key`].
    pub field_key: String,
    /// Comparison predicate evaluated against each cell value in the column.
    pub op: ConditionalFormatOp,
    /// Cell style applied when `op` matches.
    pub style: ConditionalCellStyle,
}

/// Evaluates `rule` against a single cell `value`, returning `true` when the predicate matches.
#[must_use]
pub fn evaluate_conditional_rule(rule: &ConditionalFormatRule, value: &ScheduleValue) -> bool {
    match &rule.op {
        ConditionalFormatOp::Gt(threshold) => value
            .as_f64()
            .is_some_and(|v| v.is_finite() && threshold.is_finite() && v > *threshold),
        ConditionalFormatOp::Lt(threshold) => value
            .as_f64()
            .is_some_and(|v| v.is_finite() && threshold.is_finite() && v < *threshold),
        ConditionalFormatOp::Between { min, max } => value.as_f64().is_some_and(|v| {
            v.is_finite() && min.is_finite() && max.is_finite() && v >= *min && v <= *max
        }),
        ConditionalFormatOp::Equals(expected) => match (value.as_f64(), expected.as_f64()) {
            (Some(a), Some(b)) => a.is_finite() && b.is_finite() && (a - b).abs() <= 1e-12,
            (None, None) => match (value, expected) {
                (ScheduleValue::Text(a), ScheduleValue::Text(b)) => a == b,
                _ => false,
            },
            _ => false,
        },
        ConditionalFormatOp::Contains(needle) => match value {
            ScheduleValue::Text(haystack) => haystack
                .to_ascii_lowercase()
                .contains(&needle.to_ascii_lowercase()),
            ScheduleValue::Number(_) | ScheduleValue::Integer(_) => false,
        },
    }
}

/// Specification for compiling a grouped schedule with per-group subtotals and conditional
/// cell formatting rules.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupedScheduleSpec {
    /// Base schedule specification controlling filtering, columns, sorting, and totals.
    pub base: ScheduleSpec,
    /// Optional column `field_key` to group rows by (`None` places all rows in one `"ALL"` group).
    pub group_by: Option<String>,
    /// When `true`, orders groups descending by group key; otherwise ascending.
    pub group_descending: bool,
    /// When `true`, computes per-group subtotals for columns with `show_total == true`.
    pub show_group_subtotals: bool,
    /// Ordered conditional formatting rules applied to compiled cells (first match per cell wins).
    pub conditional_rules: Vec<ConditionalFormatRule>,
}

/// Single group section inside a [`GroupedScheduleTable`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduleGroupSection {
    /// Group key label (for example, `"Level 01"` or `"ALL"`).
    pub group_key: String,
    /// Rows belonging to this group.
    pub rows: Vec<ScheduleRow>,
    /// Per-group numeric subtotals keyed by `field_key` for columns with `show_total == true`.
    pub subtotals: BTreeMap<String, f64>,
    /// Matched conditional cell styles keyed by `(row_index_in_group, field_key)`.
    pub cell_styles: BTreeMap<(usize, String), ConditionalCellStyle>,
}

/// Compiled grouped schedule table with per-group subtotals, grand totals, and conditional styles.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupedScheduleTable {
    /// Schedule title.
    pub title: String,
    /// Ordered column definitions.
    pub columns: Vec<ScheduleColumn>,
    /// Ordered group sections.
    pub groups: Vec<ScheduleGroupSection>,
    /// Grand totals across all groups keyed by `field_key` for columns with `show_total == true`.
    pub grand_totals: BTreeMap<String, f64>,
}

impl GroupedScheduleTable {
    /// Serializes the grouped schedule table (including group header rows, per-group subtotal
    /// rows, and a grand `TOTAL` footer row when present) to deterministic CSV.
    #[must_use]
    pub fn to_csv(&self) -> String {
        let mut out = String::new();
        for (idx, col) in self.columns.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            push_csv_field(&mut out, &col.header);
        }
        out.push('\n');

        let mut cell_buf = String::new();
        for group in &self.groups {
            // Group header row
            let group_banner = format!("GROUP: {}", group.group_key);
            push_csv_field(&mut out, &group_banner);
            for _ in 1..self.columns.len() {
                out.push(',');
            }
            out.push('\n');

            // Group data rows
            for row in &group.rows {
                for (idx, col) in self.columns.iter().enumerate() {
                    if idx > 0 {
                        out.push(',');
                    }
                    if let Some(val) = row.cells.get(&col.field_key) {
                        match val {
                            ScheduleValue::Text(s) => push_csv_field(&mut out, s),
                            ScheduleValue::Integer(i) => {
                                cell_buf.clear();
                                let _ = write!(cell_buf, "{i}");
                                push_csv_field(&mut out, &cell_buf);
                            }
                            ScheduleValue::Number(v) => {
                                let dec = col.format_decimals;
                                cell_buf.clear();
                                let _ = write!(cell_buf, "{v:.dec$}");
                                push_csv_field(&mut out, &cell_buf);
                            }
                        }
                    }
                }
                out.push('\n');
            }

            // Per-group subtotal row
            if !group.subtotals.is_empty() {
                for (idx, col) in self.columns.iter().enumerate() {
                    if idx > 0 {
                        out.push(',');
                    }
                    if let Some(sub) = group.subtotals.get(&col.field_key) {
                        let dec = col.format_decimals;
                        let _ = write!(out, "{sub:.dec$}");
                    } else if idx == 0 {
                        let label = format!("SUBTOTAL ({})", group.group_key);
                        push_csv_field(&mut out, &label);
                    }
                }
                out.push('\n');
            }
        }

        if !self.grand_totals.is_empty() {
            for (idx, col) in self.columns.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                if let Some(total) = self.grand_totals.get(&col.field_key) {
                    let dec = col.format_decimals;
                    let _ = write!(out, "{total:.dec$}");
                } else if idx == 0 {
                    out.push_str("TOTAL");
                }
            }
            out.push('\n');
        }
        out
    }
}

/// Compiles a grouped [`GroupedScheduleTable`] from `graph` according to `spec`, computing
/// per-group subtotals, grand totals, and evaluating conditional formatting rules.
pub fn compile_grouped_schedule(
    graph: &PigGraph,
    spec: &GroupedScheduleSpec,
) -> Result<GroupedScheduleTable, DrawError> {
    let base_table = compile_schedule(graph, &spec.base)?;

    let mut grouped_map: BTreeMap<String, Vec<ScheduleRow>> = BTreeMap::new();
    for row in base_table.rows {
        let key = match &spec.group_by {
            Some(field) => {
                let raw = row
                    .cells
                    .get(field)
                    .map(|v| v.format_cell(0))
                    .unwrap_or_default();
                if raw.trim().is_empty() {
                    "UNGROUPED".to_owned()
                } else {
                    raw
                }
            }
            None => "ALL".to_owned(),
        };
        grouped_map.entry(key).or_default().push(row);
    }

    let mut entries: Vec<(String, Vec<ScheduleRow>)> = grouped_map.into_iter().collect();
    if spec.group_descending {
        entries.reverse();
    }

    let mut groups = Vec::with_capacity(entries.len());
    for (group_key, rows) in entries {
        let mut subtotals = BTreeMap::new();
        if spec.show_group_subtotals {
            for col in &base_table.columns {
                if col.show_total {
                    let sum: f64 = rows
                        .iter()
                        .filter_map(|r| r.cells.get(&col.field_key).and_then(ScheduleValue::as_f64))
                        .sum();
                    subtotals.insert(col.field_key.clone(), sum);
                }
            }
        }

        let mut cell_styles = BTreeMap::new();
        for (row_idx, row) in rows.iter().enumerate() {
            for rule in &spec.conditional_rules {
                if let Some(val) = row.cells.get(&rule.field_key)
                    && evaluate_conditional_rule(rule, val)
                {
                    cell_styles
                        .entry((row_idx, rule.field_key.clone()))
                        .or_insert_with(|| rule.style.clone());
                }
            }
        }

        groups.push(ScheduleGroupSection {
            group_key,
            rows,
            subtotals,
            cell_styles,
        });
    }

    Ok(GroupedScheduleTable {
        title: base_table.title,
        columns: base_table.columns,
        groups,
        grand_totals: base_table.totals,
    })
}

/// Compiles a live [`ScheduleTable`] from `graph` according to `spec`.
pub fn compile_schedule(graph: &PigGraph, spec: &ScheduleSpec) -> Result<ScheduleTable, DrawError> {
    if spec.columns.is_empty() {
        return Err(DrawError::InvalidSheet(
            "schedule specification must define at least one column".to_owned(),
        ));
    }

    let mut rows = Vec::new();
    for (&node_id, node) in graph.nodes() {
        if let Some(kind_filter) = spec.node_kind_filter
            && node.kind != kind_filter
        {
            continue;
        }
        if let Some(ref cat_filter) = spec.category_filter
            && !node_matches_category(node, cat_filter)
        {
            continue;
        }

        let (extracted, mut vars) = extract_node_fields(node);
        let mut cells = BTreeMap::new();

        for col in &spec.columns {
            if let Some(ref expr) = col.formula {
                let value = evaluate_formula(expr, &vars)?;
                cells.insert(col.field_key.clone(), ScheduleValue::Number(value));
                vars.insert(col.field_key.clone(), value);
            } else {
                let cell = extracted
                    .get(&col.field_key)
                    .cloned()
                    .unwrap_or_else(|| ScheduleValue::Text(String::new()));
                if let Some(num) = cell.as_f64()
                    && num.is_finite()
                {
                    vars.entry(col.field_key.clone()).or_insert(num);
                }
                cells.insert(col.field_key.clone(), cell);
            }
        }

        rows.push(ScheduleRow {
            node_id: Some(node_id),
            cells,
        });
    }

    if let Some(ref sort_key) = spec.sort_by {
        rows.sort_by(|a, b| {
            let ord = compare_opt_values(a.cells.get(sort_key), b.cells.get(sort_key))
                .then_with(|| a.node_id.cmp(&b.node_id));
            if spec.sort_descending {
                ord.reverse()
            } else {
                ord
            }
        });
    }

    let mut totals = BTreeMap::new();
    for col in &spec.columns {
        if col.show_total {
            let sum: f64 = rows
                .iter()
                .filter_map(|r| r.cells.get(&col.field_key).and_then(ScheduleValue::as_f64))
                .sum();
            totals.insert(col.field_key.clone(), sum);
        }
    }

    Ok(ScheduleTable {
        title: spec.title.clone(),
        columns: spec.columns.clone(),
        rows,
        totals,
    })
}

/// Applies an atomic, undoable schedule cell edit back to a [`PigNode`] via [`CommandBus`].
///
/// Supports `NodePayload::ScalarParam` (`"value"` and `"unit"`) and `NodePayload::CustomJson`
/// object fields.
pub fn apply_schedule_cell_edit(
    bus: &mut CommandBus,
    node_id: NodeId,
    field_key: &str,
    new_value: ScheduleValue,
    actor: ActorId,
    ts: u64,
) -> Result<CommandRecord, DrawError> {
    if let ScheduleValue::Number(v) = new_value
        && !v.is_finite()
    {
        return Err(DrawError::InvalidSheet(format!(
            "cannot write non-finite numeric value to field '{field_key}'"
        )));
    }

    let node = bus
        .graph()
        .get(node_id)
        .ok_or(PigError::NodeNotFound(node_id))?;

    let new_payload = match &node.payload {
        NodePayload::ScalarParam { value, unit } => match field_key {
            "value" => {
                let numeric = new_value.as_f64().ok_or_else(|| {
                    DrawError::InvalidSheet(format!(
                        "ScalarParam 'value' on node {node_id} requires a numeric ScheduleValue"
                    ))
                })?;
                NodePayload::ScalarParam {
                    value: numeric,
                    unit: unit.clone(),
                }
            }
            "unit" => match new_value {
                ScheduleValue::Text(s) => NodePayload::ScalarParam {
                    value: *value,
                    unit: s,
                },
                _ => {
                    return Err(DrawError::InvalidSheet(format!(
                        "ScalarParam 'unit' on node {node_id} requires a Text ScheduleValue"
                    )));
                }
            },
            other => {
                return Err(DrawError::InvalidSheet(format!(
                    "ScalarParam node {node_id} does not support schedule field '{other}'"
                )));
            }
        },
        NodePayload::CustomJson(val) => {
            let mut cloned = val.clone();
            let Some(obj) = cloned.as_object_mut() else {
                return Err(DrawError::InvalidSheet(format!(
                    "CustomJson payload on node {node_id} is not a JSON object"
                )));
            };
            let json_val = match new_value {
                ScheduleValue::Text(s) => serde_json::Value::String(s),
                ScheduleValue::Integer(i) => serde_json::Value::Number(i.into()),
                ScheduleValue::Number(f) => {
                    let num = serde_json::Number::from_f64(f).ok_or_else(|| {
                        DrawError::InvalidSheet(format!(
                            "non-finite float {f} cannot be serialized into JSON field '{field_key}'"
                        ))
                    })?;
                    serde_json::Value::Number(num)
                }
            };
            obj.insert(field_key.to_owned(), json_val);
            NodePayload::CustomJson(cloned)
        }
        _ => {
            return Err(DrawError::InvalidSheet(format!(
                "node {node_id} payload does not support two-way schedule writeback for '{field_key}'"
            )));
        }
    };

    let record = bus.apply(
        actor,
        ts,
        Command::SetPayload {
            id: node_id,
            payload: new_payload,
        },
    )?;
    Ok(record)
}

fn node_matches_category(node: &PigNode, cat_filter: &str) -> bool {
    let NodePayload::CustomJson(serde_json::Value::Object(map)) = &node.payload else {
        return false;
    };
    for key in ["category", "type"] {
        if let Some(serde_json::Value::String(s)) = map.get(key)
            && s.eq_ignore_ascii_case(cat_filter)
        {
            return true;
        }
    }
    false
}

fn extract_node_fields(node: &PigNode) -> (BTreeMap<String, ScheduleValue>, BTreeMap<String, f64>) {
    let mut fields = BTreeMap::new();
    let mut vars = BTreeMap::new();

    fields.insert("name".to_owned(), ScheduleValue::Text(node.name.clone()));
    fields.insert(
        "id".to_owned(),
        ScheduleValue::Integer(node.id.get().min(i64::MAX as u64) as i64),
    );
    fields.insert(
        "guid".to_owned(),
        ScheduleValue::Text(node.guid.as_str().to_owned()),
    );
    fields.insert(
        "kind".to_owned(),
        ScheduleValue::Text(format!("{:?}", node.kind)),
    );

    match &node.payload {
        NodePayload::ScalarParam { value, unit } => {
            fields.insert("value".to_owned(), ScheduleValue::Number(*value));
            fields.insert("unit".to_owned(), ScheduleValue::Text(unit.clone()));
            if value.is_finite() {
                vars.insert("value".to_owned(), *value);
            }
        }
        NodePayload::Level { elevation_m, name } => {
            fields.insert(
                "elevation_m".to_owned(),
                ScheduleValue::Number(*elevation_m),
            );
            fields.insert("level_name".to_owned(), ScheduleValue::Text(name.clone()));
            if elevation_m.is_finite() {
                vars.insert("elevation_m".to_owned(), *elevation_m);
            }
        }
        NodePayload::GridAxis { start, end, label } => {
            let length = (end[0] - start[0]).hypot(end[1] - start[1]);
            fields.insert("label".to_owned(), ScheduleValue::Text(label.clone()));
            fields.insert("length_m".to_owned(), ScheduleValue::Number(length));
            if length.is_finite() {
                vars.insert("length_m".to_owned(), length);
            }
        }
        NodePayload::BoxSolid { size, .. } => {
            let area = size[0] * size[1];
            let vol = area * size[2];
            for (k, v) in [
                ("width_m", size[0]),
                ("depth_m", size[1]),
                ("height_m", size[2]),
                ("area_m2", area),
                ("volume_m3", vol),
            ] {
                fields.insert(k.to_owned(), ScheduleValue::Number(v));
                if v.is_finite() {
                    vars.insert(k.to_owned(), v);
                }
            }
        }
        NodePayload::CylinderSolid { radius, height, .. } => {
            let vol = std::f64::consts::PI * radius * radius * height;
            for (k, v) in [
                ("radius_m", *radius),
                ("height_m", *height),
                ("volume_m3", vol),
            ] {
                fields.insert(k.to_owned(), ScheduleValue::Number(v));
                if v.is_finite() {
                    vars.insert(k.to_owned(), v);
                }
            }
        }
        NodePayload::CustomJson(serde_json::Value::Object(map)) => {
            if let Some(serde_json::Value::Object(params)) = map.get("parameters") {
                for (k, v) in params {
                    insert_json_field(k, v, &mut fields, &mut vars);
                }
            }
            for (k, v) in map {
                insert_json_field(k, v, &mut fields, &mut vars);
            }
        }
        NodePayload::DatumPlane { .. }
        | NodePayload::Placement { .. }
        | NodePayload::CustomJson(_)
        | NodePayload::CustomMsgPack(_) => {}
    }

    (fields, vars)
}

fn insert_json_field(
    key: &str,
    value: &serde_json::Value,
    fields: &mut BTreeMap<String, ScheduleValue>,
    vars: &mut BTreeMap<String, f64>,
) {
    match value {
        serde_json::Value::String(s) => {
            fields.insert(key.to_owned(), ScheduleValue::Text(s.clone()));
        }
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                fields.insert(key.to_owned(), ScheduleValue::Integer(i));
                vars.insert(key.to_owned(), i as f64);
            } else if let Some(f) = n.as_f64() {
                fields.insert(key.to_owned(), ScheduleValue::Number(f));
                if f.is_finite() {
                    vars.insert(key.to_owned(), f);
                }
            }
        }
        serde_json::Value::Bool(b) => {
            fields.insert(key.to_owned(), ScheduleValue::Text(b.to_string()));
        }
        _ => {}
    }
}

fn compare_opt_values(a: Option<&ScheduleValue>, b: Option<&ScheduleValue>) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (Some(va), Some(vb)) => match (va, vb) {
            (ScheduleValue::Integer(x), ScheduleValue::Integer(y)) => x.cmp(y),
            (ScheduleValue::Number(x), ScheduleValue::Number(y)) => x.total_cmp(y),
            (ScheduleValue::Integer(x), ScheduleValue::Number(y)) => (*x as f64).total_cmp(y),
            (ScheduleValue::Number(x), ScheduleValue::Integer(y)) => x.total_cmp(&(*y as f64)),
            (ScheduleValue::Text(x), ScheduleValue::Text(y)) => x.cmp(y),
            (ScheduleValue::Text(_), _) => Ordering::Greater,
            (_, ScheduleValue::Text(_)) => Ordering::Less,
        },
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use aecr_pig::{
        ActorId, CommandBus, ContentHash, ElementGuid, NodeId, NodeKind, NodePayload, PigGraph,
        PigNode,
    };
    use serde_json::json;

    use super::{
        ScheduleColumn, ScheduleSpec, ScheduleValue, apply_schedule_cell_edit, compile_schedule,
        evaluate_formula,
    };
    use crate::error::DrawError;

    #[test]
    fn formula_evaluator_precedence_unary_parens_and_errors() -> Result<(), DrawError> {
        let mut vars = BTreeMap::new();
        vars.insert("width".to_owned(), 0.9);
        vars.insert("height".to_owned(), 2.1);
        vars.insert("count".to_owned(), 4.0);

        let area = evaluate_formula("width * height * count", &vars)?;
        assert!((area - 7.56).abs() < 1e-12);

        let complex = evaluate_formula("-(width + 0.1) * (height - 0.1) / 2", &vars)?;
        assert!((complex - (-1.0)).abs() < 1e-12);

        // Division by zero, unknown var, syntax error, and NaN var all fail cleanly.
        assert!(evaluate_formula("width / (count - 4)", &vars).is_err());
        assert!(evaluate_formula("width * missing_var", &vars).is_err());
        assert!(evaluate_formula("(width + height", &vars).is_err());
        assert!(evaluate_formula("", &vars).is_err());

        vars.insert("bad".to_owned(), f64::NAN);
        assert!(evaluate_formula("bad + 1", &vars).is_err());
        Ok(())
    }

    #[test]
    fn compile_schedule_and_two_way_command_bus_writeback_with_undo() -> Result<(), DrawError> {
        let mut graph = PigGraph::new();
        graph.insert_node(PigNode {
            id: NodeId(10),
            guid: ElementGuid::from_seed(b"door-d01"),
            name: "D-01".to_owned(),
            kind: NodeKind::Opening,
            inputs: vec![],
            anchors: vec![],
            payload: NodePayload::CustomJson(json!({
                "category": "Door",
                "width_m": 0.9,
                "height_m": 2.1,
                "unit_cost": 450.0
            })),
            content_hash: ContentHash::ZERO,
        })?;
        graph.insert_node(PigNode {
            id: NodeId(11),
            guid: ElementGuid::from_seed(b"door-d02"),
            name: "D-02".to_owned(),
            kind: NodeKind::Opening,
            inputs: vec![],
            anchors: vec![],
            payload: NodePayload::CustomJson(json!({
                "category": "Door",
                "width_m": 1.2,
                "height_m": 2.1,
                "unit_cost": 650.0
            })),
            content_hash: ContentHash::ZERO,
        })?;
        graph.insert_node(PigNode {
            id: NodeId(20),
            guid: ElementGuid::from_seed(b"param-wall-h"),
            name: "WallHeight".to_owned(),
            kind: NodeKind::Parameter,
            inputs: vec![],
            anchors: vec![],
            payload: NodePayload::ScalarParam {
                value: 3.0,
                unit: "m".to_owned(),
            },
            content_hash: ContentHash::ZERO,
        })?;

        let spec = ScheduleSpec {
            title: "DOOR SCHEDULE".to_owned(),
            node_kind_filter: Some(NodeKind::Opening),
            category_filter: Some("Door".to_owned()),
            columns: vec![
                ScheduleColumn {
                    header: "Mark".to_owned(),
                    field_key: "name".to_owned(),
                    formula: None,
                    format_decimals: 0,
                    show_total: false,
                },
                ScheduleColumn {
                    header: "Width (m)".to_owned(),
                    field_key: "width_m".to_owned(),
                    formula: None,
                    format_decimals: 2,
                    show_total: false,
                },
                ScheduleColumn {
                    header: "Area (m2)".to_owned(),
                    field_key: "area_m2".to_owned(),
                    formula: Some("width_m * height_m".to_owned()),
                    format_decimals: 2,
                    show_total: true,
                },
                ScheduleColumn {
                    header: "Cost".to_owned(),
                    field_key: "unit_cost".to_owned(),
                    formula: None,
                    format_decimals: 2,
                    show_total: true,
                },
            ],
            sort_by: Some("width_m".to_owned()),
            sort_descending: true,
        };

        let table = compile_schedule(&graph, &spec)?;
        assert_eq!(table.rows.len(), 2);
        assert_eq!(table.rows[0].node_id, Some(NodeId(11)));
        assert_eq!(table.rows[1].node_id, Some(NodeId(10)));
        assert!((table.totals.get("unit_cost").copied().unwrap_or(0.0) - 1100.0).abs() < 1e-9);
        assert!(
            (table.totals.get("area_m2").copied().unwrap_or(0.0) - (0.9 * 2.1 + 1.2 * 2.1)).abs()
                < 1e-9
        );

        // Two-way writeback to CustomJson and ScalarParam via CommandBus with exact undo.
        let mut bus = CommandBus::with_graph(graph);
        let pre_hash = bus.graph().root_hash();
        let rec = apply_schedule_cell_edit(
            &mut bus,
            NodeId(10),
            "width_m",
            ScheduleValue::Number(1.0),
            ActorId::new("architect"),
            1_700_000_000,
        )?;
        assert_eq!(rec.pre_root_hash, pre_hash);
        assert_ne!(rec.post_root_hash, pre_hash);

        let updated = compile_schedule(bus.graph(), &spec)?;
        assert!(
            (updated.totals.get("area_m2").copied().unwrap_or(0.0) - (1.0 * 2.1 + 1.2 * 2.1)).abs()
                < 1e-9
        );

        let _ = bus.undo()?;
        assert_eq!(bus.graph().root_hash(), pre_hash);

        let _ = apply_schedule_cell_edit(
            &mut bus,
            NodeId(20),
            "value",
            ScheduleValue::Number(3.4),
            ActorId::new("architect"),
            1_700_000_001,
        )?;
        let param_node = bus
            .graph()
            .get(NodeId(20))
            .ok_or_else(|| DrawError::InvalidSheet("missing param node".to_owned()))?;
        assert_eq!(
            param_node.payload,
            NodePayload::ScalarParam {
                value: 3.4,
                unit: "m".to_owned()
            }
        );
        Ok(())
    }

    #[test]
    fn formula_evaluator_supports_builtin_functions_and_comparisons() -> Result<(), DrawError> {
        let mut vars = BTreeMap::new();
        vars.insert("a".to_owned(), 2.0);
        vars.insert("b".to_owned(), 5.0);
        vars.insert("c".to_owned(), -3.25);

        assert!((evaluate_formula("SUM(a, b, 3)", &vars)? - 10.0).abs() < 1e-12);
        assert!((evaluate_formula("AVG(a, b, 5)", &vars)? - 4.0).abs() < 1e-12);
        assert!((evaluate_formula("MIN(a, b, c)", &vars)? - (-3.25)).abs() < 1e-12);
        assert!((evaluate_formula("MAX(a, b, c)", &vars)? - 5.0).abs() < 1e-12);
        assert!((evaluate_formula("ABS(c)", &vars)? - 3.25).abs() < 1e-12);
        assert!((evaluate_formula("ROUND(6.4567, 2)", &vars)? - 6.46).abs() < 1e-12);
        assert!((evaluate_formula("ROUND(3.6)", &vars)? - 4.0).abs() < 1e-12);

        // Comparisons and IF branching
        assert!((evaluate_formula("IF(b > a, b * 10, a * 10)", &vars)? - 50.0).abs() < 1e-12);
        assert!((evaluate_formula("IF(b < a, 1, 2)", &vars)? - 2.0).abs() < 1e-12);
        assert!((evaluate_formula("IF(a >= 2, 1, 0)", &vars)? - 1.0).abs() < 1e-12);
        assert!((evaluate_formula("IF(a <= 2, 1, 0)", &vars)? - 1.0).abs() < 1e-12);
        assert!((evaluate_formula("IF(a + 3 == b, 7, 9)", &vars)? - 7.0).abs() < 1e-12);
        assert!((evaluate_formula("IF(a != b, 11, 0)", &vars)? - 11.0).abs() < 1e-12);

        // Arity and unknown function errors
        assert!(evaluate_formula("SUM()", &vars).is_err());
        assert!(evaluate_formula("ABS(1, 2)", &vars).is_err());
        assert!(evaluate_formula("IF(1, 2)", &vars).is_err());
        assert!(evaluate_formula("NOPE(1)", &vars).is_err());
        Ok(())
    }

    #[test]
    fn grouped_schedule_subtotals_conditional_formatting_and_csv() -> Result<(), DrawError> {
        use super::{
            ConditionalCellStyle, ConditionalFormatOp, ConditionalFormatRule, GroupedScheduleSpec,
            compile_grouped_schedule, evaluate_conditional_rule,
        };

        let mut graph = PigGraph::new();
        for (id, name, level, cost, fire) in [
            (1, "D-101", "Level 01", 400.0, "FD-30"),
            (2, "D-102", "Level 01", 950.0, "FD-60 Fire"),
            (3, "D-201", "Level 02", 620.0, "FD-30"),
        ] {
            graph.insert_node(PigNode {
                id: NodeId(id),
                guid: ElementGuid::from_seed(name.as_bytes()),
                name: name.to_owned(),
                kind: NodeKind::Opening,
                inputs: vec![],
                anchors: vec![],
                payload: NodePayload::CustomJson(json!({
                    "category": "Door",
                    "level": level,
                    "unit_cost": cost,
                    "fire_rating": fire
                })),
                content_hash: ContentHash::ZERO,
            })?;
        }

        let high_cost_style = ConditionalCellStyle {
            text_rgb: Some([180, 0, 0]),
            fill_rgb: Some([255, 230, 230]),
            bold: true,
            label: Some("HIGH_COST".to_owned()),
        };
        let fire_style = ConditionalCellStyle {
            text_rgb: Some([200, 100, 0]),
            fill_rgb: None,
            bold: true,
            label: Some("FIRE_RATED".to_owned()),
        };

        // Direct conditional rule checks across all 5 operators.
        let rule_between = ConditionalFormatRule {
            field_key: "unit_cost".to_owned(),
            op: ConditionalFormatOp::Between {
                min: 500.0,
                max: 700.0,
            },
            style: ConditionalCellStyle::default(),
        };
        assert!(evaluate_conditional_rule(
            &rule_between,
            &ScheduleValue::Number(620.0)
        ));
        assert!(!evaluate_conditional_rule(
            &rule_between,
            &ScheduleValue::Number(950.0)
        ));

        let rule_lt = ConditionalFormatRule {
            field_key: "unit_cost".to_owned(),
            op: ConditionalFormatOp::Lt(500.0),
            style: ConditionalCellStyle::default(),
        };
        assert!(evaluate_conditional_rule(
            &rule_lt,
            &ScheduleValue::Number(400.0)
        ));

        let rule_eq = ConditionalFormatRule {
            field_key: "level".to_owned(),
            op: ConditionalFormatOp::Equals(ScheduleValue::Text("Level 01".to_owned())),
            style: ConditionalCellStyle::default(),
        };
        assert!(evaluate_conditional_rule(
            &rule_eq,
            &ScheduleValue::Text("Level 01".to_owned())
        ));

        let spec = GroupedScheduleSpec {
            base: ScheduleSpec {
                title: "GROUPED DOOR SCHEDULE".to_owned(),
                node_kind_filter: Some(NodeKind::Opening),
                category_filter: Some("Door".to_owned()),
                columns: vec![
                    ScheduleColumn {
                        header: "Mark".to_owned(),
                        field_key: "name".to_owned(),
                        formula: None,
                        format_decimals: 0,
                        show_total: false,
                    },
                    ScheduleColumn {
                        header: "Level".to_owned(),
                        field_key: "level".to_owned(),
                        formula: None,
                        format_decimals: 0,
                        show_total: false,
                    },
                    ScheduleColumn {
                        header: "Fire Rating".to_owned(),
                        field_key: "fire_rating".to_owned(),
                        formula: None,
                        format_decimals: 0,
                        show_total: false,
                    },
                    ScheduleColumn {
                        header: "Cost".to_owned(),
                        field_key: "unit_cost".to_owned(),
                        formula: None,
                        format_decimals: 2,
                        show_total: true,
                    },
                    ScheduleColumn {
                        header: "Surcharge".to_owned(),
                        field_key: "surcharge".to_owned(),
                        formula: Some(
                            "IF(unit_cost > 800, ROUND(unit_cost * 0.1, 2), 0)".to_owned(),
                        ),
                        format_decimals: 2,
                        show_total: true,
                    },
                ],
                sort_by: Some("name".to_owned()),
                sort_descending: false,
            },
            group_by: Some("level".to_owned()),
            group_descending: false,
            show_group_subtotals: true,
            conditional_rules: vec![
                ConditionalFormatRule {
                    field_key: "unit_cost".to_owned(),
                    op: ConditionalFormatOp::Gt(800.0),
                    style: high_cost_style.clone(),
                },
                ConditionalFormatRule {
                    field_key: "fire_rating".to_owned(),
                    op: ConditionalFormatOp::Contains("fire".to_owned()),
                    style: fire_style.clone(),
                },
            ],
        };

        let grouped = compile_grouped_schedule(&graph, &spec)?;
        assert_eq!(grouped.groups.len(), 2);
        assert_eq!(grouped.groups[0].group_key, "Level 01");
        assert_eq!(grouped.groups[0].rows.len(), 2);
        assert!(
            (grouped.groups[0]
                .subtotals
                .get("unit_cost")
                .copied()
                .unwrap_or(0.0)
                - 1350.0)
                .abs()
                < 1e-9
        );
        assert!(
            (grouped.groups[0]
                .subtotals
                .get("surcharge")
                .copied()
                .unwrap_or(0.0)
                - 95.0)
                .abs()
                < 1e-9
        );
        assert_eq!(
            grouped.groups[0]
                .cell_styles
                .get(&(1, "unit_cost".to_owned())),
            Some(&high_cost_style)
        );
        assert_eq!(
            grouped.groups[0]
                .cell_styles
                .get(&(1, "fire_rating".to_owned())),
            Some(&fire_style)
        );

        assert_eq!(grouped.groups[1].group_key, "Level 02");
        assert_eq!(grouped.groups[1].rows.len(), 1);
        assert!(
            (grouped
                .grand_totals
                .get("unit_cost")
                .copied()
                .unwrap_or(0.0)
                - 1970.0)
                .abs()
                < 1e-9
        );

        let csv = grouped.to_csv();
        assert!(csv.contains("Mark,Level,Fire Rating,Cost,Surcharge"));
        assert!(csv.contains("GROUP: Level 01"));
        assert!(csv.contains("SUBTOTAL (Level 01),,,1350.00,95.00"));
        assert!(csv.contains("GROUP: Level 02"));
        assert!(csv.contains("SUBTOTAL (Level 02),,,620.00,0.00"));
        assert!(csv.contains("TOTAL,,,1970.00,95.00"));
        Ok(())
    }
}
