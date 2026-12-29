# Sloppiness analysis

Hookah measures source code with a fast native Rust analyzer. It looks for structural complexity,
repeated code, low-value comments, and bypasses of safety checks. It reads source without invoking
compilers, linters, or language runtimes. Hook analysis fails open on internal errors. The default
`warn` mode sends findings to the agent as advisories and lets the hook continue.

## How it works

The analyzer runs in four stages on every audit, without starting a compiler or language runtime:

1. **Lexing and classification.** Each supported source file (Rust, TypeScript, JavaScript, JSX, TSX,
   Python, Java, PHP, C, C++) is tokenized by a native Rust lexer. Comments, strings, template
   literals, raw strings, preprocessor directives (for C/C++), and JSX/TSX elements are tracked
   directly so keywords inside strings or comments never inflate metrics.
2. **Structural extraction.** A lightweight parser walks the token stream for Rust, TypeScript,
   JavaScript, Python, Java, and PHP to find functions, measure source lines of code (SLOC), count
   parameters, track maximum nesting depth, and compute cyclomatic complexity (CC). In Rust files,
   inline `#[cfg(test)]` items are separated from production code using three-valued logic (`test`
   is true, `not(test)` is false, other `cfg` flags are unknown), so unit tests living in
   `src/*.rs` do not distort production metrics. C and C++ skip heuristic brace-function extraction
   in 0.9.0 and report lexical metrics only.
3. **Rule and clone evaluation.** Independent checks inspect function metrics, comment patterns,
   safety escapes (blanket lint/type suppressions, unchecked operations, and swallowed errors),
   optional `ui_a11y` checks, and duplicated blocks across files.
4. **Scoring and baseline diffing.** Production metrics are combined into the 0–100 Sloppiness Index
   and compared against the session baseline (`SlopSnapshot`) when running inside agent hooks.

![Hookah Slop tab showing the four scored dimensions, file hotspots, and findings explorer](../assets/panels/t3-slop.png)

## Score and math

The Sloppiness Index runs from `0` to `100`, where **lower is better**. Scoring version
`0.1.0-provisional` combines four weighted dimensions. Whole-project and `--changed` scores measure
**production files only** (test files can still emit findings and appear in JSON output, or in text
output with `--include-tests`). A single-file audit scores that file directly on a smaller file-level
count scale.

| Dimension | Weight | What it measures |
| --- | ---: | --- |
| Complexity Erosion | 45% | Share of function complexity mass above `max_cc`, plus how many functions exceed `max_cc` |
| Duplication | 25% | Share of duplicated production lines, plus the number of clone groups |
| AI Hygiene | 15% | Density and count of low-value comment findings (banners, narration, dense inline chatter) |
| Safety Escapes | 15% | Density and count of safety bypasses and swallowed errors (swallowed errors count 2×) |

### Why every dimension blends ratio and count (50 / 50)

Every dimension averages two \\(0\text{–}100\\) sub-scores: a **ratio or density score**
(concentration of debt) and a **count score** (total volume of debt):

\\[
\text{dimension}\_{\text{norm}} = \frac{\text{ratio or density score} + \text{count score}}{2}
\\]

Blending both avoids two common failure modes of single-metric scores:

- **Density alone** lets a 100,000-line monorepo hide 50 huge god functions behind a tiny percentage,
  while harshly penalizing a small 30-line helper file for a single finding.
- **Count alone** punishes large, clean codebases merely for having more files.

### The three normalization curves

All sub-scores map raw measurements onto a \\([0, 100]\\) scale:

1. **Smooth ratio curve**, used for Complexity Erosion ratio and Duplication line share:
   \\[
   \text{smooth}(r, m) = 100 \cdot \frac{(1 + m) \cdot r}{r + m}, \qquad r \in [0, 1]
   \\]
   Here \\(m\\) is the curve midpoint (\\(0.20\\) for Complexity Erosion, \\(0.10\\) for Duplication).
   At \\(r = 0\\) the score is \\(0\\); at \\(r = 1\\) it is \\(100\\); and it keeps rising smoothly
   across the entire range with **no flat plateau**. Reducing eroded mass from 60% to 30%
   immediately drops \\(\text{smooth}(r, 0.20)\\) from \\(90.0\\) to \\(72.0\\), so refactoring
   large hotspots shows up right away.
2. **Linear density curve**, used for AI Hygiene and Safety Escapes density:
   \\[
   \text{linear}(d, s\_{\text{sat}}) = \min\left(\frac{d}{s\_{\text{sat}}}, 1\right) \cdot 100
   \\]
   Here \\(d = \text{count} / \max(\text{SLOC}\_{\text{prod}}, 1)\\), saturating at
   \\(s\_{\text{sat}} = 0.08\\) (8 comment findings per 100 SLOC) for AI Hygiene and
   \\(s\_{\text{sat}} = 0.05\\) (5 weighted events per 100 SLOC) for Safety Escapes.
3. **Logarithmic count curve**, used in all four dimensions:
   \\[
   \text{countScore}(n, s) = 100 \cdot \frac{b}{1 + b}, \qquad b = \ln\left(1 + \frac{n}{s}\right)
   \\]
   Each extra issue raises the score, with diminishing increments as counts grow. Project audits use
   scales \\(s = 20\\) (eroded functions), \\(15\\) (clone groups), \\(25\\) (comment findings), and
   \\(15\\) (weighted safety escapes). Single-file audits use \\(s = 3\\) for every dimension so one
   messy file is judged on a file-sized scale.

### Dimension formulas

- **Complexity Erosion (45%).** Every production function \\(f\\) has a complexity mass:
  \\[
  \text{mass}(f) = \text{CC}(f) \cdot \sqrt{\text{SLOC}(f)}
  \\]
  Using \\(\text{CC} \cdot \sqrt{\text{SLOC}}\\) gives a 200-line function with \\(\text{CC} = 20\\)
  much more weight than a 16-line helper with \\(\text{CC} = 11\\), while the square root keeps a
  long linear function from drowning out real branching complexity. A function is *eroded* when
  \\(\text{CC}(f) > \text{maxCC}\\) (default \\(10\\)). Letting
  \\(r\_{\text{erosion}} = \sum\_{\text{eroded}} \text{mass}(f) \big/ \sum\_{\text{all}} \text{mass}(f)\\):
  \\[
  \text{CE} = \frac{\text{smooth}(r\_{\text{erosion}}, 0.20) + \text{countScore}(n\_{\text{eroded}}, 20)}{2}
  \\]
- **Duplication (25%).** Letting \\(r\_{\text{dup}} = \text{duplicated lines} / \max(\text{SLOC}\_{\text{prod}}, 1)\\):
  \\[
  \text{DUP} = \frac{\text{smooth}(r\_{\text{dup}}, 0.10) + \text{countScore}(n\_{\text{groups}}, 15)}{2}
  \\]
  If clone detection exhausts its token or match-work budget, \\(\text{DUP}\\) is set to \\(100.0\\)
  (`degraded: true`) so budget truncation can never disguise duplicated code as clean.
- **AI Hygiene (15%).** Letting \\(d\_{\text{comments}} = n\_{\text{comments}} / \max(\text{SLOC}\_{\text{prod}}, 1)\\):
  \\[
  \text{AI} = \frac{\text{linear}(d\_{\text{comments}}, 0.08) + \text{countScore}(n\_{\text{comments}}, 25)}{2}
  \\]
- **Safety Escapes (15%).** Swallowed errors carry twice the weight of an explicit suppression or
  escape hatch (\\(w\_{\text{esc}} = n\_{\text{escapes}} + 2 \cdot n\_{\text{swallowed}}\\)):
  \\[
  \text{SE} = \frac{\text{linear}\left(w\_{\text{esc}} / \max(\text{SLOC}\_{\text{prod}}, 1), 0.05\right) + \text{countScore}(w\_{\text{esc}}, 15)}{2}
  \\]

### Whole-number points (Largest Remainder apportionment)

Each dimension contributes \\(p\_i = w\_i \cdot \text{dimension}\_i\\). The overall index is
\\(\text{index} = \text{clamp}(\lfloor \sum\_i p\_i + 0.5 \rfloor, 0, 100)\\). To guarantee that
the four integer point values displayed in the CLI and dashboards **always add up to `index`**,
Hookah uses Hamilton (Largest Remainder) apportionment: each dimension first takes
\\(\lfloor p\_i \rfloor\\), and the remaining points go to the dimensions with the largest fractional
parts \\(p\_i - \lfloor p\_i \rfloor\\) (breaking exact ties alphabetically by dimension name).

### Worked example

Suppose a production codebase has `1,000` SLOC, total function mass `700` with `3` eroded functions
accounting for `210` mass (`erosion = 210 / 700 = 0.30`), `60` duplicated lines across `2` clone
groups, `4` slop comments, `2` escape hatches, and `1` swallowed error (`weighted_escapes = 2 + 2×1 = 4`):

| Dimension | Ratio / density sub-score | Count sub-score | Normalized | Exact pts | Remainder | Final pts |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Complexity Erosion (45%) | `smooth(0.30, 0.20) = 72.00` | `count(3, 20) = 12.26` | `42.13%` | `18.96` | `.96` (+1) | **19** |
| Duplication (25%) | `smooth(0.06, 0.10) = 41.25` | `count(2, 15) = 11.12` | `26.19%` | `6.55` | `.55` (+1) | **7** |
| AI Hygiene (15%) | `linear(0.004, 0.08) = 5.00` | `count(4, 25) = 12.92` | `8.96%` | `1.34` | `.34` | **1** |
| Safety Escapes (15%) | `linear(0.004, 0.05) = 8.00` | `count(4, 15) = 19.12` | `13.56%` | `2.03` | `.03` | **2** |
| **Total** | | | | **`28.88`** | 2 left | **29 / 100** |

The floor values sum to `18 + 6 + 1 + 2 = 27`, two short of `round_half_up(28.88) = 29`. Complexity
Erosion (`.96`) and Duplication (`.55`) hold the two largest remainders, so they receive `+1` each
and the displayed points sum cleanly to `19 + 7 + 1 + 2 = 29`.

### How clone detection works

Duplication detection finds **Type-2 clones**: structurally identical code blocks even when variable
names or literal values differ.

1. **Token normalization.** Identifiers and literals are mapped to placeholder token classes while
   keywords, operators, and punctuation stay distinct. Comments and whitespace are ignored.
2. **Per-language bucketing and boilerplate filtering.** Files are grouped by language family
   (TypeScript, JavaScript, TSX, and JSX share one family; Rust, Python, Java, PHP, and C/C++ are
   separate) so unrelated languages never produce cross-language matches. Static import prologues
   and highly periodic data tables are skipped so lookup tables and import headers do not inflate
   duplication.
3. **Rolling Rabin–Karp windowing.** Hookah hashes every contiguous window of `min_clone_tokens`
   tokens (default `100`) using polynomial rolling hashes, extends matching windows greedily to their
   maximal non-overlapping span, keeps matches spanning at least `min_clone_lines` (default `3`),
   and merges equivalent occurrences into clone groups.
4. **Production vs. test isolation.** Production files are matched against production files, and
   test files are matched separately, so repeated test fixtures never affect the production score.

Supported source languages are Rust, TypeScript, JavaScript, JSX, TSX, Python, Java, PHP, C, and
C++. For C and C++ (`.c`, `.h`, `.cc`, `.cpp`, `.cxx`, `.hh`, `.hpp`, `.hxx`, `.ipp`, `.tpp`,
`.inl`), the native scanner handles SLOC, `//` and `/* ... */` comments, line splicing, raw and
prefixed string literals, C++14 digit separators, preprocessor directives, and Type-2 token clones.
Function-level structural metrics (CC, nesting, parameter count, function size) are deferred until a
parser lands, so C/C++ files avoid heuristic mis-parses around templates, constructors, and `#ifdef`
blocks.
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

### Heuristics, known false positives, and tuning

Because the analyzer operates on tokens and lightweight structural parsing without type resolution or semantic analysis, several legitimate patterns can trigger warnings:

| Rule or threshold | Common false positive | Why it happens | Recommended tuning |
| --- | --- | --- | --- |
| `slop/complexity` (`max_cc`) | State-machine dispatchers, protocol parsers, exhaustive `match`/`switch` routers | Flat branch counts inflate cyclomatic complexity even when nesting stays shallow | Raise `max_cc` in `[slop.thresholds]` or split dispatch arms into cohesive handlers |
| `slop/duplication` (`min_clone_tokens`) | Repetitive mapping blocks, DTO/schema conversions, or boilerplate adapters with distinct identifiers | Type-2 normalization treats identifiers and literals as placeholders, so structurally similar blocks above 100 tokens match even after periodic table filtering | Raise `min_clone_tokens` / `min_clone_lines`, or switch `duplication = false` in `[slop.rules]` for generated-like adapter directories via `[project.slop]` |
| `slop/comment-over-explained` (`max_inline_comment_block`) | Educational, protocol-spec, or legal/math inline comment blocks exceeding 5 consecutive lines | The rule measures inline comment block length rather than prose quality | Raise `max_inline_comment_block` or move long explanations into doc comments / `docs/` |
| `slop/escape-hatch` | Platform-specific `#[allow(...)]` attributes, justified `unsafe` boundaries, or composition-root `unwrap()` calls | Pattern matching sees the suppression or unchecked call without full module context | Keep `mode = "warn"` during adoption, verify the exception is intentional, or set `escapes = false` only on directories where the pattern is unavoidable |
| `slop/swallowed-error` | Intentional best-effort cleanup (for example, ignoring an error when removing a temp file or closing a socket) | Empty `catch` blocks and discarded error results look identical syntactically to silent error hiding | Log or explicitly comment/handle the error when practical, or keep `mode = "warn"` until legacy cleanup sites are baselined |

Tuning workflow:

1. Start with `mode = "warn"` (the default) and `profile = "default"` (or `profile = "minimal"` on legacy repositories where comments and duplication create initial noise).
2. Inspect the current baseline with `hookah slop --changed --json` (or `hookah slop --json` for a full project scan) to see which rules fire most often.
3. Disable only the noisy rule families under `[slop.rules]` or raise targeted limits under `[slop.thresholds]` in `.hookah.toml` (or per-directory under `[project.slop]` in user config).
4. Move to `profile = "strict"` or `mode = "block"` only after existing debt is either cleaned up or covered by a session baseline.

Example configuration in `.hookah.toml`:

```toml
[slop]
mode = "warn"       # switch to "block" once baseline is clean
profile = "default" # "minimal" | "default" | "strict"

[slop.thresholds]
max_cc = 14
min_clone_tokens = 140
max_inline_comment_block = 8

[slop.rules]
complexity = true
duplication = true
comments = true
escapes = true
ui_a11y = false
```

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
| `external` | Optional array (omitted when no external analyzer ran) of side-by-side external analyzer reports with `engine`, `status`, `health_score`, `findings_count`, `findings`, and `detail` |

## External analyzers (pyscn and polyscan)

Hookah can run locally installed external sloppiness analyzers alongside the built-in Rust
analyzer without changing the built-in 0-100 Sloppiness Index or `scoring_version`:

- **`pyscn`** for Python projects (`pyscn analyze --json --output - <targets>`). Detected from
  the project virtual environment (`.venv/bin/pyscn`, `venv/bin/pyscn`, or `$UV_PROJECT_ENVIRONMENT`)
  and then `PATH`.
- **`polyscan`** for C++, Node (TypeScript/JavaScript), Rust, and Java projects
  (`polyscan analyze --format json [--config polyscan.toml] <targets>`). Detected from
  `node_modules/.bin/polyscan` (Node) and then `PATH`. When `polyscan.toml` is present without
  `.polyscan.toml`, Hookah forwards `--config polyscan.toml` so project thresholds apply. For C/C++
  projects, Hookah sends only upstream-supported C++ extensions (`.cpp`, `.cc`, `.cxx`, `.hpp`,
  `.hh`, `.hxx`, `.h`, `.ipp`, and `.inl`) and excludes `.c` and `.tpp`.

Hookah never installs `pyscn` or `polyscan`, and never invokes `uvx` or `npx` to download them.
By default, an external analyzer activates only when the project configures it (`.pyscn.toml`,
`pyscn.toml`, or `[tool.pyscn]` in `pyproject.toml` for `pyscn`; `polyscan.toml` or
`.polyscan.toml` for `polyscan`), or when `[slop.external].engines` explicitly requests it. If a
project configures or requests an engine whose binary is not installed, `hookah detect` and hook
notices report a missing-tool hint.

### Phase defaults, baseline filtering, and exit codes

- **Stop phase by default.** External analyzers run during the stop phase (`phase = "stop"`) so
  single-file edit hooks stay fast. Set `phase = "both"` under `[slop.external]` to run them on
  edited files as well.
- **Session baseline filtering.** Session baselines capture pre-existing `pyscn` and `polyscan`
  findings over the project so stop and edit checks report only new findings introduced by the
  change, in compact format such as
  `pkg/a.py:3: [slop] dispatch has high complexity (21) [pyscn/complexity]`.
- **Exit-code handling.** Exit `0` and exit `1` parse structured JSON findings (complexity, dead
  code, clones, circular dependencies, and architecture layer violations). Exit `2` (analysis
  error), non-0/1 exit codes, malformed JSON, and unparseable target summaries map to
  `CheckStatus::Error` (degraded, fail-open). Timeouts map to `CheckStatus::Timeout`.
- **Structured check output.** `hookah check --changed --json` emits distinct `checks` records
  for `hookah-slop` and each external engine (`pass`, `fail`, `skipped`, `timeout`, or `error`).
  `hookah slop [--changed] [--json]` keeps the built-in `v: 1` score unchanged and appends an
  optional `external` breakdown when an external engine runs.

See [configuration](../configuration.md#external-analyzers-slopexternal) to configure engines,
activation, and hook phases.
