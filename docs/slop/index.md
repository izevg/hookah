# Sloppiness analysis

Hookah measures source code with a fast native Rust analyzer. It looks for structural complexity,
repeated code, low-value comments, and bypasses of safety checks. It reads source without invoking
compilers, linters, or language runtimes. Hook analysis fails open on internal errors. The default
`warn` mode sends findings to the agent as advisories and lets the hook continue.

## Score

The sloppiness index runs from 0 to 100, with lower scores indicating less measured debt.
Scoring version `0.1.0-provisional` combines four dimensions. Whole-project and changed-file
scores use production files. Tests can still report findings and appear in the JSON file breakdown.
A single-file audit uses a file-specific scale and scores the selected file directly.

| Dimension | Weight | Measures |
| --- | ---: | --- |
| Complexity Erosion | 45% | Share of function complexity mass above the cyclomatic complexity limit, plus the number of functions above it |
| Duplication | 25% | Density of duplicated source lines and the number of clone groups |
| AI Hygiene | 15% | Number and density of comment findings |
| Safety Escapes | 15% | Suppressions, unchecked operations, and swallowed errors |

Complexity erosion and duplication each average a count score with a smooth ratio score. For a
ratio `r` from 0 to 1, the ratio score is `100 × (1 + m) × r / (r + m)`, where `m` is 0.20
for complexity erosion and 0.10 for duplication. A swallowed error counts twice as much as
an escape hatch in the safety-escapes score.

Supported source languages are Rust, TypeScript, JavaScript, JSX, TSX, Python, and Java.
The optional `ui_a11y` rule family checks common accessibility issues in HTML, CSS, JSX, and TSX.
It reports findings without adding a fifth score dimension.

## Rules and default thresholds

SLOC counts lines with source code. The analyzer groups several related checks under each
configuration switch shown below.

| Rule | Rule family | Default threshold or trigger |
| --- | --- | --- |
| `slop/complexity` | `complexity` | More than `max_cc = 10` cyclomatic complexity per function |
| `slop/nesting` | `complexity` | More than `max_nesting = 4` nested levels |
| `slop/function-size` | `complexity` | More than `max_function_sloc = 80` source lines |
| `slop/param-bloat` | `complexity` | More than `max_params = 6` parameters |
| `slop/file-size` | `complexity` | More than `max_file_sloc = 400` source lines |
| `slop/duplication` | `duplication` | At least `min_clone_tokens = 100` tokens and `min_clone_lines = 3` lines in a matching block |
| `slop/comment-banner` | `comments` | Decorative separators and section banners |
| `slop/comment-narration` | `comments` | Step-by-step descriptions of operations visible in the code |
| `slop/comment-density` | `comments` | Four or more alternating comment/code lines, or an inline comment ratio above `max_comment_ratio_pct = 40` in a function with at least 10 SLOC |
| `slop/comment-over-explained` | `comments` | An inline comment block above `max_inline_comment_block = 5` lines |
| `slop/escape-hatch` | `escapes` | Language-specific bypasses, such as a blanket lint suppression |
| `slop/swallowed-error` | `escapes` | Error control flow that silently discards a failure |
| UI accessibility (`ui_a11y`) | `ui_a11y` | Off by default. Emits specific rules such as `slop/ui-outline-none` and `slop/ui-icon-button-no-label` |
| `slop/regression` | Stop hook | The project index rises more than `max_index_delta = 3` above the session snapshot. Warn mode emits an advisory, and block mode emits this finding. |

### Profiles, baselines, and budgets

- `minimal` enables complexity and escape rules and disables comments and duplication.
- `default` enables complexity, duplication, comments, and escapes with the thresholds above.
- `strict` uses the default rule families and lowers `max_cc` to 8, `max_nesting` to 3,
  `max_function_sloc` to 60, `max_file_sloc` to 300, and `max_params` to 5.

Session baselines store the starting index and numeric measurements per file and function.
Hooks report new discrete findings and report hotspots only when a metric exceeds its threshold
and worsens relative to its snapshot. Improvements and unchanged debt stay quiet. Stop also
compares the project index with the session's starting index.

Duplication compares code within the same language and skips repetitive data tables and
import-only prologues. TypeScript and JavaScript, including TSX and JSX, are one language group.
Duplication has a token budget of `max_tokens_budget = 2000000` and a matching work budget of
`max_match_work_budget = 100000000`. An exhausted budget can produce a partial report
(`partial: true`) and a degraded duplication row. Incomplete duplication receives the maximum
duplication points so truncation cannot hide debt. An incomplete source file marks the
production score partial while leaving the project duplication score based on the clone results.

See [configuration](../configuration.md#the-slop-table-for-native-analysis) to customize the defaults.

## CLI reference

```sh
hookah slop [PATHS...] [--changed] [--root DIR] [--json] [--max-score N] [--fail-on-regression] [--top N] [--include-tests]
```

With no paths, the audit scans the selected root, which defaults to the current directory. Paths
can be absolute or relative to that root and must exist within it. For an individual file the
analyzer reads the file directly. A directory or a list of paths selects rows and findings from
the root analysis, so clone matches can still point to an unselected peer. An explicit audit
runs with the configured rules and thresholds even when hook mode is `off`.

| Option | Behavior |
| --- | --- |
| `--root DIR` | Audit this directory, including when it is below a project manifest |
| `--changed` | Score staged, unstaged, and untracked files under the root. Conflicts with explicit paths. A clean Git worktree returns zero. |
| `--json` | Emit one versioned JSON report on stdout |
| `--max-score N` | Fail if the index exceeds `N`, an integer from 0 to 100 |
| `--fail-on-regression` | Fail if the index exceeds the latest recorded status index plus `max_index_delta`. A missing status index leaves the gate open. |
| `--top N` | Cap the file rows, ordered by descending score, descending SLOC, then path. The default is 10 in text and unlimited in JSON. Text shows production files by default and falls back to test files when the selection contains only tests. |
| `--include-tests` | Include test files in the text table alongside production files. JSON always includes both, subject to `--top`. |
| `--report-limit N` | Global limit on finding lines, with a `+N more` line when truncated. The default is 20. |

Exit 0 means the audit finished and passed all requested gates. Exit 1 means a gate failed or
the audit could not read its inputs. A gate failure prints the report on stdout and its reason on
stderr. Exit 2 indicates invalid command-line arguments. The audit leaves recorded hook status
and session baselines intact.

### JSON v1

| Field | Type and meaning |
| --- | --- |
| `v` | Integer schema version, currently `1` |
| `root` | Canonical audit root as a path string |
| `scoring_version` | String identifying the scoring formula, currently `0.1.0-provisional` |
| `direction` | String `lower-is-better` |
| `index` | Integer from 0 to 100 |
| `partial` | Boolean indicating incomplete analysis |
| `changed_only` | Boolean indicating whether `--changed` scoped the audit |
| `dimensions` | Four objects with string `dimension`, integer `points`, numeric `normalized` (percent, rounded to one decimal), boolean `degraded`, and string `summary` |
| `files` | Objects with root-relative string `path`, integer `score`, `sloc`, `max_cc`, and `findings`, and boolean `is_test` for test files |
| `findings` | An array of formatted strings such as `src/calc.rs:8: [slop] warning: Decorative comment banner [slop/comment-banner]` |
