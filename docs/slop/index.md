# Native sloppiness analysis

Hookah's Rust scanner reports structural hotspots, duplication, and review sites in Rust,
JavaScript and TypeScript, Python, Java, PHP, C# (`.cs`), Swift (`.swift`), and C/C++
(`.c`, `.h`, `.cc`, `.cpp`, `.cxx`, `.hh`, `.hpp`, `.hxx`, `.ipp`, `.tpp`, `.inl`).
Run `hookah slop` for an audit, or use `[slop]` to control its behavior in edit and stop hooks.

## Evidence Vector v2

The audit emits `v: 2`, `schema_version: "2.0.0-evidence"`, and `rule_version: "2.0.0"`.
The three families summarize the selected production files. Test files have their own rows, and
incomplete test evidence can still mark the report partial.

| Family | `extensive` fields | `context` fields |
| --- | --- | --- |
| `structural` | `cc_excess`, `nesting_excess`, `arity_excess`, `function_sloc_excess`, `file_sloc_excess`, `over_limit_entities`, `decision_load`, `decision_events` | `functions`, `files`, `sloc`, `cc_p50`, `cc_p90`, `cc_max`, `over_limit_fraction`, `excess_per_ksloc`, `metrics` (`cc`, `nesting`, `arity`, `function_sloc`, `file_sloc` populations), `decision_histogram` |
| `duplication` | `duplicated_lines`, `duplicated_tokens`, `exact_lines`, `exact_tokens`, `parameterized_lines`, `parameterized_tokens`, `clone_groups` | `eligible_lines`, `eligible_tokens`, `duplicated_fraction`, `clone_search_truncated` |
| `review` | `review_sites`, `handlers`, `placeholders`, `suppressions`, `comment_spans`, `suppression_affected_lines` | `sloc`, `sites_per_ksloc`, `advisory_comments`, `sites` (`handlers`, `placeholders`, `suppressions`, `comment_spans`, `comment_regions`, `omitted`) |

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
hookah slop --root samples/ecosystems/rust/slop/project src/calc.rs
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
  {"family":"structural","status":"complete","reasons":[],"extensive":{"cc_excess":0,"nesting_excess":0,"arity_excess":0,"function_sloc_excess":0,"file_sloc_excess":0,"over_limit_entities":0,"decision_load":0,"decision_events":0},"context":{"functions":1,"files":1,"sloc":3,"cc_p50":1,"cc_p90":1,"cc_max":1,"over_limit_fraction":0.0,"excess_per_ksloc":0.0,"metrics":{"cc":{"excess":0,"over_limit":0,"n":1,"p50":1,"p90":1,"max":1},"nesting":{"excess":0,"over_limit":0,"n":1,"p50":0,"p90":0,"max":0},"arity":{"excess":0,"over_limit":0,"n":1,"p50":0,"p90":0,"max":0},"function_sloc":{"excess":0,"over_limit":0,"n":1,"p50":3,"p90":3,"max":3},"file_sloc":{"excess":0,"over_limit":0,"n":1,"p50":3,"p90":3,"max":3}},"decision_histogram":[]},"summary":"0 excess across 0 entities"},
  {"family":"duplication","status":"complete","reasons":[],"extensive":{"duplicated_lines":0,"duplicated_tokens":0,"exact_lines":0,"exact_tokens":0,"parameterized_lines":0,"parameterized_tokens":0,"clone_groups":0},"context":{"eligible_lines":3,"eligible_tokens":22,"duplicated_fraction":0.0,"clone_search_truncated":false},"summary":"0 duplicated lines in 0 clone groups"},
  {"family":"review","status":"complete","reasons":[],"extensive":{"review_sites":0,"handlers":0,"placeholders":0,"suppressions":0,"comment_spans":0,"suppression_affected_lines":0},"context":{"sloc":3,"sites_per_ksloc":0.0,"advisory_comments":0,"sites":{"handlers":[],"placeholders":[],"suppressions":[],"comment_spans":[],"comment_regions":[],"omitted":0}},"summary":"0 review sites"}
]
```

| Top-level JSON field | Meaning |
| --- | --- |
| `v`, `schema_version`, `analyzer_version`, `rule_version` | Report envelope (`2`), evidence schema (`2.0.0-evidence`), analyzer (`0.9.0`), and rule (`2.0.0`) versions |
| `root`, `scope`, `changed_only` | Canonical audit root, scope (`project`, `changed`, or `path`), and whether `--changed` was used |
| `selection` | Selection metadata: `mode`, `selected_paths`, `peer_universe` (`"local"` or `"project"`), `total_files`, and `displayed_files` |
| `partial`, `reasons` | Incomplete evidence flag (across families, test files, and clone buckets) and deduplicated sorted explanation strings |
| `summary` | Role-separated `SlopSummary`: top-level `structural_excess`, `over_limit_entities`, `duplicated_lines`, `review_sites`, `findings_count` (mirroring `production`), plus `total_findings`, `measured_production_files`, `measured_test_files`, `production` and `test` role objects (`files`, `measured_files`, and the five counters), and `partial` |
| `buckets` | Per-`(role, language)` clone buckets with `role`, `language`, `status` (`complete`, `disabled`, `incomplete_peer`, `truncated`), `clone_search_truncated`, `truncation_reason`, `peers`, `unavailable_peers`, and `eligible_*`, `exact_*`, `parameterized_*`, `union_*` token and line counts |
| `families` | The three family entries in structural, duplication, review order; review `sites` caps each category at 256 items and reports any omitted count in `sites.omitted` |
| `files` | Rows with `path`, `is_test`, `language` (`string \| null`, `null` for unsupported files), `status`, `sloc`, `max_cc` (`number \| null`, `null` when a file has zero functions), `decision_load`, `structural_excess`, `duplicated_lines`, `review_sites`, and `findings` |
| `total_findings`, `findings_truncated`, `findings` | Uncapped finding count across both roles, whether display output was truncated by `--report-limit`, and the capped array of formatted finding lines (ending in `"+N more"` when truncated) |
| `external` | Optional reports with `engine`, `status`, `health_score`, `findings_count`, `findings`, and `detail` |

In `files`, `max_cc` is `null` for files with zero functions (such as empty or type-only files), and
`language` is `null` for unsupported files. Consumers render missing values as `N/A`.
For role-separated status display, a scope is clean only when `partial` is false,
`measured_production_files > 0`, all production counters are zero, and `total_findings == 0`.
Test-only scopes and unmeasured scopes are labeled separately rather than reported as clean
production evidence.

### Native scanner observations

- **Structure.** The scanner counts cyclomatic complexity (CC), nesting, parameters, function
  SLOC, and file SLOC. It also records a decision histogram `H[d, j]` by depth `d` and decision
  kind `j`. The depth-weighted load is `L = Σ(d,j) (1 + d) × H[d, j]`. The reported load sums
  complete profiles. Raw CC is measured separately.
- **Production placeholders.** The source scanner records Rust `todo!()` and
  `unimplemented!()` forms, Python functions whose sole body raises `NotImplementedError`,
  C# functions whose sole body throws `NotImplementedException`, and JavaScript/TypeScript,
  Java, PHP, or C/C++ functions whose sole body throws `UnsupportedOperationException`. In Swift,
  a body consisting only of a call such as `fatalError("TODO")` also counts as a placeholder.
  Test files contribute no placeholder sites.
- **Handlers.** The scanner records breadth (bare, broad, specific, unknown) and body shape
  (empty, explicit no-op, sole literal fallback, rethrow, log only, other, unknown).
  Only `catch` (including C++ `catch (...)`) and `except` handlers enter this matrix. A `finally`
  block, including an empty one, contributes no swallowed-handler site.
- **Suppressions.** The scanner records breadth (named, blanket, unknown) and scope
  (line, file, region, unknown). Examples include TypeScript and ESLint directives, Java
  `@SuppressWarnings`, C# `#pragma warning disable` and `SuppressMessage` attributes, and
  C/C++ `NOLINT`/`NOLINTNEXTLINE`/`NOLINTBEGIN` comments and
  `#pragma clang|GCC diagnostic ignored` directives, and SwiftLint suppression comments.
  Rust evidence records `#[allow(...)]` with
  region scope on identifiable items and unknown scope otherwise. It records `#![allow(...)]` with
  file or enclosing-brace scope. Rust escape advisories flag both attribute forms in production
  code regardless of lint name. An `unsafe` block or `.unwrap()` call alone does not trigger this
  rule.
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
limits, and posting lists are capped. Truncation records `status: "truncated"`,
`clone_search_truncated: true`, and `truncation_reason` on the affected entry in `buckets`
(for both production and test buckets), sets `clone_search_truncated` on the production
duplication family when a production bucket truncates, and marks the report `partial`.
Qualifying pairs already verified before a bucket hits a budget cap are retained as partial
coverage rather than discarded.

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

Hook comparison precedence distinguishes global checks from per-file checks:

1. `Off` (silent) and baseline availability (`Absent`, `InProgress`, or `Failed`).
2. `Schema` (envelope version, snapshot schema and rule version, and snapshot set disjointness)
   and global `Scope` (project population scope).
3. Per-file role `Scope`: any currently production file recorded under `test_files` in the
   baseline reports a per-file `Scope` diagnostic before `Policy` is checked, so a policy
   change does not mask a role-scope mismatch while independent valid files remain eligible.
4. Global `Policy` (rules and thresholds fingerprint) and population completeness (`Partial`
   when pre-edit coherence or manifest verification failed).
5. Per-file evidence checks (`Partial` before `Ambiguous`), then per-entity excess comparison
   for eligible entities.

Baseline records bind ownership to the canonical project root and exact session ID, using
case-independent `sha-<sha256>` filenames derived from the raw UTF-8 session ID bytes,
per-session lock files, and non-empty generation provenance on numeric `Ready` snapshots. At
session start, Hookah captures a claim-bound pre-edit content manifest (file membership,
lengths, and SHA-256 digests, verified across the capture window) and verifies analyzed bytes
against it during baseline computation. Without a pre-edit epoch (for example, a lazy first-edit
claim or unclaimed run), the baseline stores a counts-only `Ready` record with no slop snapshot
and structural gating reports `Absent` (exit 0). With a present pre-edit epoch whose capture or
content verification fails, the baseline stores an incomplete snapshot and structural gating
reports `Partial` (exit 0) instead of comparing against post-edit code. Failed or incomparable
comparisons are visible and leave the affected evidence out of the structural verdict. An
expired or publication-contended in-progress claim appears as `Failed` in the Rust store.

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
| `PATHS...` | Existing paths within the root. One file uses local analysis (`selection.peer_universe = "local"`). Directories or multiple paths select rows and findings from a project scan (`selection.peer_universe = "project"`), so clones may refer to peers outside the selection. |
| `--changed` | Report Git-changed files under the root, including staged, unstaged, and untracked files (`selection.peer_universe = "project"`). Conflicts with explicit paths. |
| `--base REF` | Compare the merge base of REF and HEAD with HEAD, using whole files touched by the diff. Conflicts with `--changed`, explicit paths, and `--fail-on-regression`. |
| `--include-uncommitted` | Use the working tree as the comparison target, including staged, unstaged, and untracked files. Requires `--base`. |
| `--json` | Emit a versioned report object on stdout |
| `--fail-on-regression` | Exit 1 for unwaived, verified structural regressions against the selected session baseline |
| `--session SESSION` | Select the project session baseline. Requires `--fail-on-regression`. With no session or no baseline, the comparison reports `Absent`. Explicit paths use a different population scope from a project baseline. |
| `--top N` | Cap file rows (`selection.displayed_files`, while `selection.total_files` keeps the full count). Defaults to 10 in text and unlimited in JSON. Rows sort lexicographically by descending `(structural_excess, duplicated_lines, review_sites, findings, sloc)`, then ascending `path`, presenting individual units without any composite sum. |
| `--include-tests` | Include test rows in text. Text also shows them if all selected files are tests. JSON includes them regardless of this flag. |
| `--report-limit N` | Cap finding lines per report, default 20 |

With no explicit paths, `--changed`, or `--base`, the audit scans the project. The audit runs even
when hook mode is `off`. It exits 0 on completion without a gate failure, 1 on a gate failure
or input error, and 2 on invalid arguments. Comparison diagnostics and gate failures go to
stderr. The audit reads session baselines without updating them or the latest hook status.

### Branch comparison

```sh
hookah slop --base origin/main
hookah slop --base release/0.9.0 --include-uncommitted --json
```

Both sides use native Evidence Vector v2 over the full touched source files with the current
root's slop configuration. Added files contribute to the target, deleted files to the merge
base, and Git-detected renames use the path from each side. Duplication peers are the touched
sources on that side. The touched-file counts include ordinary assets and Git submodule
links. Source rows cover recognized source paths. Evidence metrics count the files that
were successfully measured. Only regular, readable UTF-8 source snapshots up to 1,048,576
bytes per file can be measured. Unavailable source snapshots mark the relevant side partial.
Changed-line ranges are recorded for source paths only, whether tracked or untracked.
New readable sources contribute their full line ranges.

Branch JSON uses `v: 2`, `schema_version: "2.0.0-evidence"`, `scope: "branch"`, and the
canonical `root`. The `branch` object contains `requested_base`, `resolved_base`, `merge_base`,
`target` (`head` or `working_tree`), `include_uncommitted`, `before`, `after`, `touched_files`,
and `changed_lines`. Each side is a full evidence report with `selection.peer_universe` set to
`branch`, a total source-row `files_count`, and `top_files` containing the displayed rows.
The `touched_files` counts are before, after, shared (modified plus renamed), added,
modified, renamed, and deleted. `changed_lines` maps target-relative paths to pairs of 1-based
inclusive line numbers. Whole-file findings can occur outside those ranges.

In `hookah ui`, open **Branch diff** from Overview or choose **Slop** then **Branch**.
The dashboard tries the worktree's upstream, the remote default branch, and then local
`main` or `master`. It skips refs at the same commit as HEAD. You can compare against any
available base ref, including HEAD, and save an override per worktree. **Browse branches**
searches local and remote-tracking branches by any part of their names. **Reset** returns
to the detected base. Select **Include uncommitted changes** and **Compare** to inspect
the working tree. **On changed lines** and **All findings** filter the target findings
alongside the file, search, and category filters. The comparison highlights the direction
of the measured changes, with signed count changes and before/after rate charts.

The dashboard uses `GET /api/slop/branch?base=REF&include_uncommitted=false` for this
comparison. It accepts an optional `worktree` selector for a linked worktree and adds
`after_finding_details` to the CLI document, with the path, line, message, and rule for
each target finding. The branch picker reads `GET /api/slop/refs` for local and
remote-tracking branch names in the selected worktree.

### Migration from v1

`--max-score` exits 2 with the diagnostic
`hookah slop: --max-score was retired with the composite score in v2`.
The retired `slop.thresholds.max_index_delta` setting is ignored with a warning.
Legacy `v: 1` baseline records are incompatible. The status store retains its `v: 1` wrapper
and ignores the legacy score field, so the rest of a legacy status record can still be read.
During mixed-version rollout, the VS Code extension and Orca plugin can display data from an
older binary as a labeled v1 value. That fallback supplies no gate input.

## External analyzers

Configured, locally installed `pyscn` (Python) and `polyscan` (C++, Node, Rust, Java) can report
alongside native analysis. Their findings and optional health scores are reported separately.
They do not affect the Evidence Vector or the standalone structural regression gate. During
hooks, their findings have separate baseline filtering and check records. The default hook
phase for external analyzers is stop. For C/C++ projects, Hookah passes only upstream-supported
C++ extensions (`.cpp`, `.cc`, `.cxx`, `.hpp`, `.hh`, `.hxx`, `.h`, `.ipp`, and `.inl`) to
`polyscan` and excludes `.c` and `.tpp`.

See [external analyzer configuration](../configuration.md#external-analyzers-slopexternal).

## Verification

[Formal verification](verification.md) gives the proved properties, refuted hypotheses, and
Rust verification obligations. The models, proofs, and reproduction commands are in
[`formal/`](../../formal/).
