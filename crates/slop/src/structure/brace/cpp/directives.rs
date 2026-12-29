//! Preprocessor conditional directive filtering for C/C++ structural extraction.
//!
//! Evaluates pure integer-literal `#if` / `#elif` / `#else` / `#endif` chains statically so dead
//! branches never inflate decisions or corrupt signatures, while marking ambiguous multi-branch or
//! delimiter-unbalanced non-literal conditionals incomplete.

use super::super::super::{Lexed, Token};

enum CondFrame {
    DeadParent,
    Literal {
        taken: bool,
        active: bool,
    },
    Unknown {
        branches_with_code: u32,
        cur_has_code: bool,
        unbalanced: bool,
        delims: Vec<u8>,
    },
}

impl CondFrame {
    fn unknown() -> Self {
        Self::Unknown {
            branches_with_code: 0,
            cur_has_code: false,
            unbalanced: false,
            delims: Vec::new(),
        }
    }

    fn finish_branch(&mut self) {
        if let Self::Unknown {
            branches_with_code,
            cur_has_code,
            unbalanced,
            delims,
        } = self
        {
            if *cur_has_code {
                *branches_with_code += 1;
                *cur_has_code = false;
            }
            if !delims.is_empty() {
                *unbalanced = true;
                delims.clear();
            }
        }
    }
}

/// Filters C/C++ preprocessor directive tokens while evaluating provable integer-literal `#if` /
/// `#elif` / `#else` / `#endif` conditionals and marking ambiguous non-literal multi-branch or
/// unbalanced conditionals incomplete.
pub(crate) fn filter_cpp_directives<'t>(lexed: &Lexed<'t>) -> (Vec<Token<'t>>, Vec<usize>, bool) {
    let mut code = Vec::with_capacity(lexed.tokens.len());
    let mut orig_indices = Vec::with_capacity(lexed.tokens.len());
    let mut stack: Vec<CondFrame> = Vec::new();
    let mut incomplete = false;
    let mut range_iter = lexed.directive_ranges.iter().peekable();
    let mut idx = 0usize;
    while idx < lexed.tokens.len() {
        if let Some(range) = range_iter.peek().filter(|r| r.start == idx) {
            let dir = &lexed.tokens[(*range).clone()];
            apply_cond_directive(dir, &mut stack, &mut incomplete);
            idx = range.end;
            range_iter.next();
            continue;
        }
        let token = &lexed.tokens[idx];
        if !token.directive && is_cond_active(&stack) {
            record_unknown_branch_token(&mut stack, token);
            code.push(token.clone());
            orig_indices.push(idx);
        }
        idx += 1;
    }
    incomplete |= !stack.is_empty();
    (code, orig_indices, incomplete)
}

fn is_cond_active(stack: &[CondFrame]) -> bool {
    stack.iter().all(|f| {
        !matches!(
            f,
            CondFrame::DeadParent | CondFrame::Literal { active: false, .. }
        )
    })
}

fn record_unknown_branch_token(stack: &mut [CondFrame], token: &Token<'_>) {
    for frame in stack.iter_mut() {
        let CondFrame::Unknown {
            cur_has_code,
            unbalanced,
            delims,
            ..
        } = frame
        else {
            continue;
        };
        *cur_has_code = true;
        if token.literal() {
            continue;
        }
        match token.spelling() {
            "(" => delims.push(b')'),
            "[" => delims.push(b']'),
            "{" => delims.push(b'}'),
            ")" | "]" | "}" => {
                let want = token.spelling().as_bytes()[0];
                if delims.last() == Some(&want) {
                    delims.pop();
                } else {
                    *unbalanced = true;
                }
            }
            _ => {}
        }
    }
}

fn apply_cond_directive(dir: &[Token<'_>], stack: &mut Vec<CondFrame>, incomplete: &mut bool) {
    let Some(kw) = dir.get(1).map(Token::spelling) else {
        return;
    };
    match kw {
        "if" => push_if_frame(&dir[2..], stack),
        "ifdef" | "ifndef" => {
            stack.push(if is_cond_active(stack) {
                CondFrame::unknown()
            } else {
                CondFrame::DeadParent
            });
        }
        "elif" | "elifdef" | "elifndef" => apply_elif_frame(kw, &dir[2..], stack, incomplete),
        "else" => apply_else_frame(stack, incomplete),
        "endif" => apply_endif_frame(stack, incomplete),
        _ => {}
    }
}

fn push_if_frame(expr: &[Token<'_>], stack: &mut Vec<CondFrame>) {
    if !is_cond_active(stack) {
        stack.push(CondFrame::DeadParent);
    } else if let Some(val) = eval_literal_cond(expr) {
        stack.push(CondFrame::Literal {
            taken: val,
            active: val,
        });
    } else {
        stack.push(CondFrame::unknown());
    }
}

fn apply_elif_frame(kw: &str, expr: &[Token<'_>], stack: &mut [CondFrame], incomplete: &mut bool) {
    let Some(top) = stack.last_mut() else {
        *incomplete = true;
        return;
    };
    match top {
        CondFrame::DeadParent => {}
        CondFrame::Literal { taken, active } => {
            if *taken {
                *active = false;
            } else if kw == "elif"
                && let Some(val) = eval_literal_cond(expr)
            {
                *taken = val;
                *active = val;
            } else {
                *top = CondFrame::unknown();
            }
        }
        CondFrame::Unknown { .. } => top.finish_branch(),
    }
}

fn apply_else_frame(stack: &mut [CondFrame], incomplete: &mut bool) {
    let Some(top) = stack.last_mut() else {
        *incomplete = true;
        return;
    };
    match top {
        CondFrame::DeadParent => {}
        CondFrame::Literal { taken, active } => {
            *active = !*taken;
            *taken = true;
        }
        CondFrame::Unknown { .. } => top.finish_branch(),
    }
}

fn apply_endif_frame(stack: &mut Vec<CondFrame>, incomplete: &mut bool) {
    let Some(mut frame) = stack.pop() else {
        *incomplete = true;
        return;
    };
    frame.finish_branch();
    if let CondFrame::Unknown {
        branches_with_code,
        unbalanced,
        ..
    } = frame
        && (branches_with_code >= 2 || unbalanced)
    {
        *incomplete = true;
    }
}

fn eval_literal_cond(tokens: &[Token<'_>]) -> Option<bool> {
    let mut pos = 0usize;
    let val = parse_or(tokens, &mut pos)?;
    (pos == tokens.len()).then_some(val != 0)
}

fn parse_or(tokens: &[Token<'_>], pos: &mut usize) -> Option<i128> {
    let mut left = parse_and(tokens, pos)?;
    while tokens
        .get(*pos)
        .is_some_and(|t| matches!(t.spelling(), "||" | "or"))
    {
        *pos += 1;
        let right = parse_and(tokens, pos)?;
        left = i128::from(left != 0 || right != 0);
    }
    Some(left)
}

fn parse_and(tokens: &[Token<'_>], pos: &mut usize) -> Option<i128> {
    let mut left = parse_cmp(tokens, pos)?;
    while tokens
        .get(*pos)
        .is_some_and(|t| matches!(t.spelling(), "&&" | "and"))
    {
        *pos += 1;
        let right = parse_cmp(tokens, pos)?;
        left = i128::from(left != 0 && right != 0);
    }
    Some(left)
}

fn parse_cmp(tokens: &[Token<'_>], pos: &mut usize) -> Option<i128> {
    let mut left = parse_unary(tokens, pos)?;
    while let Some(op) = tokens.get(*pos).map(Token::spelling) {
        let cmp = match op {
            "==" | "!=" | "<" | "<=" | ">" | ">=" => op,
            _ => break,
        };
        *pos += 1;
        let right = parse_unary(tokens, pos)?;
        left = i128::from(match cmp {
            "==" => left == right,
            "!=" => left != right,
            "<" => left < right,
            "<=" => left <= right,
            ">" => left > right,
            _ => left >= right,
        });
    }
    Some(left)
}

fn parse_unary(tokens: &[Token<'_>], pos: &mut usize) -> Option<i128> {
    let tok = tokens.get(*pos)?;
    if !tok.literal() {
        match tok.spelling() {
            "!" | "not" => {
                *pos += 1;
                return Some(i128::from(parse_unary(tokens, pos)? == 0));
            }
            "+" => {
                *pos += 1;
                return parse_unary(tokens, pos);
            }
            "-" => {
                *pos += 1;
                return Some(parse_unary(tokens, pos)?.wrapping_neg());
            }
            "~" => {
                *pos += 1;
                return Some(!parse_unary(tokens, pos)?);
            }
            "(" => {
                *pos += 1;
                let val = parse_or(tokens, pos)?;
                if tokens.get(*pos).is_some_and(|t| t.is(")")) {
                    *pos += 1;
                    return Some(val);
                }
                return None;
            }
            _ => return None,
        }
    }
    *pos += 1;
    parse_cpp_int_literal(tok.spelling())
}

fn parse_cpp_int_literal(raw: &str) -> Option<i128> {
    if raw == "true" {
        return Some(1);
    }
    if raw == "false" {
        return Some(0);
    }
    let clean: String = raw
        .trim_end_matches(['u', 'U', 'l', 'L', 'z', 'Z'])
        .chars()
        .filter(|&c| c != '\'')
        .collect();
    if let Some(hex) = clean
        .strip_prefix("0x")
        .or_else(|| clean.strip_prefix("0X"))
    {
        i128::from_str_radix(hex, 16).ok()
    } else if let Some(bin) = clean
        .strip_prefix("0b")
        .or_else(|| clean.strip_prefix("0B"))
    {
        i128::from_str_radix(bin, 2).ok()
    } else if clean.len() > 1 && clean.starts_with('0') {
        i128::from_str_radix(&clean[1..], 8).ok()
    } else {
        clean.parse::<i128>().ok()
    }
}
