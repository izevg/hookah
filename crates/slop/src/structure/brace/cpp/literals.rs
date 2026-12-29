//! C++ preprocessor `#if` / `#elif` integer and character literal parsing.

use crate::lexer::unsplice_cpp;

use super::expr::{CppVal, ExprVal};

const SIMPLE_ESCAPES: &[(u8, u64)] = &[
    (b'\'', 0x27),
    (b'"', 0x22),
    (b'?', 0x3f),
    (b'\\', 0x5c),
    (b'a', 0x07),
    (b'b', 0x08),
    (b'f', 0x0c),
    (b'n', 0x0a),
    (b'r', 0x0d),
    (b't', 0x09),
    (b'v', 0x0b),
];

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct CharSignedness {
    pub(super) ordinary_unsigned: bool,
    pub(super) wide_unsigned: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct CharUsage {
    pub(super) ordinary: bool,
    pub(super) wide: bool,
}

impl CharUsage {
    pub(super) fn alt_signedness(self) -> Vec<CharSignedness> {
        let mut out = Vec::new();
        if self.ordinary {
            out.push(CharSignedness {
                ordinary_unsigned: true,
                wide_unsigned: false,
            });
        }
        if self.wide {
            out.push(CharSignedness {
                ordinary_unsigned: false,
                wide_unsigned: true,
            });
        }
        if self.ordinary && self.wide {
            out.push(CharSignedness {
                ordinary_unsigned: true,
                wide_unsigned: true,
            });
        }
        out
    }
}

pub(super) fn parse_cpp_literal(
    raw: &str,
    signedness: CharSignedness,
    usage: &mut CharUsage,
) -> Option<ExprVal> {
    match raw {
        "true" => Some(ExprVal::Known(CppVal::signed(1))),
        "false" => Some(ExprVal::Known(CppVal::signed(0))),
        "nullptr" | "NULL" => Some(ExprVal::Macro),
        _ if raw.ends_with('\'') => {
            parse_cpp_char_literal(raw, signedness, usage).map(ExprVal::Known)
        }
        _ => parse_cpp_int_literal(raw).map(ExprVal::Known),
    }
}

enum CharKind {
    Ordinary,
    Wide,
    Unsigned,
}

fn parse_cpp_char_literal(
    raw: &str,
    signedness: CharSignedness,
    usage: &mut CharUsage,
) -> Option<CppVal> {
    let unspliced = unsplice_cpp(raw);
    let (kind, rest) = strip_char_prefix(&unspliced)?;
    let body = rest.strip_suffix('\'')?;
    let bits = parse_char_body(body)?;
    match kind {
        CharKind::Ordinary => {
            usage.ordinary = true;
            // Signedness of ordinary `char` (`-fsigned-char` vs `-funsigned-char`) changes the
            // integer value itself for values >= 0x80; abstain cleanly.
            if bits >= 0x80 {
                return None;
            }
            Some(CppVal {
                bits,
                unsigned: signedness.ordinary_unsigned,
            })
        }
        CharKind::Wide => {
            usage.wide = true;
            // `wchar_t` width and signedness are target-dependent above 15-bit range.
            if bits >= 0x8000 {
                return None;
            }
            Some(CppVal {
                bits,
                unsigned: signedness.wide_unsigned,
            })
        }
        CharKind::Unsigned => Some(CppVal {
            bits,
            unsigned: true,
        }),
    }
}

fn strip_char_prefix(s: &str) -> Option<(CharKind, &str)> {
    for (prefix, kind) in [
        ("u8'", CharKind::Unsigned),
        ("u'", CharKind::Unsigned),
        ("U'", CharKind::Unsigned),
        ("L'", CharKind::Wide),
        ("'", CharKind::Ordinary),
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            return Some((kind, rest));
        }
    }
    None
}

fn parse_char_body(body: &str) -> Option<u64> {
    let bytes = body.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    if bytes[0] != b'\\' {
        return (bytes.len() == 1 && bytes[0].is_ascii()).then_some(u64::from(bytes[0]));
    }
    parse_char_escape(&body[1..])
}

fn parse_char_escape(esc: &str) -> Option<u64> {
    if esc.len() == 1 {
        let b = esc.as_bytes()[0];
        return SIMPLE_ESCAPES
            .iter()
            .find_map(|&(k, v)| (k == b).then_some(v))
            .or_else(|| matches!(b, b'0'..=b'7').then(|| u64::from(b - b'0')));
    }
    if let Some(hex) = esc.strip_prefix('x') {
        return (!hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| u64::from_str_radix(hex, 16).ok())
            .flatten();
    }
    (esc.len() <= 3 && esc.bytes().all(|b| matches!(b, b'0'..=b'7')))
        .then(|| u64::from_str_radix(esc, 8).ok())
        .flatten()
}

fn parse_cpp_int_literal(raw: &str) -> Option<CppVal> {
    if !raw.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        return None;
    }
    let clean: String = raw.chars().filter(|&c| c != '\'').collect();
    let (radix, rest) = split_int_radix(&clean);
    let digit_end = rest
        .bytes()
        .take_while(|&b| is_radix_digit(b, radix))
        .count();
    if digit_end == 0 {
        return None;
    }
    let (digits, suffix) = rest.split_at(digit_end);
    let has_u = parse_int_suffix(suffix)?;
    let val = u64::from_str_radix(digits, radix).ok()?;
    classify_int_val(val, has_u, radix)
}

fn split_int_radix(clean: &str) -> (u32, &str) {
    if let Some(s) = clean
        .strip_prefix("0x")
        .or_else(|| clean.strip_prefix("0X"))
    {
        (16, s)
    } else if let Some(s) = clean
        .strip_prefix("0b")
        .or_else(|| clean.strip_prefix("0B"))
    {
        (2, s)
    } else if clean.len() > 1 && clean.starts_with('0') && clean.as_bytes()[1].is_ascii_digit() {
        (8, &clean[1..])
    } else {
        (10, clean)
    }
}

fn classify_int_val(val: u64, has_u: bool, radix: u32) -> Option<CppVal> {
    if has_u {
        Some(CppVal::unsigned(val))
    } else if val <= i64::MAX as u64 {
        Some(CppVal::signed(val as i64))
    } else if radix != 10 {
        Some(CppVal::unsigned(val))
    } else {
        None
    }
}

fn is_radix_digit(byte: u8, radix: u32) -> bool {
    match radix {
        2 => matches!(byte, b'0' | b'1'),
        8 => matches!(byte, b'0'..=b'7'),
        10 => byte.is_ascii_digit(),
        16 => byte.is_ascii_hexdigit(),
        _ => false,
    }
}

fn parse_int_suffix(suffix: &str) -> Option<bool> {
    let (has_u, rest) = if let Some(s) = suffix.strip_prefix(['u', 'U']) {
        (true, s)
    } else if let Some(s) = suffix.strip_suffix(['u', 'U']) {
        (true, s)
    } else {
        (false, suffix)
    };
    matches!(rest, "" | "l" | "L" | "ll" | "LL" | "z" | "Z").then_some(has_u)
}

pub(super) fn eval_rel(op: &str, a: CppVal, b: CppVal) -> CppVal {
    let result = if a.unsigned || b.unsigned {
        match op {
            "<" => a.bits < b.bits,
            "<=" => a.bits <= b.bits,
            ">" => a.bits > b.bits,
            _ => a.bits >= b.bits,
        }
    } else {
        match op {
            "<" => a.as_i64() < b.as_i64(),
            "<=" => a.as_i64() <= b.as_i64(),
            ">" => a.as_i64() > b.as_i64(),
            _ => a.as_i64() >= b.as_i64(),
        }
    };
    CppVal::from_bool(result)
}

pub(super) fn eval_shift(op: &str, a: CppVal, b: CppVal) -> Option<CppVal> {
    if (!b.unsigned && b.as_i64() < 0) || b.bits >= 64 {
        return None;
    }
    let shift = b.bits as u32;
    let bits = if op == "<<" {
        a.bits.wrapping_shl(shift)
    } else if a.unsigned {
        a.bits >> shift
    } else {
        (a.as_i64() >> shift) as u64
    };
    Some(CppVal {
        bits,
        unsigned: a.unsigned,
    })
}

pub(super) fn eval_mul(op: &str, a: CppVal, b: CppVal) -> Option<CppVal> {
    let unsigned = a.unsigned || b.unsigned;
    if op == "*" {
        return Some(CppVal {
            bits: a.bits.wrapping_mul(b.bits),
            unsigned,
        });
    }
    if b.bits == 0 {
        return None;
    }
    let bits = if unsigned {
        if op == "/" {
            a.bits / b.bits
        } else {
            a.bits % b.bits
        }
    } else if op == "/" {
        a.as_i64().checked_div(b.as_i64())? as u64
    } else {
        a.as_i64().checked_rem(b.as_i64())? as u64
    };
    Some(CppVal { bits, unsigned })
}
