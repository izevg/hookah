# Deterministic quality gates for coding agents and CI

Teams often need two different verification postures from the same checks: fast, non-blocking guidance while an agent iterates locally, and strict, auditable merge enforcement in CI. Hookah separates those postures with `[policy]` modes (`assist` and `strict`), explicit waivers, and machine-readable JSON output.

For full configuration precedence and examples, see [Configuration](../configuration.md#the-policy-table-assist-and-strict-modes).

## Assist mode vs Strict mode

| Behavior | `assist` (default) | `strict` |
| --- | --- | --- |
| Budget skips (`HOOKAH_TEST_BUDGET`, `HOOKAH_MUTATION_MAX_FILES`, `HOOKAH_MUTATION_MAX_LINES`, including budget `0`) | Non-blocking notice; exit allowed | Fails closed unless waived (when enforced by `required_checks`) |
| Tool timeout or runtime error (`timeout` / `error`) | Fails open with warning | Fails closed unless waived (when enforced by `required_checks`) |
| Missing tool | Warning notice (`MissingTool`) and `skipped` record | Fails closed unless waived (when enforced by `required_checks`) |
| Manifestless supported source file | Ignored silently | Recorded as `skipped` and fails closed unless waived (when enforced) |
| Passing checks with zero new findings | `pass` | `pass` |
| Used for | Local edit and stop hooks while iterating | CI merge gates and high-assurance branches |

How `required_checks` scopes `strict` mode:

- When `required_checks` is empty (`[]`, default), every incomplete check (`skipped`, `timeout`, `error`) fails closed unless it has a matching waiver.
- When `required_checks` is non-empty, `strict` mode enforces only the listed check kinds. Unlisted incomplete checks are still reported in `checks` without failing closed, and every listed kind applicable to the active phase must pass or have a valid waiver (absent ones get a `skipped` record).

Invalid waiver entries (missing `check`, unknown check kind, or empty `reason`) emit a warning and are ignored without dropping the rest of `[policy]`.

## Configuring `[policy]`

Add `[policy]` to `.hookah.toml` (shared with the team), `.hookah.local.toml` (personal override), or `[project.policy]` in user config (`~/.config/hookah/config.toml` on Unix, `%APPDATA%\hookah\config.toml` on Windows):

```toml
[policy]
mode = "assist" # "assist" (default) | "strict"
required_checks = ["lint", "typecheck", "test"]

[[policy.waivers]]
check = "mutation"
reason = "Large refactor covered in nightly CI"
```

Precedence from lowest to highest:

1. Built-in default (`mode = "assist"`)
2. Global user `[policy]`
3. `<project root>/.hookah.toml`
4. `<project root>/.hookah.local.toml`
5. Matching `[[project]]` sections in user config (in file order)
6. `HOOKAH_POLICY_MODE` environment variable (`assist` or `strict`)
7. CLI flags (`--strict` or `--assist`)

## Running a CI gate with Codex, Claude Code, or other harnesses

Use `hookah check --changed --strict --json` in CI (and optionally at the end of an automated coding task) regardless of which agent harness edited the files.

`hookah check --changed` compares the working tree (staged, unstaged, and untracked files) against `HEAD`. On a clean PR checkout in CI, `HEAD` already contains the PR's commits, so running bare `hookah check --changed --strict --json` sees zero changed files (`scope: []`, `checks: []`). Fetch full history (`fetch-depth: 0`) or the base branch first, then reset `HEAD` softly onto the merge base:

```sh
# In CI on a clean PR checkout (never on a branch you push back):
# expose all PR changes relative to the merge base before running --changed
git reset --soft "$(git merge-base HEAD "origin/${GITHUB_BASE_REF:-main}")"
hookah check --changed --strict --json
```

`git reset --soft` moves only `HEAD` to the merge base, which stages the PR diff without touching working-tree files or pulling in unrelated commits from `main`.

Why this matters across harnesses:

- **Claude Code and Codex CLI** can hard-block turn completion on the first failing stop check, but still enforce loop prevention on the second attempt (`stop_hook_active == true`) so they cannot block indefinitely.
- **Cursor, Antigravity CLI, opencode, Hermes Agent, and Pi** continue via follow-up prompts or injected messages; Pi print/JSON modes exit before continuation starts.
- **OpenClaw** queues stop feedback for the next turn.
- **Kimi Code** disables the stop phase because upstream has no loop guard.

Running `hookah check --changed --strict --json` in CI (after the soft reset above on a clean PR checkout) provides one consistent merge gate independent of harness behavior. See the [Harness compatibility matrix](../harnesses/matrix.md).

## Explicit check statuses

Every check recorded in `hookah check --json` reports one of five distinct statuses:

- `pass`: executed and produced no blocking findings.
- `fail`: executed and produced blocking findings.
- `skipped`: recorded when a check could not or did not run due to a budget limit (`HOOKAH_TEST_BUDGET`, `HOOKAH_MUTATION_MAX_FILES`, `HOOKAH_MUTATION_MAX_LINES`), a budget set to `0`, a missing tool, a manifestless supported source file under `strict`, or an absent entry in `required_checks` under `strict` mode.
- `timeout`: exceeded its command timeout and was terminated.
- `error`: failed to start or exited without a parseable report.

Ordinary non-applicable checks (for example, mutation testing when no test file changed, or tests when no related test matches) are omitted from `checks` unless explicitly listed in `required_checks` under `strict` mode.

In CI checks, never treat `skipped`, `timeout`, or `error` as equivalent to `pass`. Review waived checks explicitly via `[[policy.waivers]]`, keeping a concrete `reason` in version control.

## Native sloppiness gate

Use `hookah slop --changed --json` to collect the v2 Evidence Vector in CI, including
role-separated `summary`, `selection` (`peer_universe`), per-`(role, language)` clone `buckets`,
`total_findings`, `findings_truncated`, and nullable `max_cc` and `language` file fields. Add
the standalone structural gate when a verified pre-edit baseline exists for the same canonical
root and session. For a baseline captured under session ID `review`, run
`hookah slop --changed --json --fail-on-regression --session review`.

The gate fails only when an unwaived, comparable production function or file gains structural
excess relative to a session-owned, disjoint snapshot whose analyzed bytes matched its
claim-bound pre-edit manifest. Display rates, clone counts, and review sites cannot trigger it.
An absent, unverified (`Partial`), cross-session, role-mismatched (`Scope`), or incompatible
(`Schema` or `Policy`) baseline produces a diagnostic and leaves the gate open rather than
issuing a false block. See [Sloppiness analysis](../slop/index.md#standalone-regression-gating)
for the gate and [Formal verification](../slop/verification.md) for its checked properties and
bounds.

## Limitations

- `strict` policy governs Hookah's evaluation and exit verdict; it cannot add hard-blocking hooks to a harness whose API does not support them.
- Hookah never runs full suites, integration tests, or E2E suites in hook mode. Run those jobs explicitly in CI next to `hookah check --changed --strict --json`.
- Waivers silence a policy failure for a named check kind; they do not fix the underlying defect or replace human review.
