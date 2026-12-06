# Benchmarks

Real-world measurements comparing **hookah**'s scoped hook phases against naive full-project
tool runs across **1.06 million SLOC** in four production codebases covering Python,
TypeScript/JavaScript, Java (multi-module Maven), and Rust.

All three enterprise codebases below are **strictly anonymized** (size, stack, test
criticality, and quality-gate baseline only). The fourth codebase is `hookah` itself.

## Executive Summary

| Codebase | Size (SLOC / Files) | Stack & Quality Baseline | Edit Phase (`hookah` vs Naive Lint+Fmt) | Stop Phase (`hookah --changed` vs Full Suite) | `hookah slop` (1 File / Full Repo) |
| --- | --- | --- | --- | --- | --- |
| **Monorepo A** | 458,705 SLOC / 1,858 | Python 3.14 (12-pkg `uv`, ~7.8k offline tests) + TS/React 19; high test criticality (1.7:1 test/prod SLOC) | Py `90 ms` vs `91 ms` (cached Ruff); TS `1.02 s` | Py **`0.38 s`** vs **`149.2 s`** (**394×**) | `6.6 ms` / **`439 ms`** (1,044 kLOC/s) |
| **Service Pair B** | 221,182 SLOC / 2,810 | Python 3.12 + TS/React 19 (~3.7k BE + 604 FE tests); strict 7-kind gate incl. arch, unused & mutants | FE TS **`3.64 s`** vs **`11.83 s`** (**3.2×**) | BE Py **`4.95 s`** vs **`264.6 s`** (**53.5×**); FE `23.0 s` vs `35.5 s` (**1.5×**) | `6.0 ms` / BE `241 ms`, FE `54 ms` |
| **Polyglot Monorepo C** | 303,444 SLOC / 1,885 | Java 17 (9 Maven modules, 2.8:1 test/prod) + Python 3.11 + TS/React 18 | Java `1.60 s`; TS **`1.70 s`** vs **`10.26 s`** (**6.0×**) | Java **`2.87 s`** vs **`71.4 s`** (**24.9×**); Py **`0.39 s`** vs **`139.2 s`** (**356×**); TS `23.0 s` vs `44.0 s` (**1.9×**) | `6.5–8.0 ms` / **`630 ms`** (482 kLOC/s) |
| **`hookah`** (open-source) | 77,672 SLOC / 351 | Rust 7-crate Cargo workspace; `unsafe_code = "forbid"`, 6,222 workspace mutants | **`187 ms`** vs **`674 ms`** (**3.6×**) | Src-only **`4.61 s`** vs **`14.55 s`** (**3.2×**); Scoped mutants **`3.67 s`** vs **`360 s`** 1-crate (**98×**) | `6.6 ms` / **`78 ms`** (991 kLOC/s) |

## Where Hookah Saves Time (and Tokens)

Hookah does not make underlying compilers or test runners magically faster—it eliminates
**redundant work** on every agent turn through four architectural mechanisms:

1. **Related-test selection at stop (`25×–394×` speedup):** Editing one source file runs only
   the unit tests covering that module (`pytest`, `vitest related`, `mvn -pl <module> -am -Dtest=...`,
   `cargo test -p <crate>`) instead of thousands of unrelated tests across the repository.
2. **Per-file edit scoping (`3.2×–6.0×` speedup on JS/TS/Rust):** Running formatters and linters
   on the single edited file avoids traversing hundreds of untouched files on every edit call.
3. **Test-gated, file-scoped mutation testing (`98×+` speedup):** Mutation testing runs **only**
   when a test file changed, and mutates **only** the covered source file(s)—turning a 6-minute
   single-crate (or >1-hour workspace) mutation sweep into a 3.7-second check.
4. **Compact, baseline-filtered model feedback (`5×–148×` smaller output):** Reporting only new
   findings as `path:line: message` (capped, with `+N more`) prevents raw tool logs from
   flooding the agent's context window.

## Test Bench & Methodology

### Hardware & Software Environment

| Parameter | Value |
| --- | --- |
| Machine | Apple M1 Pro (10 physical cores, 16 GB unified memory) |
| Operating system | macOS 26.5.2 (build 25F84, arm64) |
| Rust toolchain | `rustc 1.100.0` (Cargo workspace release binary) |
| Node.js | `v26.13.1` |
| Java / Maven | OpenJDK `17.0.18` (Temurin), Apache Maven `3.9.6` |
| Python | `3.11` / `3.12` / `3.14` (project-pinned virtualenvs via `uv`) |
| Hookah binary | Release build (`HOOKAH_NO_UPDATE=1`) |

### Experimental Controls

- **Strict sequential isolation:** Benchmarks ran **one codebase at a time** with zero
  concurrent agent workers, builds, or background test jobs.
- **Docker isolation:** All 16 local Docker containers were stopped before measurement began so
  background container CPU/disk activity could not skew timings. Every test suite measured here
  is the project's **offline unit/component/architecture** suite (no container-dependent E2E or
  live DB integration tests). Projects that run Docker-backed integration suites incur additional
  container I/O overhead on top of these baselines.
- **No artificial CPU throttling:** Tools ran with their default concurrency settings (no `-j 1`
  cap) to reflect real developer/agent wall-clock latency.
- **Warmup & aggregation:** Each command ran `1` warmup iteration (reported as **cold**)
  followed by `N = 5` timed runs for fast commands (< 10 s), `N = 3` for medium commands, or
  `N = 2` for multi-minute full suites (`N = 1` for the 6-minute single-crate mutation sweep).
  Tables report the **median** wall-clock time alongside `min–max` / `p95` spread.
- **Deterministic SLOC counting:** Non-blank lines counted across `git ls-files` for supported
  source/test extensions (excluding untracked caches, `node_modules`, `target`, `.venv`, and
  generated build artifacts).
- **Non-destructive stop-phase simulation:** To measure real end-to-end `hookah check --changed`
  behavior without leaving repository mutations, the runner appended one properly formatted
  comment line to a representative production file, timed `hookah check --changed`, and restored
  the exact original bytes (verified by SHA-256 and `git status`).

---

## Detailed Results by Codebase

### 1. Monorepo A — High-Criticality Python + TypeScript Monorepo

- **Scale:** `458,705 SLOC` across `1,858` files (`171,993` production / `286,712` test SLOC;
  `1.7:1` test-to-production ratio).
  - Python: `1,627` files (`447,483` SLOC across 12 `uv` workspace packages, ~7,800 active offline tests).
  - TypeScript / JavaScript: `231` files (`11,222` SLOC, React 19 + Vite + Vitest/Storybook).
- **Quality baseline:** Ruff format & lint, mypy, import-linter, unref, pytest, mutmut, tsc,
  knip, vitest, stryker.

| Measurement | Median | Min – Max | Cold | Speedup |
| --- | ---: | ---: | ---: | ---: |
| Python edit: `hookah check <file>` (package 1) | **90.2 ms** | 89.2 – 93.8 ms | 143 ms | 1.0× |
| Python edit: `hookah check <file>` (432 SLOC) | **90.6 ms** | 90.0 – 91.5 ms | 98 ms | 1.0× |
| Naive Python full format + lint (`ruff`, warm cache) | 91.1 ms | 89.1 – 92.4 ms | 342 ms | — |
| Python stop: `hookah check --changed` (1-file edit) | **378.7 ms** | 370.7 – 381.1 ms | 517 ms | **394×** vs pytest |
| Naive Python full static (`mypy` + `import-linter` + `unref`) | 1.44 s | 1.44 – 1.45 s | 1.95 s | — |
| Naive Python full offline unit suite (`pytest -m 'not integration'`) | 149.20 s | 147.92 – 150.48 s | 145.64 s | — |
| TypeScript edit: `hookah check <file>` | **1.02 s** | 1.02 – 1.06 s | 1.51 s | — |
| TypeScript stop: `hookah check --changed` (1-file edit) | **9.42 s** | 9.42 – 9.44 s | 10.00 s | **1.1×** |
| Naive TypeScript full (`tsc` + `knip` + `vitest`) | 10.38 s | 10.37 – 10.42 s | 12.48 s | — |
| `hookah slop` (1 Python file / 1 large TSX file) | **6.6 ms / 7.7 ms** | 6.3 – 8.4 ms | 15.6 ms | — |
| `hookah slop` (full 459k SLOC repo) | **439.4 ms** | 438.1 – 445.0 ms | 770 ms | **1,044 kLOC/s** |

### 2. Service Pair B — Strict 7-Kind Full-Gate Backend + Frontend

- **Scale:** `221,182 SLOC` across `2,810` files (`124,964` production / `96,218` test SLOC).
  - Backend (Python 3.12): `2,361` files (`165,382` SLOC, ~3,686 offline unit/contract/architecture tests).
  - Frontend (TypeScript 5.9 / React 19): `449` files (`55,800` SLOC, 604 Vitest tests across 82 files).
- **Quality baseline:** All 7 `hookah` check kinds auto-detected on both services (format, lint,
  typecheck, architecture, unused code, related tests, and mutation testing).

| Measurement | Median | Min – Max | Cold | Speedup |
| --- | ---: | ---: | ---: | ---: |
| Backend Python edit: `hookah check <file>` | **753 – 761 ms** | 739 – 834 ms | 5.59 s | — |
| Naive Backend full `ruff format --check && ruff check` | 129.7 ms | 128.1 – 135.1 ms | 284 ms | *(see notes)* |
| Backend Python stop: `hookah check --changed` (1-file edit) | **4.95 s** | 4.84 – 5.08 s | 5.72 s | **53.5×** vs pytest |
| Naive Backend full static (`mypy` + `lint-imports` + `unref`) | 1.23 s | 1.22 – 1.29 s | 1.38 s | — |
| Naive Backend full offline tests (`pytest`, 3,686 tests) | 264.56 s | 263.10 – 269.70 s | 266.33 s | — |
| Frontend TS edit: `hookah check <file>` | **3.64 – 3.71 s** | 3.62 – 3.98 s | 8.41 s | **3.2×** |
| Naive Frontend full format + lint (`prettier` + `eslint`) | 11.83 s | 11.81 – 11.92 s | 11.99 s | — |
| Frontend TS stop: `hookah check --changed` (1-file edit) | **22.97 s** | 22.87 – 23.11 s | 23.42 s | **1.54×** |
| Naive Frontend full check (`npm run check`, all tools) | 35.47 s | 35.35 – 35.90 s | 36.09 s | — |
| `hookah slop` (1 file BE / 1 file FE) | **6.0 ms / 6.0 ms** | 5.9 – 6.3 ms | 14.6 ms | — |
| `hookah slop` (full BE 165k SLOC / full FE 56k SLOC) | **241.4 ms / 53.9 ms** | 237.6 – 243.6 / 53.1 – 54.0 ms | 492 / 60 ms | **685 / 1,034 kLOC/s** |

### 3. Polyglot Monorepo C — Java 17 Multi-Module Maven + Python + TypeScript

- **Scale:** `303,444 SLOC` across `1,885` active-stack files (`107,270` production / `196,174` test SLOC).
  - Java 17 (9 Maven modules): `611` files (`109,376` SLOC; `2.8:1` test-to-prod ratio).
  - Python 3.11: `546` files (`90,674` SLOC; `2.2:1` test-to-prod ratio).
  - TypeScript / React 18: `728` files (`103,394` SLOC; `1.1:1` test-to-prod ratio).
- **Quality baseline:** Maven multi-module reactor (`test-compile`, Checkstyle, Surefire unit
  tests), Ruff + mypy + pytest, Prettier + ESLint + tsc + Vitest.

| Measurement | Median | Min – Max | Cold | Speedup |
| --- | ---: | ---: | ---: | ---: |
| Java edit: `hookah check <file>` (narrow module) | **1.60 s** | — | — | — |
| Java stop: `hookah check --changed` (2-module / 6-module fan-out) | **2.87 s / 2.87 s** | 2.84 – 2.89 s | 2.95 s | **24.9×** vs full reactor tests |
| Naive Java full 9-module `mvn test-compile` | 1.87 s | 1.86 – 1.89 s | — | — |
| Naive Java full 9-module unit suite (`mvn test`) | 71.43 s | 71.1 – 71.8 s | — | — |
| Python edit: `hookah check <file>` | **234.2 ms** | — | — | — |
| Python stop: `hookah check --changed` (1-file edit) | **390.8 ms** | — | — | **356×** |
| Naive Python full (`ruff` + `mypy` + `pytest`) | 139.16 s | 138.90 – 139.65 s | 141.02 s | — |
| TypeScript edit: `hookah check <file>` | **1.70 s** | 1.67 – 2.14 s | 9.00 s | **6.0×** |
| Naive TypeScript full format + lint (`prettier` + `eslint`) | 10.26 s | `4.76 s + 5.50 s` | 11.26 s | — |
| TypeScript stop: `hookah check --changed` (1-file edit) | **23.00 s** | 22.83 – 23.17 s | 23.44 s | **1.91×** |
| Naive TypeScript full (`prettier` + `eslint` + `tsc` + `vitest`) | 43.97 s | sum of 4 tools | 45.74 s | — |
| `hookah slop` (1 file Java / Py / TS) | **8.0 / 6.5 / 7.9 ms** | 6.3 – 8.7 ms | 9.8 ms | — |
| `hookah slop` (full 303k SLOC polyglot repo) | **629.7 ms** | 628.2 – 641.8 ms | 800 ms | **482 kLOC/s** |

### 4. `hookah` — Open-Source Rust Workspace with Heavy Mutation Testing

- **Scale:** `77,672 SLOC` across `351` files (7 Rust crates + TypeScript/Python/Java fixtures),
  **6,222 total workspace mutants** (`hookah-domain` alone has **510** mutants).
- **Quality baseline:** `rustfmt`, `clippy --all-targets -D warnings`, `unsafe_code = "forbid"`,
  `cargo test --workspace`, Rule of Four, and `cargo mutants --in-diff` on PRs.

| Measurement | Median | Details | Speedup |
| --- | ---: | --- | ---: |
| Edit: `hookah check <rs_file>` | **187.4 ms** | Scoped `rustfmt` + crate `clippy` + `slop` | **3.6×** |
| Naive full `cargo fmt --check && cargo clippy --workspace` | 673.5 ms | Whole 7-crate workspace | — |
| Stop (source-only edit): `hookah check --changed` | **4.61 s** | Scoped crate tests; **skips mutation** (no test changed) | **3.2×** |
| Naive full `cargo test --workspace` | 14.55 s | All 7 crates + integration suites | — |
| Stop (test edit): `hookah check --changed` | **14.59 s** | Full stop phase incl. scoped single-file mutants | — |
| Scoped single-file `cargo-mutants` (`-f ecosystem.rs`) | **3.67 s** | What `hookah` targets when 1 module's tests change | **98×** vs 1 crate |
| Whole single-crate `cargo-mutants` (`-p hookah-domain`) | 360.0 s (6m) | 510 mutants tested (461 caught, 47 unviable, 2 timeouts); full workspace has 6,222 mutants | — |
| `hookah slop` (1 Rust file / full 77.7k SLOC workspace) | **6.6 ms / 78.4 ms** | Pure Rust single-pass analyzer | **991 kLOC/s** |

---

## Context & Token Compaction

Agent context is a hard latency and cost multiplier. Hookah parses raw tool output into compact
`path:line: message` entries and caps reports instead of dumping stdout into the conversation.

| Scenario | `hookah` Output (Bytes / Est. Tokens) | Naive Raw Tool Output (Bytes / Est. Tokens) | Reduction |
| --- | ---: | ---: | ---: |
| **Service Pair B — Frontend stop** | **4,565 B** (~1,142 tok) | 677,681 B (~169,421 tok) | **148×** |
| **Polyglot Monorepo C — TS stop** | **5 B** (~2 tok) | 129,077 B (~32,270 tok) | **>25,000×** |
| **Service Pair B — Backend stop** | **5 B** (~2 tok) | 27,712 B (~6,929 tok) | **>5,500×** |
| **Monorepo A — Python stop** | **5 B** (~2 tok) | 9,214 B (~2,304 tok) | **>1,800×** |
| **`hookah` — 1 failing Clippy lint** | **135 B** (~34 tok) | 723 B (~181 tok) | **5.4×** |

*(Token estimates use the standard `ceil(bytes / 4)` approximation.)*

---

## Notes & Threats to Validity

- **Fast Rust-native linters on warm caches:** On Python projects using `ruff` with a warm
  `.ruff_cache`, full-repo `ruff` is already ~90–130 ms. Running `hookah check <file>` on
  Service Pair B (`~753 ms`) includes project discovery, multi-tool check dispatch, and `slop`
  scoring alongside `ruff`. In those projects, hookah's decisive time advantage comes at the
  **stop phase (`53×–394×`)** via related-test selection and baseline-scoped static checks,
  rather than replacing Ruff's own edit speed.
- **Whole-graph stop checks (`tsc`, `knip`, `dependency-cruiser`):** TypeScript projects that
  enable whole-graph architecture or unused-code checks still incur those tools' graph build
  times during the stop phase (`~23 s` vs `35–44 s` naive), while edit-phase hooks remain
  strictly file-scoped (`1.0–3.7 s`, `3.2×–6.0×` faster than full `prettier + eslint`).
- **Mutation extrapolation:** Only a single crate (`hookah-domain`, 510 mutants = 6 minutes) was
  executed in full; the workspace total (6,222 mutants) is reported from `cargo mutants --list`
  rather than running an hour-long baseline.
- **Hardware variance:** Absolute durations depend on CPU core count, SSD throughput, and warm
  compiler/test caches; relative speedup ratios (`hookah` vs naive on the same machine) are
  the primary signal.
