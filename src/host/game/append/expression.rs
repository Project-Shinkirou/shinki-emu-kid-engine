//! SCRIP-400 text expressions. N 19440 and D 202C0 share the
//! operator numbers of SC3, but priorities come from the text lexer.
use super::{BTreeMap, invalid, io};
type Variables = BTreeMap<String, i32>;

// N 15665 and the decimal helper at 21050 both accumulate in a DWORD.
// Parsing stops at the first nondigit, including the unused tail of a field.
fn decimal(s: &str) -> Option<i32> {
    let mut digits = s.bytes().take_while(u8::is_ascii_digit);
    let first = i32::from(digits.next()? - b'0');
    Some(digits.fold(first, |v, d| {
        v.wrapping_mul(10).wrapping_add(i32::from(d - b'0'))
    }))
}

/// 155C0 / 1C1B0 read command operands. A missing value leaves the
/// caller's default intact; hex and unary signs belong to expressions.
pub(super) fn argument(vars: &Variables, arg: &str) -> Option<i32> {
    let arg = arg.trim_ascii_start();
    let len = arg
        .bytes()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        .count();
    vars.get(&arg[..len].to_ascii_lowercase())
        .copied()
        .or_else(|| decimal(arg))
}

fn number(vars: &Variables, word: &str) -> io::Result<i32> {
    if let Some(&value) = vars.get(&word.to_ascii_lowercase()) {
        return Ok(value);
    }
    if !word.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        return Err(invalid());
    }
    // N 19AA4 / 19B52 and D 20924 / 209D2 recognize lowercase x
    // or trailing h. The native scratch word holds eight hex digits,
    // including the high nibble even if the signed result is negative.
    let hex = if word.as_bytes().get(1) == Some(&b'x') {
        Some(&word[2..])
    } else {
        word.strip_suffix('h')
    };
    if let Some(digits) = hex {
        let value = digits
            .chars()
            .take(8)
            .map_while(|ch| ch.to_digit(16))
            .fold(0u32, |v, d| (v << 4) | d);
        Ok(value as i32)
    } else {
        decimal(word).ok_or_else(invalid)
    }
}

// Longest matching spelling first. Remainder binds less tightly than
// product, and OR binds more tightly than XOR in this interpreter.
const BINARY: [(&str, u8, u8); 18] = [
    ("<<", 6, 6),
    (">>", 7, 6),
    ("==", 12, 1),
    ("!=", 13, 1),
    ("<=", 14, 1),
    ("=<", 14, 1),
    (">=", 15, 1),
    ("=>", 15, 1),
    ("*", 1, 9),
    ("/", 2, 9),
    ("%", 5, 8),
    ("+", 3, 7),
    ("-", 4, 7),
    ("&", 8, 5),
    ("|", 10, 4),
    ("^", 9, 3),
    ("<", 16, 1),
    (">", 17, 1),
];
fn apply(op: u8, a: i32, b: i32) -> io::Result<i32> {
    // 19907 / 1991C abort reduction on zero instead of producing
    // the main script VM's sentinel.
    if matches!(op, 2 | 5) && b == 0 {
        return Err(invalid());
    }
    crate::vm::binary(op, a, b)
}
pub(super) fn name_len(s: &str) -> usize {
    s.bytes()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b':' | b'@'))
        .count()
}
struct Parser<'a> {
    vars: &'a Variables,
    rest: &'a str,
}
impl Parser<'_> {
    fn parse(&mut self, min: u8, depth: u8) -> io::Result<i32> {
        if depth >= 64 {
            return Err(invalid());
        }
        self.rest = self.rest.trim_ascii_start();
        let mut left = match self.rest.as_bytes().first().copied() {
            Some(b'(') => {
                self.rest = &self.rest[1..];
                let inner = self.parse(1, depth + 1)?;
                self.rest = self
                    .rest
                    .trim_ascii_start()
                    .strip_prefix(')')
                    .ok_or_else(invalid)?;
                inner
            }
            Some(op @ (b'!' | b'-' | b'+')) => {
                self.rest = &self.rest[1..];
                let v = self.parse(if op == b'!' { 2 } else { 10 }, depth + 1)?;
                match op {
                    b'!' => !v,
                    b'-' => v.wrapping_neg(),
                    _ => v,
                }
            }
            _ => {
                let len = name_len(self.rest);
                if len == 0 {
                    return Err(invalid());
                }
                let (word, tail) = self.rest.split_at(len);
                self.rest = tail;
                number(self.vars, word)?
            }
        };
        loop {
            self.rest = self.rest.trim_ascii_start();
            let Some(&(token, op, priority)) = BINARY
                .iter()
                .find(|(token, _, _)| self.rest.starts_with(token))
            else {
                break;
            };
            if priority < min {
                break;
            }
            self.rest = &self.rest[token.len()..];
            left = apply(op, left, self.parse(priority + 1, depth + 1)?)?;
        }
        Ok(left)
    }
}
pub(super) fn evaluate(vars: &Variables, text: &str) -> io::Result<i32> {
    let mut parser = Parser { vars, rest: text };
    let result = parser.parse(1, 0)?;
    if !parser.rest.is_empty() && !parser.rest.starts_with(';') {
        return Err(invalid());
    }
    Ok(result)
}
/// 13912 / 1A4F2 check the variable directory before the command table.
/// Resolve both sides against the old bank and commit only after reduction.
pub(super) fn assign(vars: &mut Variables, line: &str) -> io::Result<bool> {
    let (name, rest) = line.split_at(name_len(line));
    if name.is_empty() {
        return Ok(false);
    }
    let key = name.to_ascii_lowercase();
    let Some(&old) = vars.get(&key) else {
        return Ok(false);
    };
    let rest = rest.trim_ascii_start();
    let value = if let Some(rhs) = rest.strip_prefix('=') {
        evaluate(vars, rhs)?
    } else {
        let (op, rhs) = BINARY
            .iter()
            .filter(|(_, op, _)| *op <= 10)
            .find_map(|&(token, op, _)| {
                rest.strip_prefix(token)?
                    .strip_prefix('=')
                    .map(|rhs| (op, rhs))
            })
            .ok_or_else(invalid)?;
        apply(op, old, evaluate(vars, rhs)?)?
    };
    *vars.get_mut(&key).ok_or_else(invalid)? = value;
    Ok(true)
}
