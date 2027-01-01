//! C++ preprocessor `#if` / `#elif` constant-expression evaluator.
//!
//! Implements the C++ `[cpp.cond]` operator precedence hierarchy with 64-bit signed/unsigned
//! arithmetic conversions, character literals, short-circuit logical/ternary evaluation, and
//! explicit distinction between valid macro guards and unsupported expressions.

use super::super::super::Token;
use super::literals::{
    CharSignedness, CharUsage, eval_mul, eval_rel, eval_shift, parse_cpp_literal,
};

/// Evaluation outcome of a C++ `#if` / `#elif` conditional expression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CondEval {
    Known(bool),
    MacroGuard,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CppVal {
    pub(super) bits: u64,
    pub(super) unsigned: bool,
}

impl CppVal {
    pub(super) fn signed(val: i64) -> Self {
        Self {
            bits: val as u64,
            unsigned: false,
        }
    }

    pub(super) fn unsigned(val: u64) -> Self {
        Self {
            bits: val,
            unsigned: true,
        }
    }

    pub(super) fn from_bool(val: bool) -> Self {
        Self::signed(i64::from(val))
    }

    fn is_nonzero(self) -> bool {
        self.bits != 0
    }

    pub(super) fn as_i64(self) -> i64 {
        self.bits as i64
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ExprVal {
    Known(CppVal),
    Macro,
}

/// Evaluates a C++ `#if` / `#elif` token sequence, verifying invariance across target `char` and
/// `wchar_t` signedness when character literals appear.
pub(super) fn eval_cpp_cond(tokens: &[Token<'_>]) -> CondEval {
    if tokens.is_empty() {
        return CondEval::Unsupported;
    }
    let (first, usage) = eval_cpp_cond_with(tokens, CharSignedness::default());
    if first == CondEval::Unsupported {
        return first;
    }
    for alt_mode in usage.alt_signedness() {
        if eval_cpp_cond_with(tokens, alt_mode).0 != first {
            return CondEval::Unsupported;
        }
    }
    first
}

fn eval_cpp_cond_with(tokens: &[Token<'_>], signedness: CharSignedness) -> (CondEval, CharUsage) {
    let mut parser = Parser {
        tokens,
        signedness,
        char_usage: CharUsage::default(),
    };
    let Some(val) = parser.parse_ternary(true) else {
        return (CondEval::Unsupported, parser.char_usage);
    };
    if !parser.tokens.is_empty() {
        return (CondEval::Unsupported, parser.char_usage);
    }
    let eval = match val {
        ExprVal::Known(v) => CondEval::Known(v.is_nonzero()),
        ExprVal::Macro => CondEval::MacroGuard,
    };
    (eval, parser.char_usage)
}

struct Parser<'a, 't> {
    tokens: &'a [Token<'t>],
    signedness: CharSignedness,
    char_usage: CharUsage,
}

impl<'a, 't> Parser<'a, 't> {
    fn peek(&self) -> Option<&'a Token<'t>> {
        self.tokens.first()
    }

    fn peek_op(&self) -> Option<&'a str> {
        let tok = self.peek()?;
        (!tok.literal()).then(|| tok.spelling())
    }

    fn consume_if(&mut self, pred: impl FnOnce(&str) -> bool) -> bool {
        if self.peek_op().is_some_and(pred) {
            self.tokens = &self.tokens[1..];
            true
        } else {
            false
        }
    }

    fn parse_ternary(&mut self, eval: bool) -> Option<ExprVal> {
        let cond = self.parse_or(eval)?;
        if !self.consume_if(|s| s == "?") {
            return Some(cond);
        }
        let then_val = self.parse_ternary(branch_eval(eval, cond, true))?;
        if !self.consume_if(|s| s == ":") {
            return None;
        }
        let else_val = self.parse_ternary(branch_eval(eval, cond, false))?;
        select_ternary(cond, then_val, else_val)
    }

    fn parse_or(&mut self, eval: bool) -> Option<ExprVal> {
        let mut left = self.parse_and(eval)?;
        while self.consume_if(|s| matches!(s, "||" | "or")) {
            let right = self.parse_and(branch_eval(eval, left, false))?;
            left = eval_short_circuit(left, right, true);
        }
        Some(left)
    }

    fn parse_and(&mut self, eval: bool) -> Option<ExprVal> {
        let mut left = self.parse_bitor(eval)?;
        while self.consume_if(|s| matches!(s, "&&" | "and")) {
            let right = self.parse_bitor(branch_eval(eval, left, true))?;
            left = eval_short_circuit(left, right, false);
        }
        Some(left)
    }

    fn parse_bitor(&mut self, eval: bool) -> Option<ExprVal> {
        let mut left = self.parse_bitxor(eval)?;
        while self.consume_if(|s| matches!(s, "|" | "bitor")) {
            let right = self.parse_bitxor(eval)?;
            left = apply_bin(left, right, |a, b| {
                Some(CppVal {
                    bits: a.bits | b.bits,
                    unsigned: a.unsigned || b.unsigned,
                })
            })?;
        }
        Some(left)
    }

    fn parse_bitxor(&mut self, eval: bool) -> Option<ExprVal> {
        let mut left = self.parse_bitand(eval)?;
        while self.consume_if(|s| matches!(s, "^" | "xor")) {
            let right = self.parse_bitand(eval)?;
            left = apply_bin(left, right, |a, b| {
                Some(CppVal {
                    bits: a.bits ^ b.bits,
                    unsigned: a.unsigned || b.unsigned,
                })
            })?;
        }
        Some(left)
    }

    fn parse_bitand(&mut self, eval: bool) -> Option<ExprVal> {
        let mut left = self.parse_eq(eval)?;
        while self.consume_if(|s| matches!(s, "&" | "bitand")) {
            let right = self.parse_eq(eval)?;
            left = apply_bin(left, right, |a, b| {
                Some(CppVal {
                    bits: a.bits & b.bits,
                    unsigned: a.unsigned || b.unsigned,
                })
            })?;
        }
        Some(left)
    }

    fn parse_eq(&mut self, eval: bool) -> Option<ExprVal> {
        let mut left = self.parse_rel(eval)?;
        while let Some(op) = self
            .peek_op()
            .filter(|s| matches!(*s, "==" | "!=" | "not_eq"))
        {
            self.tokens = &self.tokens[1..];
            let right = self.parse_rel(eval)?;
            let is_eq = op == "==";
            left = apply_bin(left, right, |a, b| {
                Some(CppVal::from_bool((a.bits == b.bits) == is_eq))
            })?;
        }
        Some(left)
    }

    fn parse_rel(&mut self, eval: bool) -> Option<ExprVal> {
        let mut left = self.parse_shift(eval)?;
        while let Some(op) = self
            .peek_op()
            .filter(|s| matches!(*s, "<" | "<=" | ">" | ">="))
        {
            self.tokens = &self.tokens[1..];
            let right = self.parse_shift(eval)?;
            left = apply_bin(left, right, |a, b| Some(eval_rel(op, a, b)))?;
        }
        Some(left)
    }

    fn parse_shift(&mut self, eval: bool) -> Option<ExprVal> {
        let mut left = self.parse_add(eval)?;
        while let Some(op) = self.peek_op().filter(|s| matches!(*s, "<<" | ">>")) {
            self.tokens = &self.tokens[1..];
            let right = self.parse_add(eval)?;
            left = apply_bin(left, right, |a, b| {
                if !eval {
                    return Some(CppVal {
                        bits: 0,
                        unsigned: a.unsigned,
                    });
                }
                eval_shift(op, a, b)
            })?;
        }
        Some(left)
    }

    fn parse_add(&mut self, eval: bool) -> Option<ExprVal> {
        let mut left = self.parse_mul(eval)?;
        while let Some(op) = self.peek_op().filter(|s| matches!(*s, "+" | "-")) {
            self.tokens = &self.tokens[1..];
            let right = self.parse_mul(eval)?;
            left = apply_bin(left, right, |a, b| {
                let bits = if op == "+" {
                    a.bits.wrapping_add(b.bits)
                } else {
                    a.bits.wrapping_sub(b.bits)
                };
                Some(CppVal {
                    bits,
                    unsigned: a.unsigned || b.unsigned,
                })
            })?;
        }
        Some(left)
    }

    fn parse_mul(&mut self, eval: bool) -> Option<ExprVal> {
        let mut left = self.parse_unary(eval)?;
        while let Some(op) = self.peek_op().filter(|s| matches!(*s, "*" | "/" | "%")) {
            self.tokens = &self.tokens[1..];
            let right = self.parse_unary(eval)?;
            left = apply_bin(left, right, |a, b| {
                if !eval {
                    return Some(CppVal {
                        bits: 0,
                        unsigned: a.unsigned || b.unsigned,
                    });
                }
                eval_mul(op, a, b)
            })?;
        }
        Some(left)
    }

    fn parse_unary(&mut self, eval: bool) -> Option<ExprVal> {
        let Some(op) = self.peek_op() else {
            return self.parse_primary(eval);
        };
        if op == "defined" {
            return self.parse_defined();
        }
        if matches!(op, "!" | "not" | "+" | "-" | "~" | "compl") {
            self.tokens = &self.tokens[1..];
            let inner = self.parse_unary(eval)?;
            return apply_unary(op, inner);
        }
        self.parse_primary(eval)
    }

    fn parse_defined(&mut self) -> Option<ExprVal> {
        self.tokens = &self.tokens[1..];
        let has_paren = self.consume_if(|s| s == "(");
        let ident = self.peek()?;
        if ident.literal() || !is_cpp_ident(ident.spelling()) {
            return None;
        }
        self.tokens = &self.tokens[1..];
        if has_paren && !self.consume_if(|s| s == ")") {
            return None;
        }
        Some(ExprVal::Macro)
    }

    fn parse_primary(&mut self, eval: bool) -> Option<ExprVal> {
        let tok = self.peek()?;
        if tok.literal() {
            self.tokens = &self.tokens[1..];
            return parse_cpp_literal(tok.spelling(), self.signedness, &mut self.char_usage);
        }
        let spelling = tok.spelling();
        if spelling == "(" {
            self.tokens = &self.tokens[1..];
            let val = self.parse_ternary(eval)?;
            return self.consume_if(|s| s == ")").then_some(val);
        }
        if is_cpp_ident(spelling) && !is_operator_word(spelling) {
            self.tokens = &self.tokens[1..];
            if spelling.starts_with("__has_") && self.consume_if(|s| s == "(") {
                self.skip_balanced_parens()?;
            }
            return Some(ExprVal::Macro);
        }
        None
    }

    fn skip_balanced_parens(&mut self) -> Option<()> {
        let mut depth = 1usize;
        for (i, tok) in self.tokens.iter().enumerate() {
            if tok.is("(") {
                depth += 1;
            } else if tok.is(")") {
                depth -= 1;
                if depth == 0 {
                    self.tokens = &self.tokens[i + 1..];
                    return Some(());
                }
            }
        }
        None
    }
}

fn branch_eval(parent_eval: bool, cond: ExprVal, need_truthy: bool) -> bool {
    parent_eval && !matches!(cond, ExprVal::Known(v) if v.is_nonzero() != need_truthy)
}

fn select_ternary(cond: ExprVal, then_val: ExprVal, else_val: ExprVal) -> Option<ExprVal> {
    let (ExprVal::Known(v), ExprVal::Known(t), ExprVal::Known(e)) = (cond, then_val, else_val)
    else {
        return None;
    };
    let (selected, other) = if v.is_nonzero() { (t, e) } else { (e, t) };
    Some(ExprVal::Known(CppVal {
        bits: selected.bits,
        unsigned: selected.unsigned || other.unsigned,
    }))
}

fn eval_short_circuit(left: ExprVal, right: ExprVal, decisive: bool) -> ExprVal {
    match (left, right) {
        (ExprVal::Known(a), _) if a.is_nonzero() == decisive => {
            ExprVal::Known(CppVal::from_bool(decisive))
        }
        (_, ExprVal::Known(b)) if b.is_nonzero() == decisive => {
            ExprVal::Known(CppVal::from_bool(decisive))
        }
        (ExprVal::Known(_), ExprVal::Known(_)) => ExprVal::Known(CppVal::from_bool(!decisive)),
        _ => ExprVal::Macro,
    }
}

fn apply_unary(op: &str, inner: ExprVal) -> Option<ExprVal> {
    let ExprVal::Known(v) = inner else {
        return matches!(op, "!" | "not").then_some(ExprVal::Macro);
    };
    let result = match op {
        "!" | "not" => CppVal::from_bool(!v.is_nonzero()),
        "+" => v,
        "-" => CppVal {
            bits: v.bits.wrapping_neg(),
            unsigned: v.unsigned,
        },
        _ => CppVal {
            bits: !v.bits,
            unsigned: v.unsigned,
        },
    };
    Some(ExprVal::Known(result))
}

fn apply_bin(
    left: ExprVal,
    right: ExprVal,
    op: impl FnOnce(CppVal, CppVal) -> Option<CppVal>,
) -> Option<ExprVal> {
    match (left, right) {
        (ExprVal::Known(a), ExprVal::Known(b)) => op(a, b).map(ExprVal::Known),
        _ => None,
    }
}

fn is_cpp_ident(s: &str) -> bool {
    let Some(first) = s.as_bytes().first().copied() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn is_operator_word(s: &str) -> bool {
    matches!(
        s,
        "and"
            | "and_eq"
            | "bitand"
            | "bitor"
            | "compl"
            | "not"
            | "not_eq"
            | "or"
            | "or_eq"
            | "xor"
            | "xor_eq"
    )
}

#[cfg(test)]
mod tests {
    use super::{CondEval, eval_cpp_cond};
    use crate::lexer::{Language, lex};

    fn evaluate(expression: &str) -> CondEval {
        eval_cpp_cond(&lex(expression, Language::Cpp).tokens)
    }

    #[test]
    fn integer_operators_preserve_values_and_mixed_signedness() {
        let expressions = [
            "(3 | 1) == 3",
            "(3 ^ 1) == 2",
            "(3 & 1) == 1",
            "(-2 | 1u) > 0",
            "(-2 ^ 1u) > 0",
            "(-1 & 0x8000000000000000u) > 0",
            "(-2 + 1u) > 0",
            "!1 == 0",
            "+4 == 4",
            "~0 == -1",
            "3 == 3",
            "2 < 3",
            "(4 >> 1) == 2",
            "2 + 3 == 5",
            "2 * 3 == 6",
        ];

        let outcomes = expressions.map(evaluate);

        assert_eq!(outcomes, expressions.map(|_| CondEval::Known(true)));
    }

    #[test]
    fn macro_guards_are_distinguished_from_unsupported_expressions() {
        use CondEval::{Known, MacroGuard, Unsupported};
        let cases = [
            ("_FEATURE", MacroGuard),
            ("defined(FEATURE)", MacroGuard),
            ("defined(true)", Unsupported),
            ("defined($FEATURE)", Unsupported),
            ("defined(feature$name)", Unsupported),
            ("and_eq", Unsupported),
            ("^", Unsupported),
            ("FEATURE(1)", Unsupported),
            ("__has_feature", MacroGuard),
            ("__has_feature(a(b) c(d))", MacroGuard),
            ("__has_feature(a(b) c(d)", Unsupported),
            ("__has_feature(\"(\" ')')", MacroGuard),
            ("__has_feature(a(b)) || true", Known(true)),
            ("FEATURE || true", Known(true)),
            ("FEATURE || false", MacroGuard),
            ("FEATURE && false", Known(false)),
            ("FEATURE && true", MacroGuard),
            ("FEATURE || (1 / 0)", Unsupported),
            ("true || (1 / 0)", Known(true)),
            ("false || 0", Known(false)),
            ("true && 2", Known(true)),
            ("false ? (1 / 0) : true", Known(true)),
            ("false", Known(false)),
            ("nullptr", MacroGuard),
            ("NULL", MacroGuard),
        ];

        let outcomes = cases.map(|(expression, _)| evaluate(expression));

        assert_eq!(outcomes, cases.map(|(_, outcome)| outcome));
    }
}
