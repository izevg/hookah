mod detect;
mod groups;

use std::path::Path;

use hookah_domain::slop::{AnalysisState, CloneGroup, SlopThresholds};

use super::lexer::Token;

pub(super) struct Source {
    codes: Vec<u32>,
    lines: Vec<(u32, u32)>,
    cuts: Vec<usize>,
    declaration_starts: Vec<usize>,
}

impl Source {
    pub fn from_tokens(tokens: &[Token<'_>], cuts: Vec<usize>) -> Self {
        let mut body = tokens;
        while let Some(length) = import_length(body) {
            let before = body.len();
            body = &body[length..];
            debug_assert!(body.len() < before);
        }
        let skipped = tokens.len() - body.len();
        let mut codes = Vec::with_capacity(body.len());
        let mut lines = Vec::with_capacity(body.len());
        let mut declaration_starts = Vec::new();
        for (index, token) in body.iter().enumerate() {
            codes.push(token.clone_code());
            lines.push((token.line, token.end_line));
            if starts_declaration(&body[index..]) {
                declaration_starts.push(index);
            }
        }
        let cuts = cuts
            .into_iter()
            .filter_map(|cut| cut.checked_sub(skipped))
            .collect();
        Self {
            codes,
            lines,
            cuts,
            declaration_starts,
        }
    }

    pub fn len(&self) -> usize {
        self.codes.len()
    }
}

fn starts_declaration(tokens: &[Token<'_>]) -> bool {
    match tokens {
        [token, ..] if token.ident() => false,
        [token, ..] if matches!(token.text, "fn" | "function" | "def") => true,
        [keyword, name, equals, value, ..] => {
            matches!(keyword.text, "let" | "const" | "var")
                && name.ident()
                && equals.is("=")
                && !matches!(value.text, "[" | "{")
        }
        _ => false,
    }
}

// Static JavaScript imports can span multiple lines and end with import attributes.
fn import_length(tokens: &[Token<'_>]) -> Option<usize> {
    let (first, rest) = tokens.split_first()?;
    if !first.is("import") {
        return None;
    }
    let module = if rest.first()?.literal() {
        0
    } else {
        rest.windows(2)
            .take_while(|pair| !matches!(pair[0].text, "." | ";" | "(" | "="))
            .position(|pair| pair[0].is("from") && pair[1].literal())?
            + 1
    };
    let mut end = module + 2;
    if tokens
        .get(end)
        .is_some_and(|token| token.is("with") || token.is("assert"))
        && tokens.get(end + 1).is_some_and(|token| token.is("{"))
    {
        end += tokens[end + 2..].iter().position(|token| token.is("}"))? + 3;
    }
    Some(end + usize::from(tokens.get(end).is_some_and(|token| token.is(";"))))
}

#[derive(Clone, Copy)]
pub(super) struct Input<'a> {
    pub path: &'a Path,
    pub source: &'a Source,
}

pub(super) struct Clones {
    pub groups: Vec<CloneGroup>,
    pub duplicated_lines: Vec<u32>,
    pub state: AnalysisState,
}

pub(super) fn find(
    inputs: &[Input<'_>],
    thresholds: &SlopThresholds,
    remaining_work: &mut usize,
) -> Clones {
    let mut empty = Clones {
        groups: Vec::new(),
        duplicated_lines: Vec::new(),
        state: AnalysisState::Complete,
    };
    if inputs
        .iter()
        .try_fold(thresholds.max_tokens_budget, |remaining, file| {
            remaining.checked_sub(file.source.len())
        })
        .is_none()
    {
        empty.state = token_budget_exhausted();
        return empty;
    }
    let result = detect::matches(inputs, thresholds, remaining_work)
        .and_then(|groups| groups::finalize(groups, inputs, thresholds, remaining_work));
    match result {
        Ok(clones) => clones,
        Err(Exhausted) => {
            empty.state = AnalysisState::Incomplete("Clone match work budget exhausted".into());
            empty
        }
    }
}

pub(super) fn token_budget_exhausted() -> AnalysisState {
    AnalysisState::Incomplete("Clone token budget exhausted".into())
}

#[derive(Debug)]
struct Exhausted;

fn spend(remaining: &mut usize, cost: usize) -> Result<(), Exhausted> {
    if let Some(left) = remaining.checked_sub(cost) {
        *remaining = left;
        Ok(())
    } else {
        *remaining = 0;
        Err(Exhausted)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Member {
    file: usize,
    start: usize,
}

#[derive(Debug)]
struct Group {
    length: usize,
    members: Vec<Member>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slop::lexer::{Language, lex};

    fn source(code: &str) -> Source {
        Source::from_tokens(&lex(code, Language::Node).tokens, Vec::new())
    }

    fn detect(files: &[(&str, &Source)], config: &SlopThresholds) -> Clones {
        let inputs: Vec<_> = files
            .iter()
            .map(|(name, source)| Input {
                path: Path::new(name),
                source,
            })
            .collect();
        let mut budget = config.max_match_work_budget;
        find(&inputs, config, &mut budget)
    }

    #[test]
    fn cloning_distinguishes_token_and_work_budget_exhaustion() {
        let code = source("let a = 1;\nlet b = 2;\nlet c = 3;");
        let inputs = ["a.ts", "b.ts"].map(|name| Input {
            path: Path::new(name),
            source: &code,
        });
        let mut thresholds = SlopThresholds {
            min_clone_tokens: code.len(),
            max_tokens_budget: code.len() * 2 - 1,
            ..SlopThresholds::default()
        };
        let mut budget = 5;

        let token_limited = find(&inputs, &thresholds, &mut budget);
        assert_eq!(
            token_limited.state,
            AnalysisState::Incomplete("Clone token budget exhausted".into())
        );
        assert_eq!(budget, 5);

        thresholds.max_tokens_budget += 1;
        let work_limited = find(&inputs, &thresholds, &mut budget);
        assert_eq!(
            work_limited.state,
            AnalysisState::Incomplete("Clone match work budget exhausted".into())
        );
        assert_eq!(budget, 0);
    }

    #[test]
    fn exact_and_renamed_content_share_one_maximal_group() {
        let template = |name: &str, number| {
            format!(
                "function {name}() {{\n{}\nreturn x;\n}}",
                format!("  let x = {number}; x += {number};\n").repeat(12)
            )
        };
        let original = source(&template("first", 12));
        let exact = source(&template("first", 12));
        let renamed = source(&template("second", 42).replace(" x", " y"));
        let clones = detect(
            &[("a.ts", &original), ("b.ts", &exact), ("c.ts", &renamed)],
            &SlopThresholds::default(),
        );
        assert_eq!(clones.state, AnalysisState::Complete);
        let full = &clones.groups[0];
        assert_eq!(full.id, "clone-group-1");
        assert_eq!(full.token_count, original.len());
        assert_eq!(full.members.len(), 3);
        assert_eq!(clones.groups.len(), 1);
        assert_eq!(clones.duplicated_lines, [16, 16, 16]);
    }

    #[test]
    fn repeated_data_and_import_prologues_do_not_form_clone_groups() {
        for (language, table) in [
            (
                Language::Python,
                format!("values = [\n{}]\n", "  42,\n".repeat(70)),
            ),
            (
                Language::Python,
                format!("__all__ = [\n{}]\n", "  'name',\n".repeat(70)),
            ),
            (
                Language::Node,
                format!("let names = [\n{}];\n", "  'name',\n".repeat(70)),
            ),
            (
                Language::Rust,
                format!(
                    "const KEYWORDS: &[(&str, u8)] = &[\n{}];\n",
                    "  (\"keyword\", NODE),\n".repeat(42)
                ),
            ),
            (
                Language::Node,
                "import data from \"./value.json\" with { type: \"json\" };\n".repeat(30),
            ),
        ] {
            let source = Source::from_tokens(&lex(&table, language).tokens, Vec::new());
            let report = detect(
                &[("a", &source), ("b", &source)],
                &SlopThresholds::default(),
            );
            assert_eq!(report.state, AnalysisState::Complete, "{language:?}");
            assert!(
                report.groups.is_empty(),
                "{language:?}: {:?}",
                report.groups
            );
            assert_eq!(report.duplicated_lines, [0, 0], "{language:?}");
        }
    }

    #[test]
    fn static_import_variants_preserve_the_code_that_follows() {
        let function = "function run() {\n  return 1;\n}\n";
        let imports = concat!(
            "import './side-effect'\n",
            "import {\n  module as value,\n  \"quoted\" as alias\n} from './named';\n",
            "import data from './data' with { type: \"json\" };\n",
            "import legacy from './legacy' assert { type: \"json\" };\n",
        );
        let originals = source(&format!("{imports}{function}"));
        let bare = source(function);
        assert_eq!(originals.codes, bare.codes);
        assert_eq!(originals.lines.first(), Some(&(8, 8)));
        assert_eq!(originals.declaration_starts, [0]);

        for following in ["assert(ready);", "try { run(); } finally { close(); }"] {
            let prefixed = source(&format!("import './setup'\n{following}"));
            assert_eq!(prefixed.codes, source(following).codes);
            assert_eq!(prefixed.lines.first(), Some(&(2, 2)));
        }

        for non_static in [
            "import('data');",
            "import.meta.url\nimport value from './next';",
            "import factory = require('data');",
            "import data from './data' with {",
        ] {
            let lexed = lex(non_static, Language::Node);
            assert_eq!(
                Source::from_tokens(&lexed.tokens, Vec::new()).len(),
                lexed.tokens.len(),
                "{non_static}",
            );
        }
    }

    #[test]
    fn duplicated_functions_are_detected_in_every_code_language() {
        let operations = "value = lookup(value) + cast(42) / factor";
        let rust_body = format!("    {operations};\n    if ready {{ return value; }}\n").repeat(8);
        let python_body =
            format!("    {operations}\n    if ready:\n        return value\n").repeat(8);
        for (language, function) in [
            (
                Language::Rust,
                format!("fn run() {{\n{}}}", "    value += 1;\n".repeat(50)),
            ),
            (Language::Node, format!("function run() {{\n{rust_body}}}")),
            (Language::Python, format!("def run():\n{python_body}")),
            (Language::Java, format!("int run() {{\n{rust_body}}}")),
        ] {
            let source = Source::from_tokens(&lex(&function, language).tokens, Vec::new());
            let report = detect(
                &[("a", &source), ("b", &source)],
                &SlopThresholds::default(),
            );
            assert_eq!(report.state, AnalysisState::Complete, "{language:?}");
            assert_eq!(report.groups.len(), 1, "{language:?}: {:?}", report.groups);
            assert_eq!(report.groups[0].token_count, source.len());
        }
    }

    #[test]
    fn declarations_distinguish_executable_code_from_literal_tables() {
        for (language, text, expected) in [
            (Language::Rust, "fn run() {}", true),
            (Language::Python, "def run(): pass", true),
            (Language::Python, "fn = ['a', 'b']", false),
            (Language::Node, "function run() {}", true),
            (Language::Node, "let key = request()", true),
            (Language::Node, "const key = 1", true),
            (Language::Node, "var key = 'one'", true),
            (Language::Node, "let list = [1, 2]", false),
            (Language::Node, "const map = { a: 1 }", false),
            (Language::Node, "let [a, b] = values", false),
            (Language::Node, "let typed: number", false),
            (Language::Node, "return result = lookup()", false),
        ] {
            let lexed = lex(text, language);
            assert_eq!(starts_declaration(&lexed.tokens), expected, "{text}");
        }
    }

    #[test]
    fn short_repeats_of_scalar_declarations_remain_clones() {
        let left = source("let x = 1;\nlet y = 2;\nlet z = 3;\n");
        let right = source("let a = 4;\nlet b = 5;\nlet c = 6;\n");
        let report = detect(
            &[("a.ts", &left), ("b.ts", &right)],
            &SlopThresholds {
                min_clone_tokens: 15,
                ..Default::default()
            },
        );
        assert_eq!(report.groups.len(), 1);
        assert_eq!(report.duplicated_lines, [3, 3]);
    }

    #[test]
    fn a_single_short_repetitive_run_does_not_self_overlap() {
        let repetitive = source(&"let value = 42;\n".repeat(30));
        let report = detect(&[("single.ts", &repetitive)], &SlopThresholds::default());
        assert_eq!(report.state, AnalysisState::Complete);
        assert!(report.groups.is_empty());
        assert_eq!(report.duplicated_lines, [0]);
    }

    #[test]
    fn disjoint_repeats_in_one_file_are_detected() {
        let fragment = format!(
            "function run() {{\n{}return value;\n}}\n",
            "let value = 42;\n".repeat(23)
        );
        let repeated = source(&format!(
            "{fragment}export const separator = <Thing />;\n{fragment}"
        ));
        let report = detect(&[("double.ts", &repeated)], &SlopThresholds::default());
        assert_eq!(report.state, AnalysisState::Complete);
        assert_eq!(report.groups.len(), 1);
        let members = &report.groups[0].members;
        assert_eq!(members.len(), 2);
        assert!(members[0].end_line < members[1].start_line);
        assert_eq!(report.duplicated_lines, [52]);
    }

    #[test]
    fn prunes_overlapping_occurrences_in_cross_file_groups() {
        let source = source(&"let value = 42;\n".repeat(45));
        let inputs = ["a.ts", "b.ts"].map(|name| Input {
            path: Path::new(name),
            source: &source,
        });
        let groups = vec![Group {
            length: 100,
            members: vec![
                Member { file: 0, start: 99 },
                Member { file: 0, start: 10 },
                Member {
                    file: 0,
                    start: 110,
                },
                Member { file: 1, start: 0 },
            ],
        }];
        let thresholds = SlopThresholds::default();
        let mut budget = thresholds.max_match_work_budget;
        let result = groups::finalize(groups, &inputs, &thresholds, &mut budget);
        let Ok(result) = result else {
            panic!("Clone work budget was exhausted")
        };
        assert_eq!(result.groups.len(), 1);
        assert_eq!(
            result.groups[0]
                .members
                .iter()
                .map(|member| member.start_line)
                .collect::<Vec<_>>(),
            [3, 23, 1]
        );
        assert_eq!(result.duplicated_lines, [40, 20]);
    }

    #[test]
    fn minimum_and_file_boundaries_are_enforced() {
        let short = source(&"foo(foo + 1);\n".repeat(9));
        assert!(short.len() < 100);
        assert!(
            detect(
                &[("a.ts", &short), ("b.ts", &short), ("c.ts", &short)],
                &SlopThresholds::default()
            )
            .groups
            .is_empty()
        );
    }

    #[test]
    fn budget_exhaustion_reports_incomplete() {
        let code = source(&"foo(foo + 1);\n".repeat(30));
        for thresholds in [
            SlopThresholds {
                max_match_work_budget: 1,
                ..Default::default()
            },
            SlopThresholds {
                max_tokens_budget: 1,
                ..Default::default()
            },
        ] {
            let clones = detect(&[("a.ts", &code), ("b.ts", &code)], &thresholds);
            assert!(matches!(clones.state, AnalysisState::Incomplete(_)));
            assert!(clones.groups.is_empty());
        }
    }
}
