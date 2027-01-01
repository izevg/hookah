//! Preprocessor conditional directive filtering for C/C++ structural extraction.
//!
//! Evaluates pure integer-literal `#if` / `#elif` / `#else` / `#endif` chains statically so dead
//! branches never inflate decisions or corrupt signatures, while marking ambiguous multi-branch or
//! delimiter-unbalanced non-literal conditionals incomplete.

use super::super::super::{Lexed, Token};
use super::expr::{CondEval, eval_cpp_cond};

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
        active: bool,
        exhausted: bool,
    },
}

impl CondFrame {
    fn unknown() -> Self {
        Self::Unknown {
            branches_with_code: 0,
            cur_has_code: false,
            unbalanced: false,
            delims: Vec::new(),
            active: true,
            exhausted: false,
        }
    }

    fn finish_branch(&mut self) {
        if let Self::Unknown {
            branches_with_code,
            cur_has_code,
            unbalanced,
            delims,
            ..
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
    let mut skip_until = 0;
    for (idx, token) in lexed.tokens.iter().enumerate() {
        if idx < skip_until {
            continue;
        }
        if let Some(range) = range_iter.peek().filter(|r| r.start == idx) {
            let dir = &lexed.tokens[(*range).clone()];
            apply_cond_directive(dir, &mut stack, &mut incomplete);
            skip_until = range.end;
            range_iter.next();
        } else if is_cond_active(&stack) {
            record_unknown_branch_token(&mut stack, token);
            code.push(token.clone());
            orig_indices.push(idx);
        }
    }
    incomplete |= !stack.is_empty();
    (code, orig_indices, incomplete)
}

fn is_cond_active(stack: &[CondFrame]) -> bool {
    stack.iter().all(|f| {
        !matches!(
            f,
            CondFrame::DeadParent
                | CondFrame::Literal { active: false, .. }
                | CondFrame::Unknown { active: false, .. }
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
        "if" => push_if_frame(&dir[2..], stack, incomplete),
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

fn push_if_frame(expr: &[Token<'_>], stack: &mut Vec<CondFrame>, incomplete: &mut bool) {
    if !is_cond_active(stack) {
        stack.push(CondFrame::DeadParent);
        return;
    }
    match eval_cpp_cond(expr) {
        CondEval::Known(val) => stack.push(CondFrame::Literal {
            taken: val,
            active: val,
        }),
        CondEval::MacroGuard => stack.push(CondFrame::unknown()),
        CondEval::Unsupported => {
            *incomplete = true;
            stack.push(CondFrame::unknown());
        }
    }
}

fn apply_elif_frame(kw: &str, expr: &[Token<'_>], stack: &mut [CondFrame], incomplete: &mut bool) {
    let Some(top) = stack.last_mut() else {
        *incomplete = true;
        return;
    };
    match top {
        CondFrame::DeadParent => {}
        CondFrame::Literal {
            taken: true,
            active,
        } => *active = false,
        CondFrame::Literal { taken: false, .. } => {
            *top = eval_elif_branch(kw, expr, incomplete);
        }
        CondFrame::Unknown { .. } => {
            top.finish_branch();
            apply_unknown_elif(kw, expr, top, incomplete);
        }
    }
}

fn apply_unknown_elif(kw: &str, expr: &[Token<'_>], top: &mut CondFrame, incomplete: &mut bool) {
    let CondFrame::Unknown {
        active, exhausted, ..
    } = top
    else {
        return;
    };
    if *exhausted {
        *active = false;
        return;
    }
    if kw != "elif" {
        *active = true;
        return;
    }
    match eval_cpp_cond(expr) {
        CondEval::Known(false) => *active = false,
        CondEval::Known(true) => {
            *active = true;
            *exhausted = true;
        }
        CondEval::MacroGuard => *active = true,
        CondEval::Unsupported => {
            *incomplete = true;
            *active = true;
        }
    }
}

fn eval_elif_branch(kw: &str, expr: &[Token<'_>], incomplete: &mut bool) -> CondFrame {
    if kw != "elif" {
        return CondFrame::unknown();
    }
    match eval_cpp_cond(expr) {
        CondEval::Known(val) => CondFrame::Literal {
            taken: val,
            active: val,
        },
        CondEval::MacroGuard => CondFrame::unknown(),
        CondEval::Unsupported => {
            *incomplete = true;
            CondFrame::unknown()
        }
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
        CondFrame::Unknown { .. } => {
            top.finish_branch();
            if let CondFrame::Unknown {
                active, exhausted, ..
            } = top
            {
                *active = !*exhausted;
                *exhausted = true;
            }
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::{Language, lex};

    #[test]
    fn preserves_code_indices_around_a_multi_token_directive() {
        let lexed = lex("before\n#define VALUE (1 + 2)\nafter", Language::Cpp);

        let (tokens, original_indices, _) = filter_cpp_directives(&lexed);
        let spellings: Vec<_> = tokens.iter().map(Token::spelling).collect();

        assert_eq!(
            (spellings, original_indices),
            (vec!["before", "after"], vec![0, 9])
        );
    }

    #[test]
    fn macro_guard_accepts_balanced_array_and_initializer_delimiters() {
        let lexed = lex(
            "#ifndef EXTERNAL\nint values[] = {0};\n#endif",
            Language::Cpp,
        );

        let (tokens, _, incomplete) = filter_cpp_directives(&lexed);
        let spellings: Vec<_> = tokens.iter().map(Token::spelling).collect();

        assert!(!incomplete);
        assert_eq!(
            spellings,
            ["int", "values", "[", "]", "=", "{", "0", "}", ";"]
        );
    }

    #[test]
    fn constant_false_elif_leaves_the_else_branch_active() {
        let lexed = lex(
            "#if 0\ndead\n#elif 0\nalso_dead\n#else\nlive\n#endif",
            Language::Cpp,
        );

        let (tokens, _, incomplete) = filter_cpp_directives(&lexed);
        let spellings: Vec<_> = tokens.iter().map(Token::spelling).collect();

        assert!(!incomplete);
        assert_eq!(spellings, ["live"]);
    }
}
