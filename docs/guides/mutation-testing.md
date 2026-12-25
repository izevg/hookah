# Mutation testing for AI coding agents

Coding agents can satisfy a test suite with assertions that execute changed lines without checking boundary behavior. For example, a test that asserts `is_adult(25) == True` passes for both `age >= 18` and `age > 18`. Mutation testing flips operators, return values, and branches in the code under test and reports every mutant that existing tests fail to catch.

For how this repository mutation-tests itself with `cargo-mutants`, see [Mutation testing of hookah itself](../mutation.md).

## Supported mutation runners

Hookah runs only mutation tools already installed and configured in the project (see [Ecosystems](../ecosystems.md) for exact flags and caveats):

| Ecosystem | Tool | Activation rule | Incremental state | Timeout |
| --- | --- | --- | --- | --- |
| Rust | `cargo-mutants` | `cargo mutants --version` succeeds | `<workspace>/target/hookah-mutants` with `--iterate` | 480 s |
| TypeScript / JavaScript | Stryker | `@stryker-mutator/core` declared and installed | `reports/stryker-incremental.json` with `--incremental` | 480 s |
| Python | `mutmut` (3.x only) | `mutmut` 3 available in project env | `mutants/` cache | 480 s |
| Java (Maven, Gradle) | PIT (`pitest`) | PIT plugin configured (`outputFormats = ["XML"]` in Gradle) | `<module>/target/pit-history.bin` with `withHistory` | 600 s |
| PHP | Infection | `infection.json5` / `infection.json` / `infection.json.dist` + Xdebug or PCOV | Scoped `--filter` targets | Tool default |

Only `Survived` (or `missed`) mutants are reported as blocking findings. `NoCoverage` mutants are omitted in Node and Java because scoped runs deliberately select only related tests and would otherwise flood the report with pre-existing coverage gaps. `Timeout` counts as caught (Node) or a warning (Rust).

## Test-gated and change-scoped selection

Running mutation testing over a whole repository on every edit would stall the agent. In `hookah`, mutation testing follows two domain rules:

1. **Runs only when a light test file changed.** Editing production code alone skips mutation testing at stop. Editing a test file (or, in Rust, lines inside a trailing `#[cfg(test)]` module) triggers mutation testing on the source files covered by that test plus changed sources.
2. **Scoped to mapped files, never the whole repo.**
   - Rust maps `tests/foo.rs` to `src/foo.rs` or `src/foo/mod.rs` (falling back to changed sources, then `src/lib.rs` / `src/main.rs`) and passes `--file=<path>`.
   - Node maps `foo.test.ts` / `foo.spec.ts` and `tests/foo.spec.ts` to sibling or `src/`/`lib/` sources (up to 10 files) and passes `--mutate`.
   - Python maps `test_foo.py` / `foo_test.py` to matching `foo.py` files and passes `<module>.x[_ǁ]*` globs to mutmut 3.
   - Java maps `FooTest` to `Foo` and passes `-DtargetClasses=a.Foo,a.Foo$*` and `-DtargetTests=a.FooTest` on Maven.
   - PHP maps mirrored and importing tests to production files and passes `--filter` to Infection.

Example stop-phase report on a Rust file:

```text
hookah: 9 problems. Fix before finishing.
src/lib.rs:17: [mutation] mutant survived: replace < with <= in clamp
src/lib.rs:17: [mutation] mutant survived: replace clamp -> i64 with 0
src/lib.rs:19: [mutation] mutant survived: replace > with < in clamp
...
```

## Budgets and tuning

By default (`Assist` mode), Hookah skips mutation testing on large changes instead of blocking the agent:

| Variable | Default | Behavior when exceeded |
| --- | --- | --- |
| `HOOKAH_MUTATION_MAX_FILES` | `3` | Skips with `mutation testing skipped: change too large (X files / Y lines, budget F / L)`. Set `0` to disable |
| `HOOKAH_MUTATION_MAX_LINES` | `150` | Same skip notice; counts changed lines versus `HEAD` (new files count their full line count). Set `0` to disable |

Raise budgets for CI or fast workstations:

```sh
HOOKAH_MUTATION_MAX_FILES=8 HOOKAH_MUTATION_MAX_LINES=400 hookah check --changed
```

To make skipped or timed-out mutation checks fail a CI gate unless explicitly waived, enable `[policy] mode = "strict"` and include `"mutation"` in `required_checks` (see [Quality gates](quality-gates.md)).

## Limitations

- Heavy integration, E2E, and browser tests (including Storybook stories) never trigger mutation testing and are never selected as mutation targets.
- `mutmut` 2.x is not supported; projects must use `mutmut` 3.x.
- Infection requires a PHP coverage driver (Xdebug or PCOV).
- Gradle PIT requires `outputFormats = ["XML"]` in the `pitest {}` block, and narrows runs by test selection rather than `targetClasses`.
- Mutation testing requires a green baseline test run; if the baseline tests fail, mutation tools degrade rather than reporting fake survivors.
- Hookah never installs mutation runners. If a runner is missing and the project has tests, Hookah emits a non-blocking `MissingTool` notice with the install hint.

## Measured cost

On `hookah`'s own Rust workspace (`77.7k SLOC`, `6,222` total mutants across 7 crates), a scoped single-file `cargo-mutants` run on `ecosystem.rs` took a median of `3.67 s`, compared with `360 s` (6 minutes) for one full crate (`hookah-domain`, 510 mutants). See [Benchmarks](../benchmarks/index.md#4-hookah--open-source-rust-workspace-with-heavy-mutation-testing).
