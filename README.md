<div align="center">

<img src="docs/assets/banner.svg" width="887" alt="hookah: Continuous verification for AI coding agents.">

Deterministic quality checks, architecture rules, and mutation testing inside agent hooks.

[![CI](https://github.com/izevg/hookah/actions/workflows/ci.yml/badge.svg)](https://github.com/izevg/hookah/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/izevg/hookah?include_prereleases&sort=semver)](https://github.com/izevg/hookah/releases)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Rust edition 2024](https://img.shields.io/badge/rust-edition%202024-orange.svg)](Cargo.toml)
![Platforms](https://img.shields.io/badge/platforms-Linux%20%C2%B7%20macOS%20%C2%B7%20Windows-lightgrey.svg)
[![Mutation testing](https://img.shields.io/badge/mutation-testing-blue.svg)](docs/mutation.md)
</div>

[Documentation](https://izevg.github.io/hookah/) · [Русский обзор](docs/ru/overview.md)

> **AI agents:** follow <https://izevg.github.io/hookah/setup/agents.html> (raw: [docs/setup/agents.md](docs/setup/agents.md), index: [llms.txt](https://izevg.github.io/hookah/llms.txt)). "Pack me a hookah" means install and configure; "put out my hookah" means [uninstall](docs/setup/uninstall.md).

## Problem and solution

A coding agent can report a task done after passing weak tests, skipping linters, or breaking layer boundaries, leaving broken call sites or unwanted imports until review or CI.

Hookah runs your project's own checks from edit and stop hooks and returns compact, baseline-filtered findings. It complements agent runtimes and standalone analyzers without replacing them. A single static Rust binary covers eight ecosystems across 11 harnesses and 3 companion dashboards.

<!-- hookah:include workflow -->

An edit that breaks a call site reports:

```text
hookah: 1 problem. Fix before continuing.
src/lib.rs:28:5: cannot find function `sum_all` in this scope [E0425]
```

At stop, mutation testing catches boundary conditions that existing tests miss:

<img src="docs/assets/demo-mutation-preview.png" width="960" height="540" alt="Static preview of Hookah stop hook catching three surviving boundary mutants in discount_percent after cargo test passes">

<details>
<summary>Play animated terminal walkthrough (GIF)</summary>
<img src="docs/assets/demo-mutation-loop.gif" width="960" height="540" loading="lazy" alt="Hookah stop hook catching three surviving boundary mutants in discount_percent after cargo test passes, followed by a clean pass once boundary assertions are added">
</details>

Collapse the disclosure above to stop playback, or open the [GIF directly](docs/assets/demo-mutation-loop.gif). Rendered from captured logs in [`samples/demo/logs/`](samples/demo/logs/) (`agy 1.6.4`, `gemini-helium-high`); see the [reproducible demo](docs/benchmarks/demo.md) and [`samples/demo/render-gif.py`](samples/demo/render-gif.py).

## Quick start

### Install

| Platform | Command |
| --- | --- |
| Linux / macOS | `curl -fsSL https://izevg.github.io/hookah/install.sh \| sh` |
| Windows (PowerShell) | `irm https://izevg.github.io/hookah/install.ps1 \| iex` |
| From source (locked) | `cargo install --git https://github.com/izevg/hookah --locked hookah` |
| Manual verification | Download the archive and `SHA256SUMS` from [Releases](https://github.com/izevg/hookah/releases), then run `sha256sum -c SHA256SUMS` (or `gh attestation verify <archive> --repo izevg/hookah` where published) |

```sh
hookah setup --detect     # show installed and configured harnesses
hookah setup claude       # or: codex, cursor, qoder, zcode, kimi, antigravity, opencode, hermes, pi, openclaw
```
Setup merges into existing settings, backs up the original file once, and supports `--scope user`, `--dry-run`, and `--command "mise exec -- hookah"`. Restart the harness (or approve the new hooks), then test with `hookah check <file>` or `hookah detect <file>` ([matrix](docs/harnesses/matrix.md)). Hookah checks GitHub releases in the background at session start (at most once a day) and verifies SHA-256 before replacing the binary; opt out with `HOOKAH_NO_UPDATE=1` or run `hookah update` ([update docs](docs/setup/update.md)).

## Measurable results

Measured sequentially on an Apple M1 Pro (10 cores, 16 GB RAM, macOS 26.5.2, zero containers, default concurrency) across 1.06 million SLOC in four codebases (three anonymized enterprise repos plus `hookah`):

| Codebase | Scale (SLOC / Files) | Edit (`hookah` vs Naive Lint+Fmt) | Stop (`hookah --changed` vs Full Suite) | `hookah slop` (1 File / Full Repo) |
| --- | --- | --- | --- | --- |
| **Monorepo A** (Python 3.14 12-pkg + TS/React 19) | 458.7k / 1,858 | Py `90 ms` vs `91 ms` (cached Ruff); TS `1.02 s` | Py **`0.38 s`** vs **`149.2 s`** (**394x**) | `6.6 ms` / **`439 ms`** (1,044 kLOC/s) |
| **Service Pair B** (Python 3.12 + TS/React 19, 7-kind gate) | 221.2k / 2,810 | FE TS **`3.64 s`** vs **`11.83 s`** (**3.2x**) | BE Py **`4.95 s`** vs **`264.6 s`** (**53.5x**); FE `23.0 s` vs `35.5 s` (**1.5x**) | `6.0 ms` / BE `241 ms`, FE `54 ms` |
| **Polyglot Monorepo C** (Java 17 9-mod Maven + Py 3.11 + TS 18) | 303.4k / 1,885 | Java `1.60 s`; TS **`1.70 s`** vs **`10.26 s`** (**6.0x**) | Java **`2.87 s`** vs **`71.4 s`** (**24.9x**); Py **`0.39 s`** vs **`139.2 s`** (**356x**) | `6.5 to 8.0 ms` / **`630 ms`** (482 kLOC/s) |
| **`hookah`** (Rust 7 crates, 6,222 workspace mutants) | 77.7k / 351 | **`187 ms`** vs **`674 ms`** (**3.6x**) | Src-only **`4.61 s`** vs **`14.55 s`** (**3.2x**); Scoped mutants **`3.67 s`** vs **`360 s`** 1-crate (**98x**) | `6.6 ms` / **`78 ms`** (991 kLOC/s) |

Compact output cuts model-facing text by 5.4x to 148x on measured failing runs (for example, `4.6 KB` vs `678 KB` on Service Pair B frontend). These numbers measure local wall-clock overhead and output compaction only, not defect-catch parity against full CI across multi-turn sessions; see [methodology](docs/benchmarks/index.md) and the [comparative experiment harness](docs/benchmarks/experiment.md).

## Explicit limitations

- Blocking semantics vary by harness: Claude Code, Codex CLI, Qoder, and ZCode hard-block stop; Cursor, Antigravity CLI, opencode, Hermes Agent, and Pi send a follow-up prompt; OpenClaw queues feedback for the next turn; Kimi Code has no stop phase. Every stop-capable harness guards against repeat blocks ([matrix](docs/harnesses/matrix.md)).
- Default `Assist` mode skips work above `HOOKAH_TEST_BUDGET`, `HOOKAH_MUTATION_MAX_FILES`, and `HOOKAH_MUTATION_MAX_LINES` with a notice, and never runs integration, E2E, or full suites. For merge enforcement, set `[policy] mode = "strict"` ([configuration](docs/configuration.md#the-policy-table-assist-and-strict-modes)) and run `hookah check --changed --strict --json` in CI ([CI gate setup](docs/guides/quality-gates.md#running-a-ci-gate-with-codex-claude-code-or-other-harnesses)).
- Not a security boundary: Hookah checks code quality, tests, and architecture rules, with no sandboxing, credential isolation, network restriction, or adversarial containment.

## Supported agent harnesses

Hookah supports 11 harnesses (Claude Code, Codex CLI, Cursor, Qoder, ZCode, Kimi Code, Antigravity CLI, opencode, Hermes Agent, Pi, and OpenClaw) plus 3 companion dashboards ([Orca](docs/setup/plugins/orca.md), [T3 Code](docs/setup/plugins/t3code.md), and [VS Code and Cursor](docs/setup/editors/vscode.md)). See the [Harness Compatibility Matrix](docs/harnesses/matrix.md) for per-harness events, channels, and limits, or [docs/setup/agents.md](docs/setup/agents.md) for the agent install procedure.

### Supported ecosystems

Hookah runs only the tools your project already configures (or `.hookah.toml` names) and never installs packages. Detection rules and commands are in [docs/ecosystems.md](docs/ecosystems.md).

| Ecosystem | Format | Lint | Typecheck | Architecture | Test | Mutation |
| --- | --- | --- | --- | --- | --- | --- |
| TypeScript / JavaScript | Biome, Prettier | Biome, ESLint | `tsc` | dependency-cruiser; Knip (stop) | Vitest (incl. Storybook), Jest | Stryker |
| Python | Ruff, Black | Ruff | ty, mypy | import-linter; Unref, Vulture (stop) | pytest | mutmut |
| Rust | rustfmt | Clippy | compiler errors via Clippy | n/a | `cargo test` | cargo-mutants |
| Java (Maven, Gradle) | Spotless | Checkstyle, PMD, SpotBugs | `javac` (via build) | ArchUnit (with tests) | JUnit (light unit tests) | PIT |
| PHP (Composer, Mago) | Mago, Pint, PHP-CS-Fixer, ECS, PHPCBF | Mago, PHPCS | PHPStan, Psalm, Mago | Mago Guard, Deptrac | Pest, PHPUnit | Infection |
| C / C++ | `clang-format` | `clang-tidy` | `clang -fsyntax-only` (opt-in) | n/a (tidy include-cleaner) | CMake + CTest (mapped build barrier) | n/a |
| C# / .NET | CSharpier | Roslyn analyzers | Roslyn `csc` (via build) | NetArchTest.Rules, ArchUnitNET (with tests); BannedApiAnalyzers (via build) | `dotnet test` (VSTest or Microsoft.Testing.Platform) | Stryker.NET |
| Swift / SwiftPM | SwiftFormat or `swift format` | SwiftLint, `swift format lint --strict` | `swift build --target` | SwiftPM target boundaries, SwiftLint custom rules | `swift test` (Swift Testing and XCTest) | Muter |

### Starting fresh?

If your project does not have linters or tests configured yet, run `hookah recommend` (or read
[Starting fresh?](docs/guides/starting-fresh/index.md)) for curated stack-harness recommendations
across formatting, linting, type checking, architecture, unused code, testing, mutation testing,
and external slop analyzers. Nothing listed is sponsored or paid: the author of Hookah simply
considers those tools the highest quality in their ecosystems and believes in them.

When a project lacks a linter or test runner at session start, Hookah prints a one-line advisory
pointing to `hookah recommend`. Disable it with `HOOKAH_NO_HINTS=1` or `[hints] enabled = false`.

## How it works

<!-- hookah:include timeline -->

1. **Locate.** Walk up to the nearest manifest (`package.json`, `pyproject.toml`, `Cargo.toml`, `composer.json`, `mago.toml`, `CMakeLists.txt`, `meson.build`, `compile_commands.json`), so monorepos resolve per package.
2. **Detect.** Read project configs and scripts first; `.hookah.toml` overrides auto-detection.
3. **Target.** Check the edited file on edit. At stop, run related tests (`vitest related`, `jest --findRelatedTests`, per-package or per-crate runs) and skip when none match.
4. **Report.** Filter pre-existing static findings against the session baseline and print compact `file:line: message` lines plus `+N more` when capped.

| Phase | Agent event | Runs | Budget |
| --- | --- | --- | --- |
| `edit` | after a file write or edit | format, lint, typecheck, and architecture checks for the edited file | about 1 to 3 s target |
| `stop` | when the agent tries to finish | static and unused-code checks, related light tests, and eligible mutation tests | bounded by timeout and budgets |

- [Native sloppiness analysis](docs/slop/index.md) runs in pure Rust with no compiler or runtime across Rust, TypeScript/JavaScript, Python, Java, PHP, C/C++, C#, and Swift. It reports **Evidence Vector v2** (structural hotspots, Type-2 clones, and review sites), supports **branch comparison** (`hookah slop --base <ref>` and Branch diff in `hookah ui`, [Orca](docs/setup/plugins/orca.md), [T3 Code](docs/setup/plugins/t3code.md), and [VS Code / Cursor](docs/setup/editors/vscode.md)), and renders optional external analyzers (`pyscn`, `polyscan`) alongside native metrics.
- [Shell guard](docs/shell-guard/index.md) inspects completed shell commands in pure Rust (`< 20 µs`, zero I/O) to flag source-file writes that bypass edit hooks with a non-blocking `hookah check` advisory; on by default, disable with `[shell_guard] enabled = false` or `HOOKAH_SHELL_GUARD=off`.
- [Model filtering](docs/configuration.md#filtering-by-model-models) limits hooks to matching models via `models = ["claude-sonnet-*", "gpt-5*"]` in `.hookah.toml` while keeping manual `hookah check` available.
- Hookah fails open on crash or timeout, announces formatter rewrites so the agent re-reads before its next edit, and writes nothing outside the project and cache except the opt-out [self-update](docs/setup/update.md).

## Documentation

| Area | Links |
| --- | --- |
| Harnesses | [Compatibility matrix](docs/harnesses/matrix.md) · [Hook normalization](docs/harnesses/hooks.md) |
| Guides | [Starting fresh?](docs/guides/starting-fresh/index.md) · [Continuous verification](docs/guides/continuous-verification.md) · [Quality gates](docs/guides/quality-gates.md) · [Mutation testing](docs/guides/mutation-testing.md) · [Architecture enforcement](docs/guides/architecture-enforcement.md) · [Comparisons](docs/guides/comparisons/index.md) |
| Ecosystems | [Detection, commands, and test selection](docs/ecosystems.md) |
| Configuration | [`[policy]`, `[env]`, `[shell_guard]`, `[hints]`, `[slop]`, `[cpp]`, `[update]`, `models`, budgets](docs/configuration.md) |
| Slop & shell guard | [Sloppiness analysis](docs/slop/index.md) · [Shell guard](docs/shell-guard/index.md) |
| Benchmarks & demo | [Benchmark results](docs/benchmarks/index.md) · [Mutation demo](docs/benchmarks/demo.md) · [Experiment harness](docs/benchmarks/experiment.md) |
| Architecture | [Layers, baselines, and failure handling](docs/architecture.md) · [Self mutation testing](docs/mutation.md) |
| Setup & releases | [Agent setup](docs/setup/agents.md) · [Updates](docs/setup/update.md) · [Uninstall](docs/setup/uninstall.md) · [Changelog](https://izevg.github.io/hookah/changelog.html) |

Searchable docs site: <https://izevg.github.io/hookah/>.

## Uninstall

```sh
hookah uninstall --all                                                              # remove hookah from configured harnesses
curl -fsSL https://izevg.github.io/hookah/install.sh | sh -s -- --uninstall         # Linux / macOS: remove the binary
```
Windows: `$env:HOOKAH_UNINSTALL = '1'; irm https://izevg.github.io/hookah/install.ps1 | iex`. Edited plugins and backups are kept ([uninstall guide](docs/setup/uninstall.md)).

## Contributing & License

Read [AGENTS.md](AGENTS.md) for repository rules (English only, Conventional Commits, rule of four, DDD + hexagonal layers, and `cargo fmt`/`clippy`/`test` gates). [`samples/`](samples/README.md) holds end-to-end fixture scenarios (`samples/run.sh`). Licensed under [Apache License 2.0](LICENSE).
