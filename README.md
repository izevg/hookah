<div align="center">

<img src="docs/assets/logo.svg" width="180" alt="hookah logo: a caterpillar smoking a hookah on a mushroom">

# hookah

**Project checks in coding agent hooks.**

Hookah is a single-binary CLI that runs your project's configured checks when a coding agent
edits a file or tries to finish a turn. It returns a compact report through the agent's harness.

[![CI](https://github.com/izevg/hookah/actions/workflows/ci.yml/badge.svg)](https://github.com/izevg/hookah/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/izevg/hookah?include_prereleases&sort=semver)](https://github.com/izevg/hookah/releases)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Rust edition 2024](https://img.shields.io/badge/rust-edition%202024-orange.svg)](Cargo.toml)
![Platforms](https://img.shields.io/badge/platforms-Linux%20%C2%B7%20macOS%20%C2%B7%20Windows-lightgrey.svg)
[![Mutation testing](https://img.shields.io/badge/mutation-testing-blue.svg)](docs/mutation.md)

</div>

[Documentation](https://izevg.github.io/hookah/) · [Русский обзор](docs/ru/overview.md)

> **AI agents:** to install and configure hookah, follow
> <https://izevg.github.io/hookah/setup/agents.html> (raw markdown:
> <https://izevg.github.io/hookah/setup/agents.md>, index for agents:
> <https://izevg.github.io/hookah/llms.txt>). If the user says "pack me a hookah", that means
> install and configure hookah; "put out my hookah" means uninstall it
> ([uninstall guide](docs/setup/uninstall.md)).

> **Status:** works for Rust, Node (TypeScript/JavaScript), Python, Java (Maven and Gradle), and PHP
> projects, with the Claude
> Code, Codex, Cursor, Qoder, ZCode, Kimi, Antigravity CLI, opencode, Pi, OpenClaw, and Hermes Agent
> (`hookah check`, `hookah detect`, `hookah slop`, `hookah ui`, `hookah hook <harness>`, `hookah plugin <harness>`, `hookah
> setup`), including native [sloppiness analysis](docs/slop/index.md),
> [shell-bypass guard](docs/shell-guard/index.md) (`[shell_guard]`), mutation testing at stop, [benchmarks](docs/benchmarks/index.md),
> [Orca](docs/setup/plugins/orca.md) (`hookah plugin orca`, `hookah status`),
> [T3 Code](docs/setup/plugins/t3code.md) (`hookah ui --install-t3`), and
> [VS Code & Cursor](docs/setup/editors/vscode.md) (`hookah ui --install-vscode`, `hookah ui --install-cursor`).
> End-to-end [samples](samples/README.md) cover the behavior. Prebuilt binaries and the install
> scripts ship with each [release](https://github.com/izevg/hookah/releases). This repository runs `hookah` on itself; see
> [Claude Code setup](docs/setup/hooks/cli/claude-code.md#dogfooding).

## Why

A file edit can introduce a new lint warning, break a call site, or leave a weak test. Hookah
runs configured checks from the agent's hooks and can return findings while the agent is still
working. The [visual overview](https://izevg.github.io/hookah/#why) shows where the checks fit.

<!-- hookah:include workflow -->

An edit that breaks a call site can produce this report.

```text
hookah: 1 problem. Fix before continuing.
src/lib.rs:28:5: cannot find function `sum_all` in this scope [E0425]
```

At stop, mutation testing can show a change that the tests did not detect.

```text
hookah: 9 problems. Fix before finishing.
src/lib.rs:17: [mutation] mutant survived: replace < with <= in clamp
src/lib.rs:17: [mutation] mutant survived: replace clamp -> i64 with 0
src/lib.rs:19: [mutation] mutant survived: replace > with < in clamp
...
```

The harness sends a compact report. The agent can use it to make another edit.

## Benchmarks

Measured sequentially on an **Apple M1 Pro** (10 cores, 16 GB RAM, macOS 26.5.2, zero Docker
containers running, default tool concurrency) across **1.06 million SLOC** in four real
codebases (three anonymized enterprise codebases + `hookah` itself):

| Codebase | Scale (SLOC / Files) | Edit (`hookah` vs Naive Lint+Fmt) | Stop (`hookah --changed` vs Full Suite) | `hookah slop` (1 File / Full Repo) |
| --- | --- | --- | --- | --- |
| **Monorepo A** (Python 3.14 12-pkg + TS/React 19) | 458.7k / 1,858 | Py `90 ms` vs `91 ms` (cached Ruff); TS `1.02 s` | Py **`0.38 s`** vs **`149.2 s`** (**394×**) | `6.6 ms` / **`439 ms`** (1,044 kLOC/s) |
| **Service Pair B** (Python 3.12 + TS/React 19, 7-kind gate) | 221.2k / 2,810 | FE TS **`3.64 s`** vs **`11.83 s`** (**3.2×**) | BE Py **`4.95 s`** vs **`264.6 s`** (**53.5×**); FE `23.0 s` vs `35.5 s` (**1.5×**) | `6.0 ms` / BE `241 ms`, FE `54 ms` |
| **Polyglot Monorepo C** (Java 17 9-mod Maven + Py 3.11 + TS 18) | 303.4k / 1,885 | Java `1.60 s`; TS **`1.70 s`** vs **`10.26 s`** (**6.0×**) | Java **`2.87 s`** vs **`71.4 s`** (**24.9×**); Py **`0.39 s`** vs **`139.2 s`** (**356×**) | `6.5–8.0 ms` / **`630 ms`** (482 kLOC/s) |
| **`hookah`** (Rust 7 crates, 6,222 workspace mutants) | 77.7k / 351 | **`187 ms`** vs **`674 ms`** (**3.6×**) | Src-only **`4.61 s`** vs **`14.55 s`** (**3.2×**); Scoped mutants **`3.67 s`** vs **`360 s`** 1-crate (**98×**) | `6.6 ms` / **`78 ms`** (991 kLOC/s) |

Compact reporting also cuts model-facing output by **5.4× to 148×** (e.g., `4.6 KB` vs `678 KB`
raw output on Service Pair B frontend). Full methodology, hardware specs, distributions, and
threats to validity: [docs/benchmarks/index.md](docs/benchmarks/index.md).

## Install

| Platform      | Command |
|---------------|---------|
| Linux / macOS | `curl -fsSL https://izevg.github.io/hookah/install.sh \| sh` |
| Windows (PowerShell) | `irm https://izevg.github.io/hookah/install.ps1 \| iex` |
| From source   | `cargo install --git https://github.com/izevg/hookah --locked hookah` |

> **Let your agent do it.** Paste `https://github.com/izevg/hookah` into your coding agent and
> say: **"Pack me a hookah"** (that is: install and configure hookah for me). The agent follows the
> deterministic procedure at
> [izevg.github.io/hookah/setup/agents.html](https://izevg.github.io/hookah/setup/agents.html)
> (source: [docs/setup/agents.md](docs/setup/agents.md); the whole site as plain text for agents:
> [llms.txt](https://izevg.github.io/hookah/llms.txt)).
>
> **Updates.** hookah checks the official GitHub releases at a session start (in the background, at
> most once a day) and installs a newer one itself, after verifying its SHA-256. Opt out with
> `HOOKAH_NO_UPDATE=1`; `hookah update` does it by hand. See [Updates](docs/setup/update.md).
>
> **Changed your mind?** Say **"Put out my hookah"**: the agent runs `hookah uninstall --all` and the
> installer's uninstall. Or do it yourself, see [Uninstall](#uninstall).

## Quick start

1. Put `hookah` on your `PATH` (see Install).
2. Configure your harness, one command, no hand-editing:

   ```sh
   hookah setup --detect     # which harnesses are installed and configured
   hookah setup claude       # or: codex, cursor, qoder, zcode, kimi, antigravity, opencode, hermes, pi, openclaw (add --scope user for every project)
   ```

   Setup merges into existing settings, is safe to repeat, and backs the original up once. Use
   `--dry-run` to preview and `--command "mise exec -- hookah"` for a mise-pinned toolchain.
3. Restart the harness, or approve the new hooks in it. To try it by hand: `hookah check <file>`
   runs the edit phase on one file, and `hookah detect <file>` shows which tools it found.

Per-harness details and the manual snippets:

| Harness     | Setup |
|-------------|-------|
| Claude Code | [docs/setup/hooks/cli/claude-code.md](docs/setup/hooks/cli/claude-code.md) |
| Codex CLI   | [docs/setup/hooks/cli/codex.md](docs/setup/hooks/cli/codex.md) |
| Cursor      | [docs/setup/hooks/ide/cursor.md](docs/setup/hooks/ide/cursor.md) |
| Qoder       | [docs/setup/hooks/cli/qoder.md](docs/setup/hooks/cli/qoder.md) |
| ZCode       | [docs/setup/hooks/zcode.md](docs/setup/hooks/zcode.md) |
| Kimi Code   | [docs/setup/hooks/cli/kimi.md](docs/setup/hooks/cli/kimi.md) |
| Antigravity CLI | [docs/setup/hooks/cli/antigravity/index.md](docs/setup/hooks/cli/antigravity/index.md) |
| opencode    | [docs/setup/plugins/opencode.md](docs/setup/plugins/opencode.md) |
| Hermes Agent | [docs/setup/assistants/hermes.md](docs/setup/assistants/hermes.md) |
| Pi          | [docs/setup/plugins/pi.md](docs/setup/plugins/pi.md) |
| OpenClaw    | [docs/setup/assistants/openclaw.md](docs/setup/assistants/openclaw.md) |
| Orca        | [docs/setup/plugins/orca.md](docs/setup/plugins/orca.md) |
| T3 Code     | [docs/setup/plugins/t3code.md](docs/setup/plugins/t3code.md) |
| VS Code and Cursor dashboard | [docs/setup/editors/vscode.md](docs/setup/editors/vscode.md) |

An agent doing this for you follows [docs/setup/agents.md](docs/setup/agents.md).

## Supported ecosystems

`hookah` runs only the tools your project already configures (or `.hookah.toml` names). It never
installs anything.

| Ecosystem | Format | Lint | Typecheck | Architecture | Test | Mutation |
|-----------|--------|------|-----------|--------------|------|----------|
| TypeScript / JavaScript | Biome, Prettier | Biome, ESLint | `tsc` | dependency-cruiser; Knip for unused code (stop only) | Vitest (with Storybook stories), Jest | Stryker |
| Python | Ruff, Black | Ruff | ty, mypy | import-linter, Unref or Vulture (unused code, stop only) | pytest | mutmut |
| Rust | rustfmt | Clippy | (compiler errors via Clippy) | n/a | `cargo test` | cargo-mutants |
| Java (Maven, Gradle) | Spotless | Checkstyle, PMD, SpotBugs | `javac` (through the build) | ArchUnit (runs with the tests) | JUnit (light unit tests only) | PIT |
| PHP (Composer, Mago) | Mago, Pint, PHP-CS-Fixer, ECS, PHPCBF | Mago, PHPCS | PHPStan, Psalm, Mago | Mago Guard, Deptrac | Pest, PHPUnit | Infection |

Details, commands, and test-selection rules: [docs/ecosystems.md](docs/ecosystems.md).

## Supported agent harnesses

Each harness gets a thin adapter that reads that harness's hook payload, calls the core, and
reports results in the format that harness expects. The table shows the integration points.

| Harness     | Integration point                                   | Feedback channel                         |
|-------------|-----------------------------------------------------|------------------------------------------|
| Claude Code | `PostToolUse` (`Edit\|Write\|MultiEdit`), `Stop`    | exit code 2 + stderr                     |
| Codex CLI   | `PostToolUse` (`apply_patch` and shell tools), `Stop` in `config.toml` / `hooks.json` | JSON `decision: block` + `reason`, `additionalContext` for shell advisories |
| opencode    | bundled plugin (`hookah plugin opencode`): `tool.execute.after`, `session.idle` | appended tool output (edit), injected message (stop) |
| Hermes Agent | bundled plugin (`hookah setup hermes`): `transform_tool_result` (`write_file`, `patch`), `pre_verify`, `on_session_start` | tool result field (edit), `continue` directive (stop) |
| Pi          | bundled extension (`hookah plugin pi`): `tool_result`, `agent_end` | appended tool result (edit), injected message (stop) |
| OpenClaw    | bundled plugin (`hookah plugin openclaw`): tool-result middleware (`write`, `edit`, `apply_patch`), `before_agent_finalize` | appended tool result (edit), report queued for the next turn (stop) |
| Kimi Code   | `PostToolUse` (`Write\|Edit`) `[[hooks]]` in `config.toml` (beta); no stop phase | stdout (may reach the model) |
| Antigravity CLI | `SessionStart`, `PostToolUse`, `PreInvocation`, `Stop` in `hooks.json` | one-time edit context; JSON `decision: continue` at stop |
| Qoder       | `PostToolUse` (`Write\|Edit`), `Stop` in `.qoder/settings.json` | `additionalContext` (edit), exit 2 + stderr (stop) |
| ZCode       | `SessionStart`, `PostToolUse` (`Write\|Edit\|ApplyPatch`), `Stop` in `.zcode/config.json` | `additionalContext` (edit), JSON `decision: block` + `reason` (stop) |
| Cursor      | `afterFileEdit`, `afterShellExecution`, `postToolUse`, `stop`, `sessionStart` in `.cursor/hooks.json` | `followup_message` at stop, `additional_context` for shell advisories |
| Orca        | the hooks of the agent it runs, plus a bundled Orca plugin (`hookah plugin orca --out <dir>`): status bar, sidebar panel, palette commands | per hosted agent; plugin shows the verdict per worktree |
| T3 Code     | the hooks of the agent it runs, plus a local web dashboard (`hookah ui --install-t3`) opened inside T3 Code's Browser panel | per hosted agent; dashboard shows checks, sloppiness, worktrees, and setup |

Each harness is configured by `hookah setup <harness>`, and the manual steps are written down per
harness.

## How it works

1. **Locate.** Walk up from the changed file to the nearest package manifest (`package.json`,
   `pyproject.toml`, `Cargo.toml`, `composer.json`, `mago.toml`). The nearest manifest wins, so monorepos are
   handled per package.
2. **Detect.** Read the manifest and config files to find the project's own formatter, linter,
   and test runner. The project's own scripts and configs come first; `.hookah.toml` overrides
   auto-detection.
3. **Target.** Run checks for the edited file. At stop, select related tests (`vitest related`,
   `jest --findRelatedTests`, per-package/per-crate test runs). If no related test can be found,
   the test phase is skipped.
4. **Report.** Use the session baseline to filter old static findings when it is ready. Output is
   compact (`file:line: message`) and capped, with a "+N more" line when it is cut.

**Light by default.** `hookah` helps, it does not gatekeep. Only light tests run: integration,
end-to-end, and browser tests, full suites, and benches never do. And only small changes get the
expensive checks: related tests run only up to 25 targets, and mutation testing only for a change
of at most 3 files and 150 lines. Above a budget the check is skipped with a one-line notice
(`mutation testing skipped: change too large ...`) and never blocks the agent. Change the limits
with `HOOKAH_TEST_BUDGET`, `HOOKAH_MUTATION_MAX_FILES`, and `HOOKAH_MUTATION_MAX_LINES` (`0`
switches a check off). See [Light by default](docs/architecture.md#light-by-default-hookah-helps-it-doesnt-gatekeep)
and [configuration](docs/configuration.md#budgets).

<!-- hookah:include timeline -->

The main checks run in two phases.

| Phase   | Agent event                      | Runs                                | Budget     |
|---------|----------------------------------|-------------------------------------|------------|
| `edit`  | after a file write/edit          | format, lint, typecheck, and architecture checks for the edited file | ~1–3 s target |
| `stop`  | when the agent tries to finish   | static and unused-code checks, related light tests, and mutation testing on eligible changes | bounded by timeout and budgets |

During a refactor, each edit can return a static finding. The stop phase runs related tests
against the accumulated changes. The [harness](#supported-agent-harnesses) determines how it
returns findings and whether it can delay the stop.

### A mutation test for a boundary condition

A Python test that only expects `True` at `age = 25` passes for both `age >= 18` and `age > 18`.
The changed condition survives until a test also checks `age = 18`.

<!-- hookah:include mutation -->

### Native sloppiness analysis and local dashboard

Alongside external linters and tests, Hookah includes a pure-Rust [sloppiness analyzer](docs/slop/index.md)
that scores production code from `0` to `100` (lower is better) across four weighted dimensions
without starting a compiler or runtime. Run `hookah slop` to audit a project or `--changed` diff,
or launch `hookah ui --open` (`hookah ui --install-t3` for [T3 Code](docs/setup/plugins/t3code.md))
for a local dashboard alongside [Orca](docs/setup/plugins/orca.md).

<!-- hookah:include slop -->

### Shell guard

When a coding agent edits a supported source file through a shell command (`cat > src/lib.rs`,
`sed -i`, `python3 -c`, `git apply`, PowerShell `Set-Content`, etc.) instead of its file-edit tool,
edit hooks do not fire. [Shell guard](docs/shell-guard/index.md) inspects completed shell commands
in pure Rust (< 20 µs, zero I/O, ignores docs and configs) and returns a single-line non-blocking
advisory telling the agent to run `hookah check` manually:

```text
[hookah] Caught you dodging the file-edit tool via shell on src/lib.rs. Because you bypassed the write tool like a coward, hookah did NOT check your changes — so NOW run 'hookah check src/lib.rs' BY HAND and fix EVERY SINGLE FINDING yourself. Use the edit tool next time.
```

Enabled by default across all 11 harnesses. Opt out with `[shell_guard] enabled = false` or
`HOOKAH_SHELL_GUARD=off`. See [Shell guard](docs/shell-guard/index.md) for detected vectors and
upgrade steps.

### Filter hooks by model

Set `models = ["claude-sonnet-*", "gpt-5*"]` in `.hookah.toml` to run hooks for selected
models. Manual `hookah check` remains available. See
[model filtering](docs/configuration.md#filtering-by-model-models) for precedence and harness support.

<details>
<summary>Guarantees</summary>

- **Fail open.** If `hookah` crashes or hits its timeout, it shows a warning and never blocks the
  agent.
- **Safe formatting.** When a formatter rewrites the file, the output says so and the agent
  re-reads it before its next edit.
- **No surprises.** Only the project's own tools run. Nothing is installed, and nothing is
  written outside the project and `hookah`'s cache. The one exception is hookah's own
  [self-update](docs/setup/update.md), from the official releases, which you can switch off.

</details>

<!-- hookah:include pipeline -->

## Samples

[`samples/`](samples/README.md) holds small projects with scenarios ("the agent makes this edit,
`hookah` answers this") that double as end-to-end tests: `samples/run.sh`.

## Documentation

| Page | Covers |
|------|--------|
| [Sloppiness analysis](docs/slop/index.md) | native source quality analyzer, scoring math, clone detection, rules, and `hookah slop` |
| [Shell guard](docs/shell-guard/index.md) | terminal write-bypass detection, supported command vectors, upgrade steps, and `[shell_guard]` |
| [Architecture](docs/architecture.md) | layers, request flow, baseline, failure handling |
| [Ecosystems](docs/ecosystems.md) | detection, commands, output parsing, test selection per ecosystem |
| [Configuration](docs/configuration.md) | per-project tool environment (`.hookah.local.toml`, user config), budgets, and the cache |
| [Mutation testing](docs/mutation.md) | mutation-testing `hookah` itself |
| [Changelog](https://izevg.github.io/hookah/changelog.html) | every release, generated from Conventional Commits |
| [Harness setup](docs/setup/hooks/cli/claude-code.md) | one page per harness, linked in Quick start |
| [Setup for agents](docs/setup/agents.md) | the exact procedure an agent follows to install and configure `hookah` |
| [Updates](docs/setup/update.md) | how hookah updates itself, `hookah update`, opting out, and the security model |
| [Uninstall](docs/setup/uninstall.md) | `hookah uninstall`, the manual path per harness, and how to verify that nothing is left |

The same pages are published as a searchable site at <https://izevg.github.io/hookah/>.

## Uninstall

```sh
hookah uninstall --all                    # take hookah out of every configured harness, nothing else
curl -fsSL https://izevg.github.io/hookah/install.sh | sh -s -- --uninstall      # Linux / macOS: the binary
```

On Windows: `$env:HOOKAH_UNINSTALL = '1'; irm https://izevg.github.io/hookah/install.ps1 | iex`.
Only hookah's own entries are removed, plugin files you edited are kept, and your backups stay. The
[uninstall guide](docs/setup/uninstall.md) has the manual steps per harness, where the cache, binary,
and `PATH` entry live on each OS, and how to verify that nothing is left.

## Contributing

Read [AGENTS.md](AGENTS.md) first. It holds the binding rules for humans and agents: English
only, Conventional Commits, the rule of four for the file tree, the DDD + hexagonal layering,
and the quality gates (`cargo fmt`, `cargo clippy`, `cargo test`).

## License

[Apache License 2.0](LICENSE).
