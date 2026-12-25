# Architecture enforcement in AI-generated changes

Coding agents frequently satisfy unit tests and linters while adding illegal cross-layer imports, circular dependencies, or dead exports left behind during a refactor. Hookah runs the architecture and unused-code analyzers your project already configures directly inside its hooks.

For exact commands, flags, and timeouts per tool, see [Ecosystems](../ecosystems.md).

## Supported architecture and unused-code tools

| Ecosystem | Architecture tool | Unused-code tool (stop only) | Detection trigger |
| --- | --- | --- | --- |
| TypeScript / JavaScript | `dependency-cruiser` | `knip` | `.dependency-cruiser.{js,cjs,mjs,json}`; `knip` declared and installed |
| Python | `import-linter` (`lint-imports`) | `unref` (preferred) or `vulture` | `[tool.importlinter]` / `.importlinter` / `setup.cfg`; `[tool.unref]` or `[tool.vulture]` |
| Java (Maven, Gradle) | ArchUnit (runs with tests) | n/a | Ordinary JUnit tests under `src/test/java/` |
| PHP (Composer, Mago) | `mago guard`, Deptrac | Psalm (`--find-dead-code`) or ShipMonk via PHPStan | `[guard]` in `mago.toml`, `deptrac.{yaml,yml,php}`, `psalm.xml`, `phpstan.neon` |
| Rust | n/a (enforced via workspace crate boundaries) | Compiler warnings via Clippy | `Cargo.toml` workspace dependencies |

## Edit phase vs stop phase placement

Hookah separates fast boundary checks from whole-graph dead-code scans:

- **Edit phase (`architecture`):** `dependency-cruiser` (on the edited file), `import-linter`, `mago guard`, and Deptrac run after file edits where configured. A violation is reported immediately as `path:line: [architecture] from -> to [rule]`.
- **Stop phase (`unused`):** `knip`, `unref`, `vulture`, and separate Psalm unused-code passes build full project import graphs, which takes seconds. They run at `stop` only, never on single edits.
- **ArchUnit (Java):** Because ArchUnit rules are ordinary JUnit tests, they execute alongside related light tests at `stop`.

## Example output

A broken `import-linter` contract in Python produces a single compact finding:

```text
src/shop/domain/cart.py:2: [architecture] shop.domain.cart -> shop.infra.db [Domain must not import infra]
```

A new unused export reported by Knip in TypeScript drops column noise and omits positions inside the message so baselines remain stable across line shifts:

```text
src/money.ts:5: warning: unused export: format [exports]
```

## How baselines keep whole-graph checks light

Whole-graph tools (`knip`, `unref`, `vulture`, `lint-imports`) cannot always be restricted to a single edited file. Hookah keeps their output focused through the session baseline:

- With a ready session baseline, only violations **new since session start** are reported, anywhere in the project. For example, deleting the last import of a dependency in `src/a.ts` reports the newly unused dependency in `package.json`.
- Without a ready baseline, warnings are filtered to changed lines and changed files, while errors are still reported.
- In Node workspaces, `knip` runs from the workspace root with `--workspace <package dir>` so cross-package imports are seen accurately.

## Limits and caveats

- **Whole-graph latency:** On large TypeScript projects, `tsc`, `knip`, and `dependency-cruiser` still pay their graph-build cost during `stop` (in [Benchmarks](../benchmarks/index.md), Service Pair B and Polyglot Monorepo C TS stop phases took about 23 s compared with 35 to 44 s for full naive runs).
- **PHP `mago guard`:** Hookah runs an already provisioned native Mago binary directly and never downloads it via Composer.
- **Python `import-linter`:** In `src/` layouts, Hookah sets `PYTHONPATH=src` automatically. Other import paths must already be importable in the project environment.
- **Rust layering:** Hookah has no separate Rust architecture tool. Enforce dependency direction with separate Cargo crates (as Hookah itself does: `domain`, `application`, `slop`, `adapters`, `harness`, `setup`, `cli`) so `rustc` rejects invalid imports.
- **Non-blocking degradation:** If a config file like `knip.json` is malformed or a tool fails without a readable report, Hookah degrades with a warning instead of blocking the agent.
- **Not a security boundary:** Architecture checks catch module-dependency drift, not runtime isolation, SSRF, credential exposure, or sandbox escapes.

## Source references

- Node adapter (`depcruise`, `knip`): [`crates/adapters/src/ecosystems/node/`](../../crates/adapters/src/ecosystems/node/)
- Python adapter (`import-linter`, `unref`, `vulture`): [`crates/adapters/src/ecosystems/python/`](../../crates/adapters/src/ecosystems/python/)
- PHP adapter (`mago guard`, Deptrac, Psalm): [`crates/adapters/src/ecosystems/php/`](../../crates/adapters/src/ecosystems/php/)
- Full tool detection table: [`docs/ecosystems.md`](../ecosystems.md)
