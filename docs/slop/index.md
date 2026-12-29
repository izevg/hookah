# Native sloppiness analysis

Hookah's Rust scanner reports structural hotspots, duplication, and review sites in Rust,
JavaScript and TypeScript, Python, Java, and PHP. Run `hookah slop` for an audit, or use
`[slop]` to control its behavior in edit and stop hooks.

## Evidence Vector v2

The audit emits `v: 2`, `schema_version: "2.0.0-evidence"`, and `rule_version: "2.0.0"`.
The three families summarize the selected production files. Test files have their own rows, and
incomplete test evidence can still mark the report partial.

| Family | `extensive` fields | `context` fields |
| --- | --- | --- |
| `structural` | `cc_excess`, `nesting_excess`, `arity_excess`, `function_sloc_excess`, `file_sloc_excess`, `over_limit_entities`, `decision_load` | `functions`, `files`, `sloc`, `cc_p50`, `cc_p90`, `cc_max`, `over_limit_fraction`, `excess_per_ksloc` |
| `duplication` | `duplicated_lines`, `duplicated_tokens`, `exact_lines`, `parameterized_lines`, `clone_groups` | `eligible_lines`, `eligible_tokens`, `duplicated_fraction`, `clone_search_truncated` |
| `review` | `review_sites`, `handlers`, `placeholders`, `suppressions`, `comment_spans` | `sloc`, `sites_per_ksloc`, `advisory_comments` |

Extensive measurements are absolute counts or loads. Only per-entity structural excess feeds
the native regression gate. Decision load, duplication, and review counts are for inspection.
Intensive context rates describe the measured population and never affect the verdict. JSON
uses fractions from 0 to 1 and `null` when a denominator is zero. Text renders the duplication
fraction as a percentage and missing rates as `N/A`.

Each family also has `family`, `status`, `reasons`, and a text `summary`. Family statuses are
`complete`, `empty`, `disabled`, `unsupported`, `incomplete`, and `unavailable`. The last two
mark the evidence partial.

For example, run this from the Hookah repository root.

```sh
hookah slop --root samples/rust/slop/project src/calc.rs
```

```text
Slop evidence (path)
  Structural [complete] 0 excess across 0 entities, 0.0 excess/kSLOC
  Duplication [complete] 0 duplicated lines in 0 clone groups, 0.0% of eligible lines
  Review [complete] 0 review sites, 0.0 sites/kSLOC

Top files
  src/calc.rs [complete] 0 excess, 0 duplicate lines, 0 review sites, 0 findings
```

The same audit with `--json` emits one object. Its `families` array is shown below.

```json
[
  {"family":"structural","status":"complete","reasons":[],"extensive":{"cc_excess":0,"nesting_excess":0,"arity_excess":0,"function_sloc_excess":0,"file_sloc_excess":0,"over_limit_entities":0,"decision_load":0},"context":{"functions":1,"files":1,"sloc":3,"cc_p50":1,"cc_p90":1,"cc_max":1,"over_limit_fraction":0.0,"excess_per_ksloc":0.0},"summary":"0 excess across 0 entities"},
  {"family":"duplication","status":"complete","reasons":[],"extensive":{"duplicated_lines":0,"duplicated_tokens":0,"exact_lines":0,"parameterized_lines":0,"clone_groups":0},"context":{"eligible_lines":3,"eligible_tokens":22,"duplicated_fraction":0.0,"clone_search_truncated":false},"summary":"0 duplicated lines in 0 clone groups"},
  {"family":"review","status":"complete","reasons":[],"extensive":{"review_sites":0,"handlers":0,"placeholders":0,"suppressions":0,"comment_spans":0},"context":{"sloc":3,"sites_per_ksloc":0.0,"advisory_comments":0},"summary":"0 review sites"}
]
```

| Top-level JSON field | Meaning |
| --- | --- |
| `v`, `schema_version`, `analyzer_version`, `rule_version` | Report envelope, evidence schema, analyzer (`0.9.0`), and rule versions |
| `root`, `scope`, `changed_only` | Canonical audit root, scope (`project`, `changed`, or `path`), and whether `--changed` was used |
| `partial`, `reasons` | Incomplete evidence flag and deduplicated explanation strings |
| `summary` | `structural_excess`, `over_limit_entities`, `duplicated_lines`, `review_sites`, `findings_count`, and `partial` |
| `families` | The three family entries in structural, duplication, review order |
| `files` | Rows with `path`, `is_test`, `language`, `status`, `sloc`, `max_cc`, `decision_load`, `structural_excess`, `duplicated_lines`, `review_sites`, and `findings` |
| `findings` | Capped array of formatted finding lines |
| `external` | Optional reports with `engine`, `status`, `health_score`, `findings_count`, `findings`, and `detail` |

### Native scanner observations

- **Structure.** The scanner counts cyclomatic complexity (CC), nesting, parameters, function
  SLOC, and file SLOC. It also records a decision histogram `H[d, j]` by depth `d` and decision
  kind `j`. The depth-weighted load is `L = Σ(d,j) (1 + d) × H[d, j]`. The reported load sums
  complete profiles. Raw CC is measured separately.
- **Production placeholders.** The source scanner records Rust `todo!()` and
  `unimplemented!()` forms, Python functions whose sole body raises `NotImplementedError`,
  and JavaScript/TypeScript, Java, or PHP functions whose sole body throws a new
  `UnsupportedOperationException`. Test files contribute no placeholder sites.
- **Handlers.** The scanner records breadth (bare, broad, specific, unknown) and body shape
  (empty, explicit no-op, sole literal fallback, rethrow, log only, other, unknown).
  Only `catch` and `except` handlers enter this matrix. A `finally` block, including an empty
  one, contributes no swallowed-handler site.
- **Suppressions.** The scanner records breadth (named, blanket, unknown) and scope
  (line, file, region, unknown). Examples include TypeScript and ESLint directives and Java
  `@SuppressWarnings`. Rust evidence records `#[allow(...)]` with region scope on identifiable
  items and unknown scope otherwise. It records `#![allow(...)]` with file or enclosing-brace
  scope. Rust escape advisories flag both attribute forms in production code regardless of
  lint name. An `unsafe` block or `.unwrap()` call alone does not trigger this rule.
- **Comments.** Prose indicators such as banners, narration, and vague TODOs are advisory
  only. Multiple tags on the same byte span count once in `comment_spans`. Density and long
  comment blocks are tracked as regions. `advisory_comments` counts advisory spans and regions.
  `review_sites` counts handlers, placeholders, and suppressions only.

### Clone matching and coverage

The engine uses Baker's `prev()` encoding. Fixed symbols (including literals) and
identifier distances have disjoint tags. The first occurrence of an identifier in a window
has distance zero. Later occurrences encode the distance to the previous occurrence, preserving
identifier equality under a consistent renaming.

The rolling hash selects candidates. The engine verifies exact `prev()` tags, extends matches
within token segments and same-file nonoverlap bounds, and uses the full extended window to test
left extension. It classifies equal original tokens as exact matches and verified renamings as
parameterized matches. Verified periodic pairs have an internal `periodic` tag and still
contribute coverage.

Coverage is computed before presentation pruning. For each file the engine unions half-open token
and line intervals from both members of qualifying pairs, and intersects line coverage with
eligible code lines. The union counts overlapping coverage once. Exact and parameterized line
counts can overlap with each other. Display groups are capped at 128 per bucket and exclude
periodic pairs from group construction.

Searches are isolated by language and source or test role. The engine processes source buckets
first and orders each bucket deterministically. Token and match-work limits share a project
budget. Candidate pairs, extension steps, and accounted memory have both bucket and project
limits, and posting lists are capped. Truncation sets `clone_search_truncated` on the affected
evidence and supplies a reason. Coverage already computed before display truncation can still
be reported.

## Standalone regression gating

For each eligible structural metric with threshold `t`, Hookah computes
`e_t(x) = max(0, x - t)`. It reports a regression only if this entity's excess grew.
Functions are compared by unique `(file, name)` and file size by path. A new entity starts
with zero baseline excess. Deleting or repairing an entity gives no credit to any other entity.

At a CC limit of 10, with other metrics unchanged or within limits:

| Change | Result |
| --- | --- |
| `22 -> 10, 10, 10` | Pass. The original function improves and the helpers have zero excess. |
| `22 -> 10, 12, 12` | Block in block mode. Each new helper has two excess points. |
| An unrelated function is repaired while a new function has CC 12 | Block in block mode. The new function has two excess points. |

Repeated and anonymous function names yield an `Ambiguous` diagnostic for the file. The affected
keys abstain and other comparable keys and file size can still be checked.

Hook comparison precedence is `Off` (silent), then baseline availability (`Absent`,
`InProgress`, or `Failed`), then `Schema`, `Scope`, `Policy`, and evidence checks
(`Partial` before `Ambiguous`), then comparison of eligible entities. The baseline store
rejects an incompatible envelope or snapshot as `Schema`. The domain also checks snapshot
schema and rule versions, production scope, and the rules and thresholds used to capture it.
Failed comparisons are visible and leave the affected evidence out of the structural verdict.
An expired in-progress claim appears as `Failed` in the Rust store.

In hooks, verified structural regressions are advisory in `warn` mode and can block in
`block` mode or under strict policy. Finding waivers can suppress them. Native duplication
and review observations remain advisory in either mode. The audit command can request the
structural gate explicitly with `--fail-on-regression`.

## Rules and default thresholds

| `[slop.thresholds]` key | Default | Strict profile | Applies to |
| --- | ---: | ---: | --- |
| `max_cc` | 10 | 8 | Function CC |
| `max_nesting` | 4 | 3 | Function nesting depth |
| `max_params` | 6 | 5 | Function parameter count |
| `max_function_sloc` | 80 | 60 | Function source lines |
| `max_file_sloc` | 400 | 300 | File source lines |
| `min_clone_tokens` | 100 | 100 | Tokens per clone member |
| `min_clone_lines` | 3 | 3 | Eligible code lines per clone member |
| `max_tokens_budget` | 2,000,000 | 2,000,000 | Project clone token budget |
| `max_match_work_budget` | 100,000,000 | 100,000,000 | Project clone work budget |
| `max_inline_comment_block` | 5 | 5 | Inline comment block length |
| `max_comment_ratio_pct` | 40 | 40 | Function comment density indicator |

The default profile enables `complexity`, `duplication`, `comments`, and `escapes`.
`minimal` disables `comments` and `duplication`. `strict` tightens the five structural
thresholds. `ui_a11y` is opt-in and enables UI feedback for its supported templates and JSX.
See [configuration](../configuration.md#the-slop-table-for-native-analysis) for precedence
and overrides.

## CLI reference

| Option | Behavior |
| --- | --- |
| `--root DIR` | Audit root, defaulting to the current directory |
| `PATHS...` | Existing paths within the root. One file uses local analysis. Directories or multiple paths select rows and findings from a project scan, so clones may refer to peers outside the selection. |
| `--changed` | Report Git-changed files under the root, including staged, unstaged, and untracked files. Conflicts with explicit paths. |
| `--json` | Emit a versioned report object on stdout |
| `--fail-on-regression` | Exit 1 for unwaived, verified structural regressions against the selected session baseline |
| `--session SESSION` | Select the project session baseline. Requires `--fail-on-regression`. With no session or no baseline, the comparison reports `Absent`. Explicit paths use a different population scope from a project baseline. |
| `--top N` | Cap file rows. Defaults to 10 in text and unlimited in JSON. Rows sort by descending sum of structural excess, duplicate lines, and review sites, then descending findings and SLOC, then path. |
| `--include-tests` | Include test rows in text. Text also shows them if all selected files are tests. JSON includes them regardless of this flag. |
| `--report-limit N` | Cap finding lines per report, default 20 |

With no explicit paths and no `--changed`, the audit scans the project. The audit runs even
when hook mode is `off`. It exits 0 on completion without a gate failure, 1 on a gate failure
or input error, and 2 on invalid arguments. Comparison diagnostics and gate failures go to
stderr. The audit reads session baselines without updating them or the latest hook status.

### Migration from v1

`--max-score` exits 2 with the diagnostic
`hookah slop: --max-score was retired with the composite score in v2`.
The retired `slop.thresholds.max_index_delta` setting is ignored with a warning.
Legacy `v: 1` baseline records are incompatible. The status store retains its `v: 1` wrapper
and ignores the legacy score field, so the rest of a legacy status record can still be read.
During mixed-version rollout, the VS Code extension and Orca plugin can display data from an
older binary as a labeled v1 value. That fallback supplies no gate input.

## External analyzers

Configured, locally installed `pyscn` (Python) and `polyscan` (Node, Rust, Java) can report
alongside native analysis. Their findings and optional health scores are reported separately.
They do not affect the Evidence Vector or the standalone structural regression gate. During
hooks, their findings have separate baseline filtering and check records. The default hook
phase for external analyzers is stop.

See [external analyzer configuration](../configuration.md#external-analyzers-slopexternal).

## Verification

[Formal verification](verification.md) gives the proved properties, refuted hypotheses, and
Rust verification obligations. The models, proofs, and reproduction commands are in
[`formal/`](../../formal/).
