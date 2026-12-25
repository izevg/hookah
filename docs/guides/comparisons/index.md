# Comparing verification approaches for AI coding agents

Hookah sits between prompt instructions and CI pipelines. It does not replace CI, pre-commit checks, or security sandboxes; each layer handles a different point in the lifecycle with different speed and enforcement guarantees.

## Side-by-side comparison

| Approach | When feedback arrives | Scope of checks | Baseline filtering | Multi-harness support | Hard enforcement guarantee |
| --- | --- | --- | --- | --- | --- |
| **Hookah hooks** | After each edit (`edit`) and at turn end (`stop`) | Changed files, related light tests, test-gated mutants, architecture, unused code, native slop | Yes (session snapshot) | 11 harnesses behind one binary (`crates/harness/src/`) | Depends on harness API; pair with CI |
| **CI-only pipelines** | After push / PR creation | Full suites, integration, E2E, full mutation, security scans | Usually diff/PR based (varies) | Harness-independent | Strong (required branch check) |
| **Custom harness shell scripts** | Same events as Hookah (if wired manually) | Whatever the script invokes | Must build and maintain yourself | One harness per script | Depends on harness API and script correctness |
| **Prompt rules (`AGENTS.md`, `CLAUDE.md`)** | Before generation (probabilistic) | Guidance only | No | Text works across tools | None (model can skip or misread commands) |
| **Pre-commit hooks** | At `git commit` | Usually staged files (format, lint) | Rarely | Harness-independent | Bypassable (`--no-verify`) and runs after the agent finishes editing |
| **Single-ecosystem linters** | Manual run or editor plugin | One language or tool family | Tool-dependent | Needs per-harness wiring | Manual or editor-only |

## Detailed tradeoffs

### Hookah vs CI-only pipelines

CI pipelines are the authoritative merge gate: they run on clean runners, execute full integration and E2E suites, and do not depend on an agent's hook API. Their downside for agent loops is feedback delay. An agent can finish an entire multi-file edit, introduce lint and boundary errors early, and only learn after pushing.

Hookah runs the same project tools locally during `edit` and `stop` with compact, baseline-filtered output. In the [1.06M SLOC benchmarks](../../benchmarks/index.md), scoped stop checks reduced local wait times by 24.9x to 394x versus full offline suites on Python, Java, and Rust projects measured on one workstation. Those benchmarks measure local latency and output compaction, not whether scoped checks catch every defect CI would catch. Use both: Hookah inside the loop, CI (optionally including `hookah check --changed --strict --json`) on every pull request.

### Hookah vs custom harness shell scripts

A short shell hook works when one team uses one agent and one linter. Maintenance grows quickly when you add:

- Multiple harnesses with incompatible stdin schemas, exit codes, and stop-loop guards.
- Session baselines so pre-existing lint errors do not drown new edits.
- Output parsing and compaction so raw logs do not flood the model context window.
- Shell-bypass advisories when an agent writes source files via terminal commands.
- Process-tree timeout killing on Unix and Windows so hung test runners never stall sessions.

Hookah encapsulates those behaviors in one static Rust binary. Custom scripts still make sense for one-off repository-specific checks that Hookah does not detect.

### Hookah vs prompt-only rules (`CLAUDE.md`, `AGENTS.md`)

Prompt instructions document conventions, architecture rules, and commit policies. They remain essential for human and agent alignment, including telling agents which patterns to write before editing. However, prompts are advisory: models can forget to run a check, miss a tool flag, or report success after running only a subset of tests. Hookah executes the configured tools deterministically and reports real findings back through the harness.

### Hookah vs pre-commit hooks

Pre-commit hooks run at commit time, after the agent has already written code and possibly moved on. They work well as a local commit check for human developers and remain compatible with Hookah. They do not give per-edit feedback, do not track session baselines across multiple agent turns, and do not trigger stop-phase related tests or test-gated mutation runs.

### Hookah vs single-ecosystem linters

Hookah does not replace Ruff, ESLint, Biome, Clippy, Checkstyle, PHPStan, or pytest. It calls the tools your project already configures and normalizes detection, output compaction, baselines, and harness protocols across Rust, Node (TypeScript/JavaScript), Python, Java, and PHP. The one built-in analyzer is [sloppiness analysis](../../slop/index.md), which runs purely in Rust without starting a compiler or runtime.

## What Hookah does NOT replace

- **CI merge gates:** Full test suites, integration tests, E2E suites, container-backed tests, and branch protection.
- **Security sandboxes:** Container isolation, credential protection, egress filtering, or permission boundaries. Hookah checks code quality and architecture, not runtime security.
- **Code review:** Design judgment, product requirements, and subtle correctness defects outside automated checks.
