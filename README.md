<div align="center">

<img src="docs/assets/logo.svg" width="180" alt="hookah logo: a caterpillar smoking a hookah on a mushroom">

# hookah

**Continuous verification for AI coding agents.**

Deterministic quality checks, architecture enforcement, and mutation testing inside the agent's execution loop.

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

## Problem

A coding agent can report a task done after passing weak tests, skipping linters, or introducing architectural drift. A broken call site, a missed boundary check, or an unwanted cross-layer import often waits until human review or CI.

## Solution

Hookah runs your project's own checks inside the agent's edit and stop hooks and returns compact, baseline-filtered findings. It acts as an independent verification layer that complements agent runtimes and analyzers without replacing them.

It ships as a single static Rust binary covering Rust, Node (TypeScript/JavaScript), Python, Java (Maven and Gradle), and PHP projects across 11 agent harnesses: Claude Code, Codex CLI, Cursor, Qoder, ZCode, Kimi Code, Antigravity CLI, opencode, Hermes Agent, Pi, and OpenClaw. Companion dashboards run in [Orca](docs/setup/plugins/orca.md), [T3 Code](docs/setup/plugins/t3code.md), and [VS Code and Cursor](docs/setup/editors/vscode.md).

This repository runs `hookah` on itself; see [Claude Code setup](docs/setup/hooks/cli/claude-code.md#dogfooding).

<!-- hookah:include workflow -->

An edit that breaks a call site produces this report:

```text
hookah: 1 problem. Fix before continuing.
src/lib.rs:28:5: cannot find function `sum_all` in this scope [E0425]
```

At stop, mutation testing catches a boundary condition that existing tests did not check:

<img src="docs/assets/demo-mutation-preview.png" width="960" height="540" alt="Static preview of Hookah stop hook catching three surviving boundary mutants in discount_percent after cargo test passes">

<details>
<summary>Play animated terminal walkthrough (GIF)</summary>

<img src="docs/assets/demo-mutation-loop.gif" width="960" height="540" loading="lazy" alt="Hookah stop hook catching three surviving boundary mutants in discount_percent after cargo test passes, followed by a clean pass once boundary assertions are added">

</details>

Collapse the disclosure above to stop playback, or open the [animated GIF directly](docs/assets/demo-mutation-loop.gif). The animation is rendered from real captured logs (`samples/demo/logs/`), including a real two-pass `agy 1.6.4` (`gemini-helium-high`) session. See the [reproducible demo walkthrough](docs/benchmarks/demo.md) and [`samples/demo/render-gif.py`](samples/demo/render-gif.py).

## Quick start

### Install

1. Install the binary (or verify a release download manually):

| Platform | Command |
| --- | --- |
| Linux / macOS | `curl -fsSL https://izevg.github.io/hookah/install.sh \| sh` |
| Windows (PowerShell) | `irm https://izevg.github.io/hookah/install.ps1 \| iex` |
| From source (locked) | `cargo install --git https://github.com/izevg/hookah --locked hookah` |
| Manual release verification | Download the archive and `SHA256SUMS` from [Releases](https://github.com/izevg/hookah/releases), check with `sha256sum -c SHA256SUMS` (or `gh attestation verify <archive> --repo izevg/hookah` where attestations are published) |

2. Configure your harness with one command:

```sh
hookah setup --detect     # show installed and configured harnesses
hookah setup claude       # or: codex, cursor, qoder, zcode, kimi, antigravity, opencode, hermes, pi, openclaw
```

Add `--scope user` to configure a harness for every project, `--dry-run` to preview changes, or `--command "mise exec -- hookah"` for a mise-pinned toolchain. Setup merges into existing settings, repeats safely, and backs up the original file once.

3. Restart the harness (or approve the new hooks). Run `hookah check <file>` to test the edit phase manually, `hookah detect <file>` to inspect detected tools, and see the [Harness Compatibility Matrix](docs/harnesses/matrix.md) for exact feedback channels and blocking semantics per harness.

> **Let your agent do it.** Paste `https://github.com/izevg/hookah` into your coding agent and say "Pack me a hookah". It follows [docs/setup/agents.md](docs/setup/agents.md) (plain-text index: [llms.txt](https://izevg.github.io/hookah/llms.txt)). Say "Put out my hookah" to run the [uninstall guide](docs/setup/uninstall.md).
>
> **Updates.** hookah checks official GitHub releases at session start (in the background, at most once a day) and verifies SHA-256 before replacing the binary. Opt out with `HOOKAH_NO_UPDATE=1`, or run `hookah update` manually. See [Updates](docs/setup/update.md).

## Measurable results

Measured sequentially on an **Apple M1 Pro** (10 cores, 16 GB RAM, macOS 26.5.2, zero Docker containers running, default tool concurrency) across **1.06 million SLOC** in four codebases (three anonymized enterprise codebases plus `hookah` itself):

| Codebase | Scale (SLOC / Files) | Edit (`hookah` vs Naive Lint+Fmt) | Stop (`hookah --changed` vs Full Suite) | `hookah slop` (1 File / Full Repo) |
| --- | --- | --- | --- | --- |
| **Monorepo A** (Python 3.14 12-pkg + TS/React 19) | 458.7k / 1,858 | Py `90 ms` vs `91 ms` (cached Ruff); TS `1.02 s` | Py **`0.38 s`** vs **`149.2 s`** (**394x**) | `6.6 ms` / **`439 ms`** (1,044 kLOC/s) |
| **Service Pair B** (Python 3.12 + TS/React 19, 7-kind gate) | 221.2k / 2,810 | FE TS **`3.64 s`** vs **`11.83 s`** (**3.2x**) | BE Py **`4.95 s`** vs **`264.6 s`** (**53.5x**); FE `23.0 s` vs `35.5 s` (**1.5x**) | `6.0 ms` / BE `241 ms`, FE `54 ms` |
| **Polyglot Monorepo C** (Java 17 9-mod Maven + Py 3.11 + TS 18) | 303.4k / 1,885 | Java `1.60 s`; TS **`1.70 s`** vs **`10.26 s`** (**6.0x**) | Java **`2.87 s`** vs **`71.4 s`** (**24.9x**); Py **`0.39 s`** vs **`139.2 s`** (**356x**) | `6.5 to 8.0 ms` / **`630 ms`** (482 kLOC/s) |
| **`hookah`** (Rust 7 crates, 6,222 workspace mutants) | 77.7k / 351 | **`187 ms`** vs **`674 ms`** (**3.6x**) | Src-only **`4.61 s`** vs **`14.55 s`** (**3.2x**); Scoped mutants **`3.67 s`** vs **`360 s`** 1-crate (**98x**) | `6.6 ms` / **`78 ms`** (991 kLOC/s) |

Compact reporting cuts model-facing output by **5.4x to 148x** in the measured failing runs (for example, `4.6 KB` vs `678 KB` raw output on Service Pair B frontend). Full methodology, distributions, and threats to validity are in [docs/benchmarks/index.md](docs/benchmarks/index.md).

**What these benchmarks measure (and what they do not):** these numbers measure wall-clock overhead and output compaction of scoped checks versus full-repo runs on a single local workstation. Measuring whether scoped agent hooks catch the same defects as a full CI suite across multi-turn coding tasks requires comparative agent-level evaluation; see the [reproducible comparative experiment harness](docs/benchmarks/experiment.md) and the [reproducible mutation demo](docs/benchmarks/demo.md).

## Explicit limitations

- **Blocking semantics depend on the harness.** Some harnesses hard-block turn completion on a failing stop check (Claude Code, Codex CLI, Qoder, ZCode), some send a follow-up or continuation prompt (Cursor, Antigravity CLI, opencode, Hermes Agent, Pi), OpenClaw queues feedback for the next turn, and Kimi Code has no stop phase. Every stop-capable harness enforces loop prevention so it will not block twice on the same failure. See the [Harness Compatibility Matrix](docs/harnesses/matrix.md).
- **Budgets and skips in Assist mode.** By default (`Assist` policy), Hookah runs light checks only and skips expensive work above configured budgets (`HOOKAH_TEST_BUDGET`, `HOOKAH_MUTATION_MAX_FILES`, `HOOKAH_MUTATION_MAX_LINES`) with a non-blocking notice instead of failing. Integration tests, E2E suites, and full suites never run in default hook mode. For mandatory merge enforcement, configure `[policy] mode = "strict"` (see [Configuration](docs/configuration.md#the-policy-table-assist-and-strict-modes)) and run `hookah check --changed --strict --json` in CI alongside your full test suite. On a clean PR checkout, fetch full history (`fetch-depth: 0`) or the base branch and run `git reset --soft "$(git merge-base HEAD "origin/${GITHUB_BASE_REF:-main}")"` first so the PR diff is staged against `HEAD` (never do this on a branch you push back). See [Quality gates](docs/guides/quality-gates.md#running-a-ci-gate-with-codex-claude-code-or-other-harnesses) for why.
- **Not a security boundary.** Hookah checks code quality, tests, and architecture rules. It does not provide sandboxing, credential isolation, network restriction, or adversarial containment.

## Supported agent harnesses

For exact events, feedback channels, blocking semantics, loop guards, and limitations across all 11 harnesses and companion dashboards, see the [Harness Compatibility Matrix](docs/harnesses/matrix.md).

| Harness | Setup |
| --- | --- |
| Claude Code | [docs/setup/hooks/cli/claude-code.md](docs/setup/hooks/cli/claude-code.md) |
| Codex CLI | [docs/setup/hooks/cli/codex.md](docs/setup/hooks/cli/codex.md) |
| Cursor | [docs/setup/hooks/ide/cursor.md](docs/setup/hooks/ide/cursor.md) |
| Qoder | [docs/setup/hooks/cli/qoder.md](docs/setup/hooks/cli/qoder.md) |
| ZCode | [docs/setup/hooks/zcode.md](docs/setup/hooks/zcode.md) |
| Kimi Code | [docs/setup/hooks/cli/kimi.md](docs/setup/hooks/cli/kimi.md) |
| Antigravity CLI | [docs/setup/hooks/cli/antigravity/index.md](docs/setup/hooks/cli/antigravity/index.md) |
| opencode | [docs/setup/plugins/opencode.md](docs/setup/plugins/opencode.md) |
| Hermes Agent | [docs/setup/assistants/hermes.md](docs/setup/assistants/hermes.md) |
| Pi | [docs/setup/plugins/pi.md](docs/setup/plugins/pi.md) |
| OpenClaw | [docs/setup/assistants/openclaw.md](docs/setup/assistants/openclaw.md) |
| Orca | [docs/setup/plugins/orca.md](docs/setup/plugins/orca.md) |
| T3 Code | [docs/setup/plugins/t3code.md](docs/setup/plugins/t3code.md) |
| VS Code and Cursor dashboard | [docs/setup/editors/vscode.md](docs/setup/editors/vscode.md) |

An agent installing Hookah for you follows [docs/setup/agents.md](docs/setup/agents.md).

## Supported ecosystems

`hookah` runs only the tools your project already configures (or `.hookah.toml` names). It never installs anything.

| Ecosystem | Format | Lint | Typecheck | Architecture | Test | Mutation |
| --- | --- | --- | --- | --- | --- | --- |
| TypeScript / JavaScript | Biome, Prettier | Biome, ESLint | `tsc` | dependency-cruiser; Knip for unused code (stop only) | Vitest (with Storybook stories), Jest | Stryker |
| Python | Ruff, Black | Ruff | ty, mypy | import-linter, Unref or Vulture (unused code, stop only) | pytest | mutmut |
| Rust | rustfmt | Clippy | (compiler errors via Clippy) | n/a | `cargo test` | cargo-mutants |
| Java (Maven, Gradle) | Spotless | Checkstyle, PMD, SpotBugs | `javac` (through the build) | ArchUnit (runs with the tests) | JUnit (light unit tests only) | PIT |
| PHP (Composer, Mago) | Mago, Pint, PHP-CS-Fixer, ECS, PHPCBF | Mago, PHPCS | PHPStan, Psalm, Mago | Mago Guard, Deptrac | Pest, PHPUnit | Infection |

Details, commands, and test-selection rules are in [docs/ecosystems.md](docs/ecosystems.md).

## How it works

1. **Locate.** Walk up from the changed file to the nearest package manifest (`package.json`, `pyproject.toml`, `Cargo.toml`, `composer.json`, `mago.toml`). The nearest manifest wins, so monorepos are handled per package.
2. **Detect.** Read the manifest and config files to find the project's own formatter, linter, and test runner. The project's own scripts and configs come first; `.hookah.toml` overrides auto-detection.
3. **Target.** Run checks for the edited file. At stop, select related tests (`vitest related`, `jest --findRelatedTests`, per-package or per-crate test runs). If no related test can be found, the test phase is skipped.
4. **Report.** Use the session baseline to filter old static findings when it is ready. Output is compact (`file:line: message`) and capped, with a `+N more` line when cut.

<!-- hookah:include timeline -->

The main checks run in two phases:

| Phase | Agent event | Runs | Budget |
| --- | --- | --- | --- |
| `edit` | after a file write or edit | format, lint, typecheck, and architecture checks for the edited file | about 1 to 3 s target |
| `stop` | when the agent tries to finish | static and unused-code checks, related light tests, and mutation testing on eligible changes | bounded by timeout and budgets |

### A mutation test for a boundary condition

A Python test that only expects `True` at `age = 25` passes for both `age >= 18` and `age > 18`. The changed condition survives until a test also checks `age = 18`.

<!-- hookah:include mutation -->

### Native sloppiness analysis and local dashboard

Alongside external linters and tests, Hookah includes a pure-Rust [sloppiness analyzer](docs/slop/index.md) that scores production code from `0` to `100` (lower is better) across four weighted dimensions without starting a compiler or runtime. Run `hookah slop` to audit a project or `--changed` diff, or launch `hookah ui --open` (`hookah ui --install-t3` for [T3 Code](docs/setup/plugins/t3code.md)) for a local dashboard alongside [Orca](docs/setup/plugins/orca.md).

<!-- hookah:include slop -->

### Shell guard

When a coding agent edits a supported source file through a shell command (`cat > src/lib.rs`, `sed -i`, `python3 -c`, `git apply`, PowerShell `Set-Content`, and similar) instead of its file-edit tool, edit hooks do not fire. [Shell guard](docs/shell-guard/index.md) inspects completed shell commands in pure Rust (< 20 µs, zero I/O, ignores docs and configs) and returns a single-line non-blocking advisory naming the touched files and instructing the agent to run `hookah check <files...>` (or `hookah check --changed` for four or more files).

Enabled by default across all 11 harnesses. Opt out with `[shell_guard] enabled = false` or `HOOKAH_SHELL_GUARD=off`. See [Shell guard](docs/shell-guard/index.md) for detected vectors, the exact advisory text, and upgrade steps.

### Filter hooks by model

Set `models = ["claude-sonnet-*", "gpt-5*"]` in `.hookah.toml` to run hooks for selected models. Manual `hookah check` remains available. See [model filtering](docs/configuration.md#filtering-by-model-models) for precedence and harness support.

<details>
<summary>Guarantees</summary>

- **Fail open.** If `hookah` crashes or hits its timeout, it shows a warning and never blocks the agent.
- **Safe formatting.** When a formatter rewrites the file, the output says so and the agent re-reads it before its next edit.
- **No surprises.** Only the project's own tools run. Nothing is installed, and nothing is written outside the project and `hookah`'s cache. The one exception is hookah's own [self-update](docs/setup/update.md), from the official releases, which you can switch off.

</details>

<!-- hookah:include pipeline -->

## Samples

[`samples/`](samples/README.md) holds small projects with scenarios ("the agent makes this edit, `hookah` answers this") that double as end-to-end tests: `samples/run.sh`.

## Documentation

| Page | Covers |
| --- | --- |
| [Harness Compatibility Matrix](docs/harnesses/matrix.md) | events, feedback channels, blocking semantics, loop guards, and limitations for all 11 harnesses plus dashboards |
| [Cross-platform coding agent hooks](docs/harnesses/hooks.md) | how Hookah normalizes hook and plugin protocols behind the `Harness` trait |
| [Continuous verification guide](docs/guides/continuous-verification.md) | edit vs stop phases, session baselines, Assist vs Strict policy, and CI integration |
| [Mutation testing guide](docs/guides/mutation-testing.md) | test-gated mutation runs across Rust, Python, TS/JS, Java, and PHP |
| [Quality gates guide](docs/guides/quality-gates.md) | `[policy]` configuration, waivers, and machine-readable `hookah check --json` evidence |
| [Architecture enforcement guide](docs/guides/architecture-enforcement.md) | running dependency-cruiser, import-linter, ArchUnit, Mago Guard, Deptrac, Knip, Unref, and Vulture |
| [Verification comparisons](docs/guides/comparisons/index.md) | tradeoffs vs CI-only pipelines, custom shell scripts, prompt rules, pre-commit hooks, and single linters |
| [Reproducible demo](docs/benchmarks/demo.md) | "Your agent says it's done. Is it?" fixture, real `hookah` + `cargo-mutants` logs, and commands |
| [Comparative benchmark harness](docs/benchmarks/experiment.md) | protocol, metrics, JSON schema, and runner for agent-with-Hookah vs agent-without-Hookah trials |
| [Sloppiness analysis](docs/slop/index.md) | native source quality analyzer, scoring math, heuristics, false positives, tuning, and `hookah slop` |
| [Shell guard](docs/shell-guard/index.md) | terminal write-bypass detection, supported command vectors, upgrade steps, and `[shell_guard]` |
| [Architecture](docs/architecture.md) | layers, request flow, baseline, failure handling |
| [Ecosystems](docs/ecosystems.md) | detection, commands, output parsing, test selection per ecosystem |
| [Configuration](docs/configuration.md) | `[policy]`, `[env]`, `[shell_guard]`, `[slop]`, `[update]`, `models`, budgets, and the cache |
| [Mutation testing](docs/mutation.md) | mutation-testing `hookah` itself |
| [Changelog](https://izevg.github.io/hookah/changelog.html) | every release, generated from Conventional Commits |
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
Only hookah's own entries are removed, plugin files you edited are kept, and your backups stay. The [uninstall guide](docs/setup/uninstall.md) has the manual steps per harness, where the cache, binary, and `PATH` entry live on each OS, and how to verify that nothing is left.

## Contributing

Read [AGENTS.md](AGENTS.md) first. It holds the binding rules for humans and agents: English only, Conventional Commits, the rule of four for the file tree, the DDD + hexagonal layering, and the quality gates (`cargo fmt`, `cargo clippy`, `cargo test`).

## License

[Apache License 2.0](LICENSE).
