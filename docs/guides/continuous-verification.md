# Continuous verification for AI coding agents

Continuous verification runs your project's own deterministic checks inside the coding agent's execution loop instead of waiting for pull request CI or manual review. Across Rust, Node (TypeScript/JavaScript), Python, Java, PHP, and C/C++, Hookah splits work across two phases, tracks a session baseline so pre-existing debt stays quiet, and separates fast assistive hooks from strict CI gates.

For architectural internals, see [Architecture](../architecture.md). For per-harness blocking behavior, see the [Harness compatibility matrix](../harnesses/matrix.md).

## Edit phase vs stop phase

| Phase | Trigger | Checks run | Scope | Target budget |
| --- | --- | --- | --- | --- |
| `edit` | After a file write or edit tool call | Format, lint, typecheck, architecture, native sloppiness | The edited file (plus direct workspace/reactor dependents where supported) | About 1 to 3 s |
| `stop` | When the agent attempts to finish a turn | Lint, typecheck, architecture, unused code, related light tests, mutation testing, native sloppiness | All changed files in the session | Bounded by timeouts and budgets |

Format never runs at `stop`. Running static checks again at `stop` catches changes made outside edit hooks (for example, through a shell command after a [shell guard](../shell-guard/index.md) advisory).

If a formatter rewrites the file during `edit`, Hookah includes a notice telling the agent to re-read the file before its next edit.

## Session baselines

At session start (`SessionStart`, `session.created`, or `on_session_start`), Hookah records a
claim-bound pre-edit content manifest (eligible file membership, byte lengths, and SHA-256
digests, verified for capture-window coherence) and spawns a detached baseline job bound to the
canonical project root and session ID. It records multiset fingerprints of pre-existing static
findings (`kind | path | rule | normalized message`) and, when the analyzed bytes match the
pre-edit manifest, a complete v2 `SlopSnapshot`. For harnesses without a start event, the first
edit starts a static baseline lazily without a pre-edit epoch, storing a counts-only `Ready`
record with no slop snapshot so structural comparison abstains as `Absent` (exit 0). When a
pre-edit epoch is present but manifest capture exceeds its bounds, fails capture-window
coherence, or files change before analysis completes, Hookah records an incomplete snapshot so
structural comparison visibly abstains as `Partial` (exit 0) instead of treating post-edit code
as pre-edit evidence.

With a ready baseline:

- Only new static findings introduced during the session are reported, in any file and of any severity.
- Unrelated edits that shift line numbers do not turn old findings into new failures.
- When no baseline is ready (missing, in progress, or failed), Hookah falls back to reporting errors anywhere and warnings on changed lines only.
- Test and mutation findings are never baseline-filtered because their selection is already scoped to changed code and related tests.

The native [Evidence Vector v2](../slop/index.md#evidence-vector-v2) describes structural
excess, duplication, and review sites. A structural regression requires excess to grow for
the same unique function or file. New entities start at zero excess, and unrelated repairs
give no credit. If the snapshot or an entity is incomparable, Hookah reports the reason and
skips that comparison. [Formal verification](../slop/verification.md) documents the gate and
session protocol properties checked in the models.

## Assist vs Strict policies

Hookah supports two policy modes under `[policy]` in `.hookah.toml` (see [Configuration](../configuration.md#the-policy-table-assist-and-strict-modes)):

- **`assist` (default):** Runs light checks only. Checks that exceed budgets (`HOOKAH_TEST_BUDGET`, `HOOKAH_MUTATION_MAX_FILES`, `HOOKAH_MUTATION_MAX_LINES`, `HOOKAH_DOWNSTREAM_BUDGET`) are skipped with a non-blocking notice. Runtime failures and timeouts degrade and fail open.
- **`strict`:** Enforces `required_checks` and treats unwaived budget skips, timeouts, and errors as non-passing outcomes in the verification report. Use `strict` for CI merge gates or repositories that want explicit accountability for skipped checks.

```sh
# Fast manual edit-phase check on one file
hookah check src/lib.rs

# Stop-phase check over local uncommitted git changes with machine-readable evidence
hookah check --changed --strict --json
```

Because `hookah check --changed` inspects the working tree (staged, unstaged, and untracked files) against `HEAD`, a clean PR checkout in CI already has the PR's commits in `HEAD` and reports zero changed files (`scope: []`, `checks: []`). In CI, fetch full history (`fetch-depth: 0`) or the base branch first, then stage the PR diff onto the merge base:

```sh
# In CI on a clean PR checkout (never on a branch you push back):
# expose all PR changes relative to the merge base before running --changed
git reset --soft "$(git merge-base HEAD "origin/${GITHUB_BASE_REF:-main}")"
hookah check --changed --strict --json
```

`git reset --soft` moves only `HEAD` to the merge base, staging the PR diff without touching tracked files or unrelated commits on `main`.

## Machine-readable evidence (`--json`)

When invoked with `--json`, `hookah check` distinguishes five explicit check statuses so CI scripts and audit tools never confuse a skipped or timed-out check with a passing one:

| Status | Meaning |
| --- | --- |
| `pass` | The check ran and reported no blocking findings |
| `fail` | The check ran and reported one or more blocking findings |
| `skipped` | The check did not run due to a budget limit, budget `0`, a missing tool, a manifestless supported source file under `strict`, or an absent `required_checks` entry under `strict` |
| `timeout` | The check exceeded its configured timeout and its process tree was terminated |
| `error` | The tool failed to start, exited without a readable report, or could not complete |

Ordinary non-applicable checks (for example, mutation testing when no test file changed, or tests when no related test matches) are omitted from `checks` unless explicitly listed in `required_checks` under `strict` mode.

## When to rely on CI

Hookah hooks shorten feedback loops inside a session, but they do not replace CI. Always run full test suites, integration/E2E suites, database-backed tests, and security scanning in CI:

- Default hook mode intentionally skips integration, E2E, browser (except Storybook via the Vitest addon), benchmark, and full-suite runs.
- Harnesses differ in stop-blocking strength (for example, Kimi Code has no stop phase).
- Hookah checks code quality and architecture, not sandboxing, credential isolation, or adversarial containment.

## Source references

- Request flow and phases: [`docs/architecture.md`](../architecture.md#request-flow)
- Benchmark measurements and scope limits: [`docs/benchmarks/index.md`](../benchmarks/index.md)
- Harness event handling: [`crates/harness/src/protocol.rs`](../../crates/harness/src/protocol.rs)
