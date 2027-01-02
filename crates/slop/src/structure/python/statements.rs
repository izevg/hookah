use super::{Delimiters, Token, is};

pub(super) struct Statement {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) indent: u32,
    pub(super) colon: Option<usize>,
    pub(super) suite_end: usize,
}

fn statement_bounds(
    tokens: &[Token<'_>],
    pairs: &Delimiters,
    start: usize,
) -> (usize, Option<usize>) {
    let mut end = start;
    let mut colon = None;
    let mut lambda_headers = 0_u32;
    while end < tokens.len() {
        if is(tokens, end, "lambda") {
            lambda_headers += 1;
        } else if is(tokens, end, ":") {
            if lambda_headers > 0 {
                lambda_headers -= 1;
            } else if colon.is_none() {
                colon = Some(end);
            }
        }
        let next = pairs.after_group(end);
        debug_assert!(next > end);
        let continued = is(tokens, end, "\\");
        end = next;
        if !continued
            && tokens
                .get(end)
                .is_none_or(|next| next.line > tokens[end - 1].end_line)
        {
            break;
        }
    }
    (end, colon)
}

pub(super) fn statements(tokens: &[Token<'_>], pairs: &Delimiters) -> Vec<Statement> {
    let mut statements = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    let mut resume = 0;
    for start in 0..tokens.len() {
        if start < resume {
            continue;
        }
        let (end, colon) = statement_bounds(tokens, pairs, start);
        let indent = tokens[start].indent;
        let index = statements.len();
        while stack.last().is_some_and(|&prior| {
            let statement: &Statement = &statements[prior];
            statement.indent >= indent
        }) {
            if let Some(prior) = stack.pop() {
                statements[prior].suite_end = index;
            }
        }
        let head = start + usize::from(is(tokens, start, "async"));
        let compound = tokens.get(head).is_some_and(|token| {
            matches!(
                token.text,
                "def"
                    | "class"
                    | "if"
                    | "elif"
                    | "else"
                    | "for"
                    | "while"
                    | "try"
                    | "except"
                    | "finally"
                    | "with"
                    | "match"
                    | "case"
            )
        });
        if compound && colon == Some(end - 1) {
            stack.push(index);
        }
        statements.push(Statement {
            start,
            end,
            indent,
            colon: colon.filter(|_| compound),
            suite_end: index + 1,
        });
        debug_assert!(end > start);
        resume = end;
    }
    for index in stack {
        statements[index].suite_end = statements.len();
    }
    statements
}
