//! Line-by-line scratchpad math engine for `infynitae-calc`.
//!
//! Designed for everyday summing, splitting loot/money, and Arma mortar calculations:
//! - Variables (`loot = 250k`, `each = loot / 4`) and labeled colon entries (`Ammo: 45k`).
//! - Shorthand suffixes (`k` = 1e3, `m` = 1e6, `b` = 1e9), `_` separators, `0x`/`0b` radix,
//!   percentages (`15% of 80`, `200 - 15%`, `200 + 10%`, `50%`), `×` / `÷`, and `^` power.
//! - Rolling block builtins: `ans`/`prev`, `sum`/`total`, `avg`/`mean`, `count` (reset on blank
//!   lines, plain heading lines, or after a `sum`/`total` line).
//! - Trig in **degrees** by default (`sin`, `cos`, `tan`, `asin`, `acos`, `atan`, `atan2`), plus
//!   `rad`/`deg`, `sinr`/`cosr`/`tanr`, `hypot`, `bearing(dx, dy)`, `deg2mil`, `mil2deg`, `sqrt`,
//!   `cbrt`, `abs`, `round`, `floor`, `ceil`, `min`, `max`, `pow`, `ln`, `log10`, `log2`, `exp`,
//!   `clamp`, and constants `pi`, `tau`, `e`.
//! - Plain prose lines and `#` / `//` inline comments are treated cleanly as notes, never errors.

use std::collections::HashMap;
use std::f64::consts::{E, PI, TAU};

const MAX_DEPTH: usize = 64;

#[derive(Clone, Debug, PartialEq)]
pub enum LineEval {
    /// Empty or whitespace-only line (resets rolling block sum).
    Blank,
    /// Pure text note or heading (e.g. `# Stalzone split` or `Mortar target:`).
    Note { heading: bool },
    /// Successfully evaluated expression or assignment.
    Value {
        value: f64,
        /// Display string with readable thousand separators (e.g. `250,000` or `62,500.5`).
        formatted: String,
        /// Clean ungrouped numeric string for clipboard copy (e.g. `250000` or `62500.5`).
        raw_copy: String,
        /// Assigned variable name, if the line was `name = expr`.
        assigned: Option<String>,
    },
    /// Evaluation or syntax error on a line that clearly intended math.
    Error(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SheetEval {
    pub lines: Vec<LineEval>,
    /// Rolling sum of the active (bottom-most non-empty) block, when it has >= 2 values.
    pub active_block_sum: Option<f64>,
    pub active_block_count: usize,
}

/// Evaluates an entire multi-line scratchpad page top-to-bottom.
pub fn evaluate_sheet(text: &str) -> SheetEval {
    let mut vars: HashMap<String, f64> = HashMap::new();
    let mut last_ans: Option<f64> = None;
    let mut block_values: Vec<f64> = Vec::new();
    let mut lines = Vec::new();

    for raw_line in text.split('\n') {
        let line = raw_line.trim_end_matches('\r');
        let eval = eval_line(line, &mut vars, &mut last_ans, &mut block_values);
        lines.push(eval);
    }

    let (active_block_sum, active_block_count) = if block_values.len() >= 2 {
        (Some(block_values.iter().sum()), block_values.len())
    } else {
        (None, block_values.len())
    };

    SheetEval {
        lines,
        active_block_sum,
        active_block_count,
    }
}

/// Evaluates a single expression in isolation (used by `--eval`).
pub fn eval_single(expr: &str) -> Result<(f64, String, String), String> {
    let sheet = evaluate_sheet(expr);
    for line in sheet.lines.into_iter().rev() {
        match line {
            LineEval::Value {
                value,
                formatted,
                raw_copy,
                ..
            } => return Ok((value, formatted, raw_copy)),
            LineEval::Error(e) => return Err(e),
            LineEval::Blank | LineEval::Note { .. } => {}
        }
    }
    Err("nothing to evaluate".into())
}

fn eval_line(
    line: &str,
    vars: &mut HashMap<String, f64>,
    last_ans: &mut Option<f64>,
    block_values: &mut Vec<f64>,
) -> LineEval {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        block_values.clear();
        return LineEval::Blank;
    }

    // Pure comment lines (`# ...` or `// ...`) are notes; `# Heading` also starts a new block.
    if trimmed.starts_with('#') || trimmed.starts_with("//") {
        let heading = trimmed.starts_with('#');
        if heading {
            block_values.clear();
        }
        return LineEval::Note { heading };
    }

    // Strip trailing inline comment (`# ...` or `// ...`).
    let code = strip_inline_comment(trimmed).trim();
    if code.is_empty() {
        return LineEval::Note { heading: false };
    }

    // Check for `var = expr` assignment (not `==`).
    if let Some((lhs, rhs)) = split_assignment(code) {
        if is_valid_ident(lhs) && !is_reserved_builtin(lhs) {
            let rhs = rhs.trim();
            if rhs.is_empty() {
                return LineEval::Error("missing value".into());
            }
            return match eval_expr(rhs, vars, *last_ans, block_values) {
                Ok((val, used_block_summary)) => {
                    vars.insert(lhs.to_lowercase(), val);
                    record_value(val, used_block_summary, last_ans, block_values);
                    LineEval::Value {
                        value: val,
                        formatted: format_display(val),
                        raw_copy: format_raw(val),
                        assigned: Some(lhs.to_string()),
                    }
                }
                Err(e) => LineEval::Error(e),
            };
        }
    }

    // Check for labeled colon entry: `Ammo: 45k` or `Target X: 1420`.
    // If nothing follows `:` (e.g. `Stalzone loot:`), treat as a heading note and start a new block.
    if let Some((label, rhs)) = split_label(code) {
        let rhs = rhs.trim();
        if rhs.is_empty() {
            block_values.clear();
            return LineEval::Note { heading: true };
        }
        match eval_expr(rhs, vars, *last_ans, block_values) {
            Ok((val, used_block_summary)) => {
                // Also bind simple single-word labels if not a reserved name? No — keep `:`
                // purely as a label so prose labels don't accidentally shadow variables.
                let _ = label;
                record_value(val, used_block_summary, last_ans, block_values);
                return LineEval::Value {
                    value: val,
                    formatted: format_display(val),
                    raw_copy: format_raw(val),
                    assigned: None,
                };
            }
            Err(e) => {
                if looks_like_math(rhs) {
                    return LineEval::Error(e);
                }
                return LineEval::Note { heading: false };
            }
        }
    }

    // Plain expression line.
    match eval_expr(code, vars, *last_ans, block_values) {
        Ok((val, used_block_summary)) => {
            record_value(val, used_block_summary, last_ans, block_values);
            LineEval::Value {
                value: val,
                formatted: format_display(val),
                raw_copy: format_raw(val),
                assigned: None,
            }
        }
        Err(e) => {
            if looks_like_math(code) {
                LineEval::Error(e)
            } else {
                // Plain prose note (e.g. "split between 4 players").
                LineEval::Note { heading: false }
            }
        }
    }
}

fn record_value(
    val: f64,
    used_block_summary: bool,
    last_ans: &mut Option<f64>,
    block_values: &mut Vec<f64>,
) {
    *last_ans = Some(val);
    if used_block_summary {
        // After computing `sum`/`total`/`avg`, start a fresh block seeded with that summary value
        // only if the next line doesn't blank-reset; resetting prevents double-counting the sum
        // inside a subsequent `sum`.
        block_values.clear();
    } else {
        block_values.push(val);
    }
}

fn strip_inline_comment(s: &str) -> &str {
    let bytes = s.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'#' {
            return &s[..i];
        }
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            return &s[..i];
        }
    }
    s
}

fn split_assignment(s: &str) -> Option<(&str, &str)> {
    let idx = s.find('=')?;
    let bytes = s.as_bytes();
    if idx + 1 < bytes.len() && bytes[idx + 1] == b'=' {
        return None;
    }
    if idx > 0 && matches!(bytes[idx - 1], b'!' | b'<' | b'>') {
        return None;
    }
    let lhs = s[..idx].trim();
    let rhs = &s[idx + 1..];
    if lhs.is_empty() {
        None
    } else {
        Some((lhs, rhs))
    }
}

fn split_label(s: &str) -> Option<(&str, &str)> {
    let idx = s.find(':')?;
    let lhs = s[..idx].trim();
    if lhs.is_empty() {
        return None;
    }
    // Avoid misreading URLs or ratios like `16:9` as labels.
    if lhs.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return None;
    }
    if s[idx..].starts_with("://") {
        return None;
    }
    Some((lhs, &s[idx + 1..]))
}

fn is_valid_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_alphabetic() || first == '_') && chars.all(|c| c.is_alphanumeric() || c == '_')
}

fn is_reserved_builtin(s: &str) -> bool {
    matches!(
        s.to_ascii_lowercase().as_str(),
        "ans" | "prev" | "pi" | "tau" | "e"
    )
}

/// Heuristic: decide whether a failed line was probably an intended math expression (show error)
/// rather than a plain English/Russian note (render quietly as a note).
fn looks_like_math(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return false;
    }
    let first = trimmed.chars().next().unwrap();
    if first.is_ascii_digit() || matches!(first, '(' | '-' | '+' | '.') {
        return true;
    }
    let has_op = trimmed
        .chars()
        .any(|c| matches!(c, '+' | '*' | '/' | '^' | '%' | '=' | '×' | '÷'));
    let has_digit = trimmed.chars().any(|c| c.is_ascii_digit());
    let has_call = trimmed.contains('(') && trimmed.contains(')');
    (has_op && has_digit) || has_call
}

// -------------------------------------------------------------------------------------------------
// Recursive-descent expression parser

struct Env<'a> {
    vars: &'a HashMap<String, f64>,
    last_ans: Option<f64>,
    block_values: &'a [f64],
}

struct Parser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
    env: Env<'a>,
    used_block_summary: bool,
}

fn eval_expr(
    src: &str,
    vars: &HashMap<String, f64>,
    last_ans: Option<f64>,
    block_values: &[f64],
) -> Result<(f64, bool), String> {
    let mut p = Parser {
        src,
        bytes: src.as_bytes(),
        pos: 0,
        depth: 0,
        env: Env {
            vars,
            last_ans,
            block_values,
        },
        used_block_summary: false,
    };
    let val = p.parse_add_sub()?;
    p.skip_ws();
    if p.pos != p.bytes.len() {
        return Err("unexpected token".into());
    }
    if !val.is_finite() {
        return Err("overflow".into());
    }
    Ok((val, p.used_block_summary))
}

impl<'a> Parser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn eat_char(&mut self, ch: char) -> bool {
        self.skip_ws();
        if self.src[self.pos..].starts_with(ch) {
            self.pos += ch.len_utf8();
            true
        } else {
            false
        }
    }

    fn eat_word_ci(&mut self, word: &str) -> bool {
        self.skip_ws();
        let rest = &self.src[self.pos..];
        if rest
            .as_bytes()
            .get(..word.len())
            .is_some_and(|b| b.eq_ignore_ascii_case(word.as_bytes()))
        {
            let after = &rest[word.len()..];
            if after
                .chars()
                .next()
                .is_none_or(|c| !c.is_alphanumeric() && c != '_')
            {
                self.pos += word.len();
                return true;
            }
        }
        false
    }

    fn parse_add_sub(&mut self) -> Result<f64, String> {
        let mut lhs = self.parse_mul_div()?;
        loop {
            self.skip_ws();
            let op = match self.peek() {
                Some(b'+') => {
                    self.pos += 1;
                    b'+'
                }
                Some(b'-') => {
                    self.pos += 1;
                    b'-'
                }
                _ => break,
            };
            // Support `200 - 15%` and `200 + 10%` (add/subtract percentage of lhs).
            let (rhs, is_pct) = self.parse_mul_div_pct()?;
            let delta = if is_pct { lhs * (rhs / 100.0) } else { rhs };
            lhs = if op == b'+' { lhs + delta } else { lhs - delta };
        }
        Ok(lhs)
    }

    /// Parses a term, returning `(value, true)` when the term is a bare percentage like `15%`
    /// (not `15% of ...` and not multiplied/divided further) so `200 - 15%` yields `170`.
    fn parse_mul_div_pct(&mut self) -> Result<(f64, bool), String> {
        let save = self.pos;
        if let Ok((raw, true)) = self.try_bare_percent() {
            // Only treat as relative percent if the next token is end, `)`, `,`, `+`, or `-`.
            self.skip_ws();
            if matches!(self.peek(), None | Some(b')' | b',' | b'+' | b'-')) {
                return Ok((raw, true));
            }
        }
        self.pos = save;
        Ok((self.parse_mul_div()?, false))
    }

    fn try_bare_percent(&mut self) -> Result<(f64, bool), String> {
        self.skip_ws();
        let val = self.parse_power_no_pct()?;
        self.skip_ws();
        if self.peek() == Some(b'%') {
            self.pos += 1;
            if self.eat_word_ci("of") {
                return Err("not bare".into());
            }
            return Ok((val, true));
        }
        Ok((val, false))
    }

    fn parse_mul_div(&mut self) -> Result<f64, String> {
        let mut lhs = self.parse_power()?;
        loop {
            self.skip_ws();
            let rest = &self.src[self.pos..];
            if rest.starts_with('*') {
                self.pos += 1;
                lhs *= self.parse_power()?;
            } else if rest.starts_with('×') {
                self.pos += '×'.len_utf8();
                lhs *= self.parse_power()?;
            } else if rest.starts_with('/') {
                self.pos += 1;
                let rhs = self.parse_power()?;
                if rhs == 0.0 {
                    return Err("div by zero".into());
                }
                lhs /= rhs;
            } else if rest.starts_with('÷') {
                self.pos += '÷'.len_utf8();
                let rhs = self.parse_power()?;
                if rhs == 0.0 {
                    return Err("div by zero".into());
                }
                lhs /= rhs;
            } else if rest.starts_with('%') {
                self.pos += 1;
                let rhs = self.parse_power()?;
                if rhs == 0.0 {
                    return Err("mod by zero".into());
                }
                lhs %= rhs;
            } else if self.starts_implicit_mul() {
                lhs *= self.parse_power()?;
            } else {
                break;
            }
        }
        Ok(lhs)
    }

    /// Implicit multiplication for `2pi`, `2(3+4)`, `(1+2)(3+4)`, `2sin(45)`.
    fn starts_implicit_mul(&self) -> bool {
        let Some(ch) = self.src[self.pos..].chars().next() else {
            return false;
        };
        if ch == '(' {
            return true;
        }
        if ch.is_alphabetic() || ch == '_' {
            // Do not treat keyword `of` as implicit multiplication.
            let rest = &self.src[self.pos..];
            if rest
                .as_bytes()
                .get(..2)
                .is_some_and(|b| b.eq_ignore_ascii_case(b"of"))
            {
                let after = &rest[2..];
                if after
                    .chars()
                    .next()
                    .is_none_or(|c| !c.is_alphanumeric() && c != '_')
                {
                    return false;
                }
            }
            return true;
        }
        false
    }

    fn parse_power(&mut self) -> Result<f64, String> {
        let base = self.parse_unary()?;
        self.skip_ws();
        // Support `15% of 80` and postfix `50%` (= 0.5) when `%` is not followed by an operand.
        let base = if self.peek() == Some(b'%') {
            let save = self.pos;
            self.pos += 1;
            if self.eat_word_ci("of") {
                let target = self.parse_power()?;
                return Ok((base / 100.0) * target);
            }
            self.skip_ws();
            if self.starts_value_after_pct() {
                // Binary modulo operator: rewind so `parse_mul_div` handles `%`.
                self.pos = save;
                base
            } else {
                base / 100.0
            }
        } else {
            base
        };
        self.skip_ws();
        if self.peek() == Some(b'^') {
            self.pos += 1;
            let exp = self.parse_power()?;
            let res = base.powf(exp);
            if !res.is_finite() {
                return Err("domain/overflow".into());
            }
            return Ok(res);
        }
        Ok(base)
    }

    fn parse_power_no_pct(&mut self) -> Result<f64, String> {
        let base = self.parse_unary()?;
        self.skip_ws();
        if self.peek() == Some(b'^') {
            self.pos += 1;
            let exp = self.parse_power_no_pct()?;
            let res = base.powf(exp);
            if !res.is_finite() {
                return Err("domain/overflow".into());
            }
            return Ok(res);
        }
        Ok(base)
    }

    fn starts_value_after_pct(&self) -> bool {
        self.src[self.pos..].chars().next().is_some_and(|c| {
            c.is_ascii_digit() || c == '(' || c == '.' || c.is_alphabetic() || c == '_'
        })
    }

    fn parse_unary(&mut self) -> Result<f64, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'+') => {
                self.pos += 1;
                self.parse_unary()
            }
            Some(b'-') => {
                self.pos += 1;
                Ok(-self.parse_unary()?)
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Result<f64, String> {
        self.skip_ws();
        if self.depth >= MAX_DEPTH {
            return Err("too nested".into());
        }
        if self.eat_char('(') {
            self.depth += 1;
            let val = self.parse_add_sub()?;
            self.depth -= 1;
            if !self.eat_char(')') {
                return Err("missing ')'".into());
            }
            return Ok(val);
        }

        let Some(ch) = self.src[self.pos..].chars().next() else {
            return Err("unexpected end".into());
        };

        if ch.is_ascii_digit() || ch == '.' {
            return self.parse_number();
        }

        if ch.is_alphabetic() || ch == '_' {
            return self.parse_ident_or_call();
        }

        Err(format!("unexpected '{ch}'"))
    }

    fn parse_number(&mut self) -> Result<f64, String> {
        let rest = &self.src[self.pos..];
        // Hex `0x...` or binary `0b...`.
        if rest.starts_with("0x") || rest.starts_with("0X") {
            self.pos += 2;
            let mut digits = String::new();
            while let Some(b) = self.peek() {
                if b.is_ascii_hexdigit() {
                    digits.push(b as char);
                    self.pos += 1;
                } else if b == b'_' {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if digits.is_empty() {
                return Err("bad hex".into());
            }
            let n = u64::from_str_radix(&digits, 16).map_err(|_| "hex overflow")?;
            return Ok(n as f64);
        }
        if rest.starts_with("0b") || rest.starts_with("0B") {
            self.pos += 2;
            let mut digits = String::new();
            while let Some(b) = self.peek() {
                if b == b'0' || b == b'1' {
                    digits.push(b as char);
                    self.pos += 1;
                } else if b == b'_' {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if digits.is_empty() {
                return Err("bad binary".into());
            }
            let n = u64::from_str_radix(&digits, 2).map_err(|_| "binary overflow")?;
            return Ok(n as f64);
        }

        let mut buf = String::new();
        let mut seen_dot = false;
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                buf.push(b as char);
                self.pos += 1;
            } else if b == b'_' {
                self.pos += 1;
            } else if b == b'.' && !seen_dot {
                seen_dot = true;
                buf.push('.');
                self.pos += 1;
            } else {
                break;
            }
        }
        if buf.is_empty() || buf == "." {
            return Err("bad number".into());
        }
        // Optional scientific notation (`1e6`, `2.5e-3`).
        if matches!(self.peek(), Some(b'e' | b'E')) {
            let save = self.pos;
            self.pos += 1;
            let mut exp_buf = String::from('e');
            if matches!(self.peek(), Some(b'+' | b'-')) {
                exp_buf.push(self.peek().unwrap() as char);
                self.pos += 1;
            }
            let mut has_exp_digit = false;
            while let Some(b) = self.peek() {
                if b.is_ascii_digit() {
                    has_exp_digit = true;
                    exp_buf.push(b as char);
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if has_exp_digit {
                buf.push_str(&exp_buf);
            } else {
                self.pos = save;
            }
        }

        let mut val: f64 = buf.parse().map_err(|_| "bad number")?;

        // Shorthand magnitude suffix (`k` = 1e3, `m` = 1e6, `b` = 1e9) when NOT followed by another
        // identifier char (so `2min(3,4)` parses as `2 * min(3,4)`, not `2_000_000 * in(3,4)`).
        if let Some(b) = self.peek() {
            let mult = match b {
                b'k' | b'K' => Some(1e3),
                b'm' | b'M' => Some(1e6),
                b'b' | b'B' => Some(1e9),
                _ => None,
            };
            if let Some(m) = mult {
                let next_is_ident = self.src[self.pos + 1..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_');
                if !next_is_ident {
                    self.pos += 1;
                    val *= m;
                }
            }
        }
        Ok(val)
    }

    fn parse_ident_or_call(&mut self) -> Result<f64, String> {
        let start = self.pos;
        while let Some(ch) = self.src[self.pos..].chars().next() {
            if ch.is_alphanumeric() || ch == '_' {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
        let name = &self.src[start..self.pos];
        let lower = name.to_lowercase();

        self.skip_ws();
        if self.peek() == Some(b'(') {
            self.pos += 1;
            self.depth += 1;
            let mut args = Vec::new();
            self.skip_ws();
            if self.peek() != Some(b')') {
                loop {
                    args.push(self.parse_add_sub()?);
                    self.skip_ws();
                    if self.peek() == Some(b',') {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
            }
            self.depth -= 1;
            if !self.eat_char(')') {
                return Err("missing ')'".into());
            }
            return call_function(&lower, &args);
        }

        if let Some(&v) = self.env.vars.get(&lower) {
            return Ok(v);
        }

        match lower.as_str() {
            "pi" => Ok(PI),
            "tau" => Ok(TAU),
            "e" => Ok(E),
            "ans" | "prev" => self.env.last_ans.ok_or_else(|| "no previous answer".into()),
            "sum" | "total" => {
                self.used_block_summary = true;
                Ok(self.env.block_values.iter().sum())
            }
            "avg" | "mean" => {
                if self.env.block_values.is_empty() {
                    return Err("nothing to average".into());
                }
                self.used_block_summary = true;
                Ok(self.env.block_values.iter().sum::<f64>() / self.env.block_values.len() as f64)
            }
            "count" => {
                self.used_block_summary = true;
                Ok(self.env.block_values.len() as f64)
            }
            _ => Err(format!("unknown '{name}'")),
        }
    }
}

fn expect_arity(name: &str, args: &[f64], n: usize) -> Result<(), String> {
    if args.len() != n {
        Err(format!("{name}() takes {n} arg(s)"))
    } else {
        Ok(())
    }
}

fn call_function(name: &str, args: &[f64]) -> Result<f64, String> {
    let val = match name {
        // Degree-mode trig (default)
        "sin" => {
            expect_arity(name, args, 1)?;
            args[0].to_radians().sin()
        }
        "cos" => {
            expect_arity(name, args, 1)?;
            args[0].to_radians().cos()
        }
        "tan" => {
            expect_arity(name, args, 1)?;
            args[0].to_radians().tan()
        }
        "asin" => {
            expect_arity(name, args, 1)?;
            if !(-1.0..=1.0).contains(&args[0]) {
                return Err("asin domain [-1, 1]".into());
            }
            args[0].asin().to_degrees()
        }
        "acos" => {
            expect_arity(name, args, 1)?;
            if !(-1.0..=1.0).contains(&args[0]) {
                return Err("acos domain [-1, 1]".into());
            }
            args[0].acos().to_degrees()
        }
        "atan" => {
            expect_arity(name, args, 1)?;
            args[0].atan().to_degrees()
        }
        "atan2" => {
            expect_arity(name, args, 2)?;
            args[0].atan2(args[1]).to_degrees()
        }
        // Radian-mode trig helpers
        "sinr" => {
            expect_arity(name, args, 1)?;
            args[0].sin()
        }
        "cosr" => {
            expect_arity(name, args, 1)?;
            args[0].cos()
        }
        "tanr" => {
            expect_arity(name, args, 1)?;
            args[0].tan()
        }
        // Angle & Arma mortar helpers
        "rad" => {
            expect_arity(name, args, 1)?;
            args[0].to_radians()
        }
        "deg" => {
            expect_arity(name, args, 1)?;
            args[0].to_degrees()
        }
        "deg2mil" | "mil" => {
            expect_arity(name, args, 1)?;
            args[0] * (6400.0 / 360.0)
        }
        "mil2deg" => {
            expect_arity(name, args, 1)?;
            args[0] * (360.0 / 6400.0)
        }
        // Compass azimuth 0..360 deg clockwise from North (+Y) given (dx, dy) map grid delta.
        "bearing" | "az" | "azimuth" => {
            expect_arity(name, args, 2)?;
            (90.0 - args[1].atan2(args[0]).to_degrees()).rem_euclid(360.0)
        }
        // Geometry & general math
        "hypot" | "dist" => {
            expect_arity(name, args, 2)?;
            args[0].hypot(args[1])
        }
        "sqrt" => {
            expect_arity(name, args, 1)?;
            if args[0] < 0.0 {
                return Err("sqrt of negative".into());
            }
            args[0].sqrt()
        }
        "cbrt" => {
            expect_arity(name, args, 1)?;
            args[0].cbrt()
        }
        "abs" => {
            expect_arity(name, args, 1)?;
            args[0].abs()
        }
        "round" => {
            if args.len() == 1 {
                args[0].round()
            } else if args.len() == 2 {
                let p = 10f64.powi(args[1].clamp(-12.0, 12.0) as i32);
                (args[0] * p).round() / p
            } else {
                return Err("round() takes 1 or 2 args".into());
            }
        }
        "floor" => {
            expect_arity(name, args, 1)?;
            args[0].floor()
        }
        "ceil" => {
            expect_arity(name, args, 1)?;
            args[0].ceil()
        }
        "pow" => {
            expect_arity(name, args, 2)?;
            args[0].powf(args[1])
        }
        "ln" => {
            expect_arity(name, args, 1)?;
            if args[0] <= 0.0 {
                return Err("ln domain > 0".into());
            }
            args[0].ln()
        }
        "log" | "log10" => {
            expect_arity(name, args, 1)?;
            if args[0] <= 0.0 {
                return Err("log domain > 0".into());
            }
            args[0].log10()
        }
        "log2" => {
            expect_arity(name, args, 1)?;
            if args[0] <= 0.0 {
                return Err("log2 domain > 0".into());
            }
            args[0].log2()
        }
        "exp" => {
            expect_arity(name, args, 1)?;
            args[0].exp()
        }
        "min" => {
            if args.is_empty() {
                return Err("min() needs >= 1 arg".into());
            }
            args.iter().copied().fold(f64::INFINITY, f64::min)
        }
        "max" => {
            if args.is_empty() {
                return Err("max() needs >= 1 arg".into());
            }
            args.iter().copied().fold(f64::NEG_INFINITY, f64::max)
        }
        "clamp" => {
            expect_arity(name, args, 3)?;
            let (x, lo, hi) = (args[0], args[1], args[2]);
            if !lo.is_finite() || !hi.is_finite() {
                return Err("clamp bounds must be finite".into());
            }
            let (lo, hi) = if lo <= hi { (lo, hi) } else { (hi, lo) };
            x.clamp(lo, hi)
        }
        "sum" => args.iter().sum(),
        "avg" | "mean" => {
            if args.is_empty() {
                return Err("avg() needs >= 1 arg".into());
            }
            args.iter().sum::<f64>() / args.len() as f64
        }
        _ => return Err(format!("unknown fn '{name}'")),
    };
    if !val.is_finite() {
        return Err("overflow".into());
    }
    Ok(val)
}

/// Clean ungrouped numeric string for clipboard pasting (`250000`, `0.3`, `62500.5`).
pub fn format_raw(v: f64) -> String {
    let v = if v.abs() < 1e-12 { 0.0 } else { v };
    if v.abs() >= 1e12 || (v != 0.0 && v.abs() < 1e-6) {
        return format!("{v:.6e}");
    }
    if (v - v.round()).abs() < 1e-9 && v.abs() < 1e12 {
        return format!("{}", v.round() as i64);
    }
    // Round to 10 significant decimal places to clean float artifacts like 0.1 + 0.2.
    let s = format!("{v:.8}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" {
        "0".to_string()
    } else {
        s.to_string()
    }
}

/// Human-readable number with comma thousands separators (`250,000`, `1,234.56`).
pub fn format_display(v: f64) -> String {
    let raw = format_raw(v);
    if raw.contains('e') || raw.contains('E') {
        return raw;
    }
    let (neg, rest) = match raw.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, raw.as_str()),
    };
    let (int_part, frac_part) = match rest.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (rest, None),
    };
    let mut grouped = String::with_capacity(raw.len() + int_part.len() / 3);
    if neg {
        grouped.push('-');
    }
    let n = int_part.len();
    for (i, ch) in int_part.chars().enumerate() {
        if i > 0 && (n - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    if let Some(f) = frac_part {
        grouped.push('.');
        grouped.push_str(f);
    }
    grouped
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f64, b: f64, eps: f64) {
        assert!((a - b).abs() <= eps, "expected {a} ≈ {b} (eps={eps})");
    }

    #[test]
    fn loot_split_with_labels_k_m_and_rolling_sum() {
        let sheet = evaluate_sheet(
            "\
Stalzone run:
Artifacts: 180k
Attachments: 45k
Junk: 25k
total = sum
tax = total - 5%
each = tax / 4  # 4 squadmates
",
        );
        assert_eq!(sheet.lines[0], LineEval::Note { heading: true });
        assert!(matches!(
            &sheet.lines[1],
            LineEval::Value { formatted, raw_copy, .. } if formatted == "180,000" && raw_copy == "180000"
        ));
        assert!(matches!(
            &sheet.lines[4],
            LineEval::Value { formatted, assigned, .. }
            if formatted == "250,000" && assigned.as_deref() == Some("total")
        ));
        assert!(matches!(
            &sheet.lines[5],
            LineEval::Value { formatted, .. } if formatted == "237,500"
        ));
        assert!(matches!(
            &sheet.lines[6],
            LineEval::Value { formatted, .. } if formatted == "59,375"
        ));
    }

    #[test]
    fn arma_mortar_trig_bearing_hypot_and_mils() {
        let sheet = evaluate_sheet(
            "\
# Arma Mortar
dx = 1420 - 850
dy = 2100 - 1600
range = hypot(dx, dy)
az = bearing(dx, dy)
az_mil = deg2mil(az)
sin(30)
asin(0.5)
",
        );
        if let LineEval::Value { value, .. } = &sheet.lines[3] {
            approx(*value, 570f64.hypot(500.0), 1e-6);
        } else {
            panic!("expected range value");
        }
        if let LineEval::Value { value, .. } = &sheet.lines[4] {
            // East (+570) and North (+500) -> ~48.74 deg clockwise from North.
            approx(*value, 48.7422, 1e-3);
        } else {
            panic!("expected bearing value");
        }
        if let LineEval::Value { value, .. } = &sheet.lines[5] {
            approx(*value, 48.7422 * 6400.0 / 360.0, 0.05);
        } else {
            panic!("expected mil value");
        }
        assert!(matches!(
            &sheet.lines[6],
            LineEval::Value { raw_copy, .. } if raw_copy == "0.5"
        ));
        assert!(matches!(
            &sheet.lines[7],
            LineEval::Value { raw_copy, .. } if raw_copy == "30"
        ));
    }

    #[test]
    fn prose_notes_stay_clean_and_math_errors_report_honestly() {
        let sheet = evaluate_sheet(
            "\
Just a quick note about tonight
1 / 0
0.1 + 0.2
15% of 80
2^3^2
0xff + 1
",
        );
        assert_eq!(sheet.lines[0], LineEval::Note { heading: false });
        assert!(matches!(&sheet.lines[1], LineEval::Error(e) if e.contains("zero")));
        assert!(matches!(&sheet.lines[2], LineEval::Value { raw_copy, .. } if raw_copy == "0.3"));
        assert!(matches!(&sheet.lines[3], LineEval::Value { raw_copy, .. } if raw_copy == "12"));
        assert!(matches!(&sheet.lines[4], LineEval::Value { raw_copy, .. } if raw_copy == "512"));
        assert!(matches!(&sheet.lines[5], LineEval::Value { raw_copy, .. } if raw_copy == "256"));
    }

    #[test]
    fn blank_line_resets_block_sum_and_suffix_does_not_eat_functions() {
        let sheet = evaluate_sheet(
            "\
10
20

3
4
sum
2min(5, 9)
",
        );
        assert!(matches!(&sheet.lines[5], LineEval::Value { raw_copy, .. } if raw_copy == "7"));
        assert!(matches!(&sheet.lines[6], LineEval::Value { raw_copy, .. } if raw_copy == "10"));
    }

    #[test]
    fn non_ascii_input_and_reversed_clamp_never_panic() {
        let sheet = evaluate_sheet(
            "\
10% привет
2привет
clamp(5, 10, 1)
clamp(15, 10, 1)
clamp(5, 1e308 * 2, 1)
",
        );
        // Must never panic on multi-byte UTF-8 after `%` or numbers, or inverted/infinite clamp bounds.
        assert!(matches!(&sheet.lines[2], LineEval::Value { raw_copy, .. } if raw_copy == "5"));
        assert!(matches!(&sheet.lines[3], LineEval::Value { raw_copy, .. } if raw_copy == "10"));
        assert!(matches!(&sheet.lines[4], LineEval::Error(_)));
    }
}
