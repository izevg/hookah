# Starting fresh?

Hookah runs only the tools your project already configures and never installs packages for you.
If you are starting a new repository (or tightening an existing one that lacks checks), this page
lists the quality and testing harnesses Hookah works best with across every supported ecosystem.

> **Disclaimer:** Nothing listed on this page is sponsored or paid. The author of Hookah simply
> considers these tools the highest quality in their ecosystems and believes in them.

You can also view this list directly from the terminal, scoped to your current project and marked
with what is already configured or missing:

```sh
hookah recommend
hookah recommend --ecosystem python
hookah recommend --all --json
```

## Baseline requirement vs full stack

Every project benefits most from two required layers first:

- **Lint (required):** catches bugs, style errors, and unsafe patterns in seconds on every edit.
- **Test (required):** runs fast related unit tests at stop to verify behavior before the agent finishes.

When a detected project has no tools configured, or lacks either a linter or a test runner, Hookah
emits a compact non-blocking hint on `SessionStart` pointing to `hookah recommend`. Mutation
testing is intentionally optional for that hint. To disable session-start hints, set
`HOOKAH_NO_HINTS=1` or `[hints] enabled = false` (see [Configuration](../../configuration.md#session-start-hints-hints)).

Once lint and unit tests are in place, layer formatting, type checking, architecture rules,
unused-code detection, mutation testing, and external slop analyzers as your codebase grows.

## TypeScript / JavaScript

| Layer | Requirement | Recommended | Alternatives | Notes |
| --- | --- | --- | --- | --- |
| Format | optional | **Biome** | Prettier | Single fast binary; Hookah runs `biome format` so formatting never mutates imports |
| Lint | **required** | **Biome** or **ESLint** | Both together | Biome 1.9+ covers fast core rules; add ESLint when you need framework-specific plugins |
| Typecheck | optional | **TypeScript (`tsc`)** | none | Enable `"strict": true`; Hookah checks owning `tsconfig` references without emitting files |
| Architecture | optional | **dependency-cruiser** | none | Enforces module boundaries per edit via `.dependency-cruiser.js` |
| Unused code | optional | **Knip** | none | Runs at stop to catch unused files, exports, types, and dependencies |
| Test | **required** | **Vitest** | Jest | Uses `vitest related` on the real import graph; also runs Storybook stories via `@storybook/addon-vitest` |
| Mutation | optional | **Stryker** | none | Runs incrementally on changed code when tests change |
| External slop | optional | **polyscan** | Built-in Hookah slop | Configure with `polyscan.toml` or `[slop.external].engines` |

## Python

| Layer | Requirement | Recommended | Alternatives | Notes |
| --- | --- | --- | --- | --- |
| Format | optional | **Ruff** | Black | `ruff format` runs in milliseconds from the project `.venv` |
| Lint | **required** | **Ruff** | none | Replaces flake8, isort, and pyupgrade in a single pass |
| Typecheck | optional | **ty** | mypy | Astral's Rust type checker checks edited files on edit and the whole project at stop |
| Architecture | optional | **import-linter** | none | Enforces layered package contracts via `.importlinter` or `[tool.importlinter]` |
| Unused code | optional | **Unref** | Vulture | Cross-file dead-code detection at stop; configure `[tool.unref]` (or `[tool.vulture]`) |
| Test | **required** | **pytest** + **pytest-testmon** | pytest alone | `pytest-testmon` tracks dependencies so stop runs only affected light tests |
| Mutation | optional | **mutmut** (`>= 3`) | none | Scoped mutation testing on files covered by changed tests |
| External slop | optional | **pyscn** | Built-in Hookah slop | Configure with `.pyscn.toml` or `[tool.pyscn]` |

Use `uv` for fast virtual environments (`.venv`) and lockfiles; Hookah picks up `.venv/bin`
automatically without invoking package installs.

## Rust

| Layer | Requirement | Recommended | Alternatives | Notes |
| --- | --- | --- | --- | --- |
| Format | optional | **rustfmt** | none | Included via `rustup component add rustfmt` |
| Lint | **required** | **Clippy** | none | Included via `rustup component add clippy`; checks path-dependent workspace crates on edit |
| Typecheck | optional | **rustc** (via Clippy) | none | Covered automatically during Clippy runs |
| Architecture | optional | **Cargo workspace crates** | none | Split domain, application, and adapters into crates so Cargo enforces dependency direction |
| Unused code | optional | **rustc + Clippy lints** | none | Built-in `dead_code`, `unused_imports`, and `unreachable_pub` diagnostics |
| Test | **required** | **cargo test** | none | Keep heavy suites under `tests/integration*` or `tests/e2e*` so stop stays fast |
| Mutation | optional | **cargo-mutants** | none | Install with `cargo install --locked cargo-mutants` or pin in `mise` |
| External slop | optional | **polyscan** | Built-in Hookah slop | Configure with `polyscan.toml` or `[slop.external].engines` |

## Java (Maven and Gradle)

| Layer | Requirement | Recommended | Alternatives | Notes |
| --- | --- | --- | --- | --- |
| Format | optional | **Spotless** | none | Configure `googleJavaFormat()` or `palantirJavaFormat()` inside Spotless |
| Lint | **required** | **Checkstyle** + **PMD** + **SpotBugs** | Any subset | Enable XML reports (required for Gradle SpotBugs); all runs stay offline |
| Typecheck | optional | **javac** | none | Runs via Maven `test-compile` or Gradle `compileTestJava` across direct dependents |
| Architecture | optional | **ArchUnit** | none | Ordinary JUnit tests that run automatically at stop |
| Unused code | optional | **PMD** + **SpotBugs** | none | Enable unused private/local rules inside your existing lint config |
| Test | **required** | **JUnit 5** | JUnit 4 | Tag heavy suites `@Tag("integration")` or `@Tag("e2e")` so stop runs unit tests only |
| Mutation | optional | **PIT (pitest)** | none | Configure XML output and history (`withHistory` / `enableDefaultIncrementalAnalysis`) |
| External slop | optional | **polyscan** | Built-in Hookah slop | Configure with `polyscan.toml` or `[slop.external].engines` |

Keep the Gradle daemon enabled (or front `mvn` with `mvnd`) to keep edit-phase latency low.

## PHP

| Layer | Requirement | Recommended | Alternatives | Notes |
| --- | --- | --- | --- | --- |
| Format | optional | **Mago** | Laravel Pint, PHP-CS-Fixer, ECS | Provision the native `mago` binary and commit `mago.toml` |
| Lint | **required** | **Mago** | PHPCS | Fast Rust linter via `mago lint` |
| Typecheck | optional | **PHPStan** | Psalm, `mago analyze` | Start at level 8+ in `phpstan.neon`; Larastan works out of the box |
| Architecture | optional | **Mago Guard** | Deptrac, `phpat/phpat` | Configure `[guard]` in `mago.toml` for fast namespace perimeter rules |
| Unused code | optional | **ShipMonk Dead Code Detector** | Psalm `--find-dead-code` | Runs inside PHPStan and understands Laravel, Symfony, and Doctrine entry points |
| Test | **required** | **Pest** | PHPUnit | Hookah selects mirrored test files and class references automatically |
| Mutation | optional | **Infection** | none | Configure `infection.json5` with PCOV or Xdebug |
| External slop | optional | **Built-in Hookah slop** | none | Native PHP lexer covering closures, attributes, empty catches, and `@` suppression |

## C / C++

| Layer | Requirement | Recommended | Alternatives | Notes |
| --- | --- | --- | --- | --- |
| Format | optional | **clang-format** | none | Commit `.clang-format`; Hookah reports rewritten files so the agent re-reads them |
| Lint | **required** | **clang-tidy** | none | Commit `.clang-tidy` and export `compile_commands.json` (`CMAKE_EXPORT_COMPILE_COMMANDS=ON`) |
| Typecheck | optional | **clang (`-fsyntax-only`)** | Covered by `clang-tidy` | Opt in via `[cpp].typecheck = "clang"` if you do not run `clang-tidy` |
| Architecture | optional | **clang-tidy include hygiene** | none | Enable `misc-include-cleaner` in `.clang-tidy` |
| Unused code | optional | **clang-tidy unused checks** | none | Enable `misc-unused-*` and `deadcode.*` rules in `.clang-tidy` |
| Test | **required** | **CMake + CTest (Ninja)** | CMake + CTest (Unix Makefiles) | Configure `[cpp].tests = "ctest"` and explicit `[[cpp.test]]` mappings |
| Mutation | optional | *(planned)* | none | Not wired in Hookah 0.9.0 |
| External slop | optional | **polyscan** | Built-in Hookah slop | Configure with `polyscan.toml` or `[slop.external].engines` |

## C# / .NET

| Layer | Requirement | Recommended | Alternatives | Notes |
| --- | --- | --- | --- | --- |
| Format | optional | **CSharpier** | none | Pin it in `.config/dotnet-tools.json` and run `dotnet csharpier format` |
| Lint | **required** | **Roslyn SDK analyzers + Roslynator.Analyzers + Meziantou.Analyzer** | none | Set `AnalysisLevel` to `latest-all` and `EnforceCodeStyleInBuild` to `true`; configure rules in `.editorconfig` |
| Typecheck | optional | **Roslyn `csc`** | none | Set `<Nullable>enable</Nullable>`; `dotnet build --no-restore` runs the compiler and analyzers together |
| Architecture | optional | **NetArchTest.Rules + Microsoft.CodeAnalysis.BannedApiAnalyzers** | ArchUnitNET + BannedApiAnalyzers | Run dependency rules as tests and list forbidden APIs in `BannedSymbols.txt` |
| Unused code | optional | **Roslyn + Roslynator** | none | Enable rules such as `IDE0005`, `IDE0051`, `CS0168`, and `RCS1163` |
| Test | **required** | **xUnit.net (v2/v3)** | TUnit, NUnit, MSTest | Add a test project that references the production project |
| Mutation | optional | **Stryker.NET** | none | Pin `dotnet-stryker` in `.config/dotnet-tools.json` |
| Slop | optional | **Native Slop v2** | none | Set thresholds in `[slop.thresholds]`. The scanner runs without the .NET SDK |

The recommended stack omits `ast-grep` because syntax patterns cannot resolve C# types or symbols.
Roslyn analyzers cover rules that need that context, and native Slop v2 covers structural metrics,
clones, and review sites without a separate tool.

## Swift / SwiftPM

| Layer | Requirement | Recommended | Alternatives | Notes |
| --- | --- | --- | --- | --- |
| Format | optional | **Apple `swift format` (Swift 6+)** | SwiftFormat by Nick Lockwood | Commit `.swift-format` for Apple's tool or `.swiftformat` for SwiftFormat |
| Lint | **required** | **SwiftLint** | `swift format lint --strict` | Commit `.swiftlint.yml` to configure SwiftLint rules |
| Typecheck | optional | **SwiftPM** | none | Run `swift build` in Swift 6 language mode for strict concurrency and Sendable checks |
| Architecture | optional | **SwiftPM target boundaries + SwiftLint custom rules** | none | Declare target dependencies in `Package.swift` and add `custom_rules` to `.swiftlint.yml` |
| Unused code | optional | **Periphery** | none | Build the debug index first, then run `periphery scan --format json --skip-build` |
| Test | **required** | **Swift Testing + XCTest** | none | Add a SwiftPM test target and run `swift test` |
| Mutation | optional | **Muter 17** | none | Commit `muter.conf.yml` and pass a separate `--files-to-mutate` for each relevant source file |
| Slop | optional | **Native Slop v2** | none | The scanner runs without Swift installed. Set structural limits in `[slop.thresholds]` |

See [Ecosystems](../../ecosystems.md) for the exact commands, config files, and detection rules
Hookah uses for each tool above.
