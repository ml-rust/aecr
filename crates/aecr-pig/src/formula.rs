//! Deterministic pure-Rust parametric expression evaluator for family parameters.

use std::collections::{BTreeMap, BTreeSet};

use crate::error::PigError;

/// Maximum nesting depth allowed in a single parametric expression.
const MAX_EXPR_DEPTH: usize = 64;

/// Maximum dependency chain depth allowed across interdependent parameter formulas.
const MAX_FORMULA_CHAIN_DEPTH: usize = 64;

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
}

fn tokenize(expr: &str) -> Result<Vec<Token>, PigError> {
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
            c if c.is_ascii_digit() || c == b'.' => {
                let start = i;
                let mut seen_dot = c == b'.';
                i += 1;
                while i < bytes.len() {
                    let ch = bytes[i];
                    if ch.is_ascii_digit() {
                        i += 1;
                    } else if ch == b'.' && !seen_dot {
                        seen_dot = true;
                        i += 1;
                    } else {
                        break;
                    }
                }
                if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
                    let exp_start = i;
                    i += 1;
                    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
                        i += 1;
                    }
                    let digits_start = i;
                    while i < bytes.len() && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                    if i == digits_start {
                        return Err(PigError::InvalidParameter(format!(
                            "malformed exponent in formula at byte {exp_start}: '{expr}'"
                        )));
                    }
                }
                let slice = expr.get(start..i).ok_or_else(|| {
                    PigError::InvalidParameter(format!("invalid numeric slice in formula '{expr}'"))
                })?;
                let val: f64 = slice.parse().map_err(|_| {
                    PigError::InvalidParameter(format!(
                        "invalid numeric literal '{slice}' in formula '{expr}'"
                    ))
                })?;
                if !val.is_finite() {
                    return Err(PigError::InvalidParameter(format!(
                        "non-finite numeric literal '{slice}' in formula '{expr}'"
                    )));
                }
                tokens.push(Token::Number(val));
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let start = i;
                i += 1;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let ident = expr.get(start..i).ok_or_else(|| {
                    PigError::InvalidParameter(format!(
                        "invalid identifier slice in formula '{expr}'"
                    ))
                })?;
                tokens.push(Token::Ident(ident.to_owned()));
            }
            _ => {
                return Err(PigError::InvalidParameter(format!(
                    "unexpected character '{}' at byte {i} in formula '{expr}'",
                    b as char
                )));
            }
        }
    }

    if tokens.is_empty() {
        return Err(PigError::InvalidParameter(
            "parametric formula must not be empty".to_owned(),
        ));
    }

    Ok(tokens)
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    params: &'a BTreeMap<String, f64>,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&'a Token> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<&'a Token> {
        let tok = self.tokens.get(self.pos)?;
        self.pos += 1;
        Some(tok)
    }

    fn parse_expr(&mut self, depth: usize) -> Result<f64, PigError> {
        if depth > MAX_EXPR_DEPTH {
            return Err(PigError::InvalidParameter(format!(
                "formula nesting depth exceeded limit of {MAX_EXPR_DEPTH}"
            )));
        }
        let mut lhs = self.parse_term(depth + 1)?;
        while let Some(tok) = self.peek() {
            match tok {
                Token::Plus => {
                    let _ = self.next();
                    let rhs = self.parse_term(depth + 1)?;
                    lhs += rhs;
                    check_finite_result(lhs, "addition")?;
                }
                Token::Minus => {
                    let _ = self.next();
                    let rhs = self.parse_term(depth + 1)?;
                    lhs -= rhs;
                    check_finite_result(lhs, "subtraction")?;
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn parse_term(&mut self, depth: usize) -> Result<f64, PigError> {
        if depth > MAX_EXPR_DEPTH {
            return Err(PigError::InvalidParameter(format!(
                "formula nesting depth exceeded limit of {MAX_EXPR_DEPTH}"
            )));
        }
        let mut lhs = self.parse_unary(depth + 1)?;
        while let Some(tok) = self.peek() {
            match tok {
                Token::Star => {
                    let _ = self.next();
                    let rhs = self.parse_unary(depth + 1)?;
                    lhs *= rhs;
                    check_finite_result(lhs, "multiplication")?;
                }
                Token::Slash => {
                    let _ = self.next();
                    let rhs = self.parse_unary(depth + 1)?;
                    if rhs == 0.0 {
                        return Err(PigError::InvalidParameter(
                            "division by zero in parametric formula".to_owned(),
                        ));
                    }
                    lhs /= rhs;
                    check_finite_result(lhs, "division")?;
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self, depth: usize) -> Result<f64, PigError> {
        if depth > MAX_EXPR_DEPTH {
            return Err(PigError::InvalidParameter(format!(
                "formula nesting depth exceeded limit of {MAX_EXPR_DEPTH}"
            )));
        }
        match self.peek() {
            Some(Token::Plus) => {
                let _ = self.next();
                self.parse_unary(depth + 1)
            }
            Some(Token::Minus) => {
                let _ = self.next();
                let val = self.parse_unary(depth + 1)?;
                let neg = -val;
                check_finite_result(neg, "negation")?;
                Ok(neg)
            }
            _ => self.parse_primary(depth + 1),
        }
    }

    fn parse_primary(&mut self, depth: usize) -> Result<f64, PigError> {
        if depth > MAX_EXPR_DEPTH {
            return Err(PigError::InvalidParameter(format!(
                "formula nesting depth exceeded limit of {MAX_EXPR_DEPTH}"
            )));
        }
        let tok = self.next().ok_or_else(|| {
            PigError::InvalidParameter("unexpected end of parametric formula".to_owned())
        })?;
        match tok {
            Token::Number(val) => Ok(*val),
            Token::Ident(name) => {
                if matches!(self.peek(), Some(Token::LParen)) {
                    let _ = self.next();
                    let mut args = Vec::new();
                    if !matches!(self.peek(), Some(Token::RParen)) {
                        loop {
                            args.push(self.parse_expr(depth + 1)?);
                            match self.peek() {
                                Some(Token::Comma) => {
                                    let _ = self.next();
                                }
                                Some(Token::RParen) => break,
                                other => {
                                    return Err(PigError::InvalidParameter(format!(
                                        "expected ',' or ')' in call to '{name}', got {other:?}"
                                    )));
                                }
                            }
                        }
                    }
                    if !matches!(self.next(), Some(Token::RParen)) {
                        return Err(PigError::InvalidParameter(format!(
                            "missing closing ')' in call to '{name}'"
                        )));
                    }
                    eval_builtin_function(name, &args)
                } else {
                    let val = self.params.get(name).copied().ok_or_else(|| {
                        PigError::InvalidParameter(format!(
                            "unknown parameter '{name}' in parametric formula"
                        ))
                    })?;
                    if !val.is_finite() {
                        return Err(PigError::InvalidParameter(format!(
                            "parameter '{name}' has non-finite value {val}"
                        )));
                    }
                    Ok(val)
                }
            }
            Token::LParen => {
                let val = self.parse_expr(depth + 1)?;
                if !matches!(self.next(), Some(Token::RParen)) {
                    return Err(PigError::InvalidParameter(
                        "unmatched '(' in parametric formula".to_owned(),
                    ));
                }
                Ok(val)
            }
            other => Err(PigError::InvalidParameter(format!(
                "unexpected token {other:?} in parametric formula"
            ))),
        }
    }
}

fn eval_builtin_function(name: &str, args: &[f64]) -> Result<f64, PigError> {
    match name {
        "min" => {
            if args.len() < 2 {
                return Err(PigError::InvalidParameter(format!(
                    "function 'min' requires at least 2 arguments, got {}",
                    args.len()
                )));
            }
            let mut acc = args[0];
            for &v in &args[1..] {
                acc = acc.min(v);
            }
            check_finite_result(acc, "min")?;
            Ok(acc)
        }
        "max" => {
            if args.len() < 2 {
                return Err(PigError::InvalidParameter(format!(
                    "function 'max' requires at least 2 arguments, got {}",
                    args.len()
                )));
            }
            let mut acc = args[0];
            for &v in &args[1..] {
                acc = acc.max(v);
            }
            check_finite_result(acc, "max")?;
            Ok(acc)
        }
        "abs" => {
            let x = expect_single_arg(name, args)?;
            let res = x.abs();
            check_finite_result(res, "abs")?;
            Ok(res)
        }
        "sqrt" => {
            let x = expect_single_arg(name, args)?;
            if x < 0.0 {
                return Err(PigError::InvalidParameter(format!(
                    "sqrt domain error: negative input {x}"
                )));
            }
            let res = x.sqrt();
            check_finite_result(res, "sqrt")?;
            Ok(res)
        }
        "round" => {
            let x = expect_single_arg(name, args)?;
            let res = x.round();
            check_finite_result(res, "round")?;
            Ok(res)
        }
        "floor" => {
            let x = expect_single_arg(name, args)?;
            let res = x.floor();
            check_finite_result(res, "floor")?;
            Ok(res)
        }
        "ceil" => {
            let x = expect_single_arg(name, args)?;
            let res = x.ceil();
            check_finite_result(res, "ceil")?;
            Ok(res)
        }
        _ => Err(PigError::InvalidParameter(format!(
            "unknown function '{name}' in parametric formula"
        ))),
    }
}

fn expect_single_arg(name: &str, args: &[f64]) -> Result<f64, PigError> {
    if args.len() != 1 {
        return Err(PigError::InvalidParameter(format!(
            "function '{name}' requires exactly 1 argument, got {}",
            args.len()
        )));
    }
    Ok(args[0])
}

fn check_finite_result(val: f64, op: &str) -> Result<(), PigError> {
    if !val.is_finite() {
        return Err(PigError::InvalidParameter(format!(
            "parametric formula {op} produced non-finite result"
        )));
    }
    Ok(())
}

/// Evaluates a deterministic arithmetic formula against named scalar parameters.
///
/// Supports `+`, `-`, `*`, `/`, unary `+`/`-`, parentheses, named parameter references,
/// and built-in functions `min`, `max`, `abs`, `sqrt`, `round`, `floor`, and `ceil`
/// with a strict nesting depth guard.
pub fn evaluate_param_formula(expr: &str, params: &BTreeMap<String, f64>) -> Result<f64, PigError> {
    let tokens = tokenize(expr)?;
    let mut parser = Parser {
        tokens: &tokens,
        pos: 0,
        params,
    };
    let result = parser.parse_expr(0)?;
    if parser.pos != tokens.len() {
        return Err(PigError::InvalidParameter(format!(
            "unexpected trailing tokens in parametric formula '{expr}'"
        )));
    }
    check_finite_result(result, "evaluation")?;
    Ok(result)
}

/// Extracts all identifier references (excluding function call names) from a formula expression.
fn extract_referenced_params(expr: &str) -> Result<Vec<String>, PigError> {
    let tokens = tokenize(expr)?;
    let mut refs = Vec::new();
    for (idx, tok) in tokens.iter().enumerate() {
        if let Token::Ident(name) = tok {
            let is_call = matches!(tokens.get(idx + 1), Some(Token::LParen));
            if !is_call {
                refs.push(name.clone());
            }
        }
    }
    Ok(refs)
}

/// Evaluates a map of potentially interdependent parameter formulas against `base_params`
/// in deterministic topological order with cycle and depth guards.
///
/// Returns the evaluated scalar value for every key present in `formulas`.
pub(crate) fn evaluate_param_formula_set(
    base_params: &BTreeMap<String, f64>,
    formulas: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, f64>, PigError> {
    for (k, &v) in base_params {
        if !v.is_finite() {
            return Err(PigError::InvalidParameter(format!(
                "base parameter '{k}' has non-finite value {v}"
            )));
        }
    }

    let mut resolved = base_params.clone();
    let mut evaluated = BTreeMap::new();
    let mut visiting = BTreeSet::new();

    for key in formulas.keys() {
        eval_formula_key(
            key,
            formulas,
            &mut resolved,
            &mut evaluated,
            &mut visiting,
            0,
        )?;
    }

    Ok(evaluated)
}

fn eval_formula_key(
    key: &str,
    formulas: &BTreeMap<String, String>,
    resolved: &mut BTreeMap<String, f64>,
    evaluated: &mut BTreeMap<String, f64>,
    visiting: &mut BTreeSet<String>,
    depth: usize,
) -> Result<f64, PigError> {
    if let Some(&val) = evaluated.get(key) {
        return Ok(val);
    }
    if depth > MAX_FORMULA_CHAIN_DEPTH {
        return Err(PigError::InvalidParameter(format!(
            "parametric formula dependency depth exceeded limit of {MAX_FORMULA_CHAIN_DEPTH} at '{key}'"
        )));
    }
    if !visiting.insert(key.to_owned()) {
        return Err(PigError::InvalidParameter(format!(
            "cycle detected in parametric formulas involving '{key}'"
        )));
    }

    let expr = formulas.get(key).ok_or_else(|| {
        PigError::InvalidParameter(format!("missing formula definition for '{key}'"))
    })?;
    let deps = extract_referenced_params(expr)?;
    for dep in deps {
        if dep == key {
            return Err(PigError::InvalidParameter(format!(
                "cycle detected in parametric formulas involving '{key}'"
            )));
        }
        if formulas.contains_key(&dep) && !evaluated.contains_key(&dep) {
            let _ = eval_formula_key(&dep, formulas, resolved, evaluated, visiting, depth + 1)?;
        }
    }

    let value = evaluate_param_formula(expr, resolved)?;
    visiting.remove(key);
    resolved.insert(key.to_owned(), value);
    evaluated.insert(key.to_owned(), value);
    Ok(value)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{evaluate_param_formula, evaluate_param_formula_set};
    use crate::error::PigError;

    #[test]
    fn evaluates_arithmetic_precedence_and_builtin_functions() -> Result<(), PigError> {
        let mut params = BTreeMap::new();
        params.insert("width_m".to_owned(), 2.5);
        params.insert("height_m".to_owned(), 3.0);
        params.insert("offset_m".to_owned(), -0.4);

        let v1 = evaluate_param_formula("width_m + height_m * 2", &params)?;
        assert!((v1 - 8.5).abs() < 1e-12);

        let v2 = evaluate_param_formula("(width_m + height_m) * 2", &params)?;
        assert!((v2 - 11.0).abs() < 1e-12);

        let v3 = evaluate_param_formula(
            "min(width_m, height_m, 1.8) + max(0.5, abs(offset_m))",
            &params,
        )?;
        assert!((v3 - 2.3).abs() < 1e-12);

        let v4 = evaluate_param_formula("sqrt(width_m * width_m + height_m * height_m)", &params)?;
        assert!((v4 - (2.5_f64.hypot(3.0))).abs() < 1e-12);

        let v5 = evaluate_param_formula("round(2.6) + floor(2.9) + ceil(2.1)", &params)?;
        assert!((v5 - 8.0).abs() < 1e-12);

        let v6 = evaluate_param_formula("-offset_m / 2.0", &params)?;
        assert!((v6 - 0.2).abs() < 1e-12);

        Ok(())
    }

    #[test]
    fn rejects_invalid_expressions_div_by_zero_and_deep_nesting() {
        let params = BTreeMap::new();
        assert!(evaluate_param_formula("", &params).is_err());
        assert!(evaluate_param_formula("1 / 0", &params).is_err());
        assert!(evaluate_param_formula("sqrt(-1)", &params).is_err());
        assert!(evaluate_param_formula("unknown_param + 1", &params).is_err());
        assert!(evaluate_param_formula("min(1)", &params).is_err());
        assert!(evaluate_param_formula("abs(1, 2)", &params).is_err());
        assert!(evaluate_param_formula("foo(1)", &params).is_err());
        assert!(evaluate_param_formula("1 + 2 3", &params).is_err());

        let deep = format!("{}1{}", "(".repeat(80), ")".repeat(80));
        assert!(evaluate_param_formula(&deep, &params).is_err());
    }

    #[test]
    fn formula_set_resolves_dependencies_and_detects_cycles() -> Result<(), PigError> {
        let mut base = BTreeMap::new();
        base.insert("width_m".to_owned(), 1.2);
        base.insert("height_m".to_owned(), 2.4);

        let mut formulas = BTreeMap::new();
        formulas.insert(
            "perimeter_m".to_owned(),
            "2 * (width_m + height_m)".to_owned(),
        );
        formulas.insert("area_m2".to_owned(), "width_m * height_m".to_owned());
        formulas.insert(
            "diag_m".to_owned(),
            "sqrt(width_m * width_m + height_m * height_m)".to_owned(),
        );
        formulas.insert("ratio".to_owned(), "perimeter_m / area_m2".to_owned());

        let evaluated = evaluate_param_formula_set(&base, &formulas)?;
        assert!((evaluated["perimeter_m"] - 7.2).abs() < 1e-12);
        assert!((evaluated["area_m2"] - 2.88).abs() < 1e-12);
        assert!((evaluated["ratio"] - (7.2 / 2.88)).abs() < 1e-12);

        let mut cyclic = BTreeMap::new();
        cyclic.insert("a".to_owned(), "b + 1".to_owned());
        cyclic.insert("b".to_owned(), "a + 1".to_owned());
        assert!(evaluate_param_formula_set(&base, &cyclic).is_err());

        let mut self_cycle = BTreeMap::new();
        self_cycle.insert("a".to_owned(), "a * 2".to_owned());
        assert!(evaluate_param_formula_set(&base, &self_cycle).is_err());
        Ok(())
    }
}
