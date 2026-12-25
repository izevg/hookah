# Deterministic quality gates for coding agents and CI

Teams often need two different verification postures from the same checks: fast, non-blocking guidance while an agent iterates locally, and strict, auditable merge enforcement in CI. Hookah separates those postures with `[policy]` modes (`assist` and `strict`), explicit waivers, and machine-readable JSON output.

For full configuration precedence and examples, see [Configuration](../configuration.md#the-policy-table-assist-and-strict-modes).

## Assist mode vs Strict mode

| Behavior | `assist` (default) | `strict` |
| --- | --- | --- |
| Budget skips (`HOOKAH_TEST_BUDGET`, mutation limits) | Non-blocking notice; exit allowed | Non-passing unless waived |
| Tool timeout or runtime error (`timeout` / `error`) | Fails open with warning | Non-passing unless waived |
| Missing tool listed in `required_checks` | Warning notice (`MissingTool`) | Non-passing unless waived |
| Passing checks with zero new findings | `pass` | `pass` |
| Used for | Local edit and stop hooks while iterating | CI merge gates and high-assurance branches |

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

Use `hookah check --changed --strict --json` in CI (and optionally at the end of an automated coding task) regardless of which agent harness edited the files:

```sh
hookah check --changed --strict --json
```

Why this matters across harnesses:

- **Claude Code and Codex CLI** can hard-block turn completion on the first failing stop check, but still enforce loop prevention on the second attempt (`stop_hook_active == true`) so they cannot block indefinitely.
- **Cursor, Antigravity CLI, opencode, Hermes Agent, and Pi** continue via follow-up prompts or injected messages; Pi print/JSON modes exit before continuation starts.
- **OpenClaw** queues stop feedback for the next turn.
- **Kimi Code** disables the stop phase because upstream has no loop guard.

Running `hookah check --changed --strict --json` in CI provides one consistent merge gate independent of harness behavior. See the [Harness compatibility matrix](../harnesses/matrix.md).

## Explicit check statuses

Every check in `hookah check --json` reports one of five distinct statuses:

- `pass`: executed and produced no blocking findings.
- `fail`: executed and produced blocking findings.
- `skipped`: did not execute (for example, no related tests, no changed test for mutation, or over a configured budget).
- `timeout`: exceeded its command timeout and was terminated.
- `error`: failed to start or exited without a parseable report.

In CI checks, never treat `skipped`, `timeout`, or `error` as equivalent to `pass`. Review waived checks explicitly via `[[policy.waivers]]`, keeping a concrete `reason` in version control.

## Native sloppiness gate

You can pair `hookah check` with an explicit sloppiness audit in CI:

```sh
hookah slop --changed --json --max-score 30
```

See [Sloppiness analysis](../slop/index.md#cli-reference) for `--fail-on-regression`, exit codes, and JSON v1 fields.

## Limitations

- `strict` policy governs Hookah's evaluation and exit verdict; it cannot add hard-blocking hooks to a harness whose API does not support them.
- Hookah never runs full suites, integration tests, or E2E suites in hook mode. Run those jobs explicitly in CI next to `hookah check --changed --strict --json`.
- Waivers silence a policy failure for a named check kind; they do not fix the underlying defect or replace human review.
