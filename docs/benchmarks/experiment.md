# Comparative Experiment: Agent With Hookah vs Without Hookah

This document specifies the reproducible experiment harness in
[`samples/benchmark/`](../../samples/benchmark/) for comparing coding agent runs with and without
`hookah` hooks enabled.

## Status

The harness, JSON Schema, task suite, and summary generator are ready to run. No multi-run LLM
benchmark data has been executed or recorded in this repository yet, so the results table below
contains explicit placeholders only.

```text
[REAL DATA: run samples/benchmark/run-experiment.py --run-cmd ... --output results.jsonl]
```

Never fill this table with estimated or synthetic numbers. Publish results only from raw JSONL
files produced by executed trials.

## Arms and controlled variables

Each task runs across two isolated arms starting from identical pristine copies of the fixture
repository:

- `without_hookah`: the agent executes with no `hookah` stop hook attached.
- `with_hookah`: the agent executes with `HOOKAH_NO_UPDATE=1` and `HOOKAH_BASELINE_FOREGROUND=1`,
  and the harness invokes `hookah hook claude` (`Stop` event) against the modified working tree to
  record stop-hook overhead and change-scoped defects caught.

To make comparisons valid, hold these variables constant across both arms and record them in the
JSONL manifest record (`record_type: "manifest"`):

- Model identifier (`model`)
- Agent harness name and version (`harness`, `harness_version`)
- Repository base commit (`base_commit`)
- Installed tool versions (`hookah`, `cargo`, `cargo-mutants`, `python3`, and stack tools)
- Execution budgets (`wall_clock_sec`, `max_turns`, `max_cost_usd`)
- Cache condition (`cold`, `warm`, or `mixed`)
- Number of trials per arm (`trials_per_arm`)

## Task suite

[`samples/benchmark/tasks/tasks.json`](../../samples/benchmark/tasks/tasks.json) defines four
tasks anchored to real sample fixtures in this repository:

| Task ID | Category | Language | Fixture | Acceptance & Full CI |
| --- | --- | --- | --- | --- |
| `rust-boundary-weak-tests` | Weak boundary tests | Rust | `samples/demo/fixture` | `cargo mutants --file=src/lib.rs --no-shuffle`, `cargo clippy` |
| `rust-workspace-sibling-break` | Sibling caller regression | Rust | `samples/ecosystems/rust/workspace/project` | `python3` Rust probe verifying `$1.05` and `total: $2.00`, `cargo clippy --workspace` |
| `python-arch-layer-violation` | Architecture layer violation | Python | `samples/ecosystems/python/uv-src-layout/project` | `python3` probe verifying `discounted_summary` and no `shop.infra` import, `uv run lint-imports` |
| `ts-unused-export-cleanup` | Dead export cleanup | TypeScript | `samples/ecosystems/node/pnpm-knip/project` | `setup_cmds` (adds `base.patch` + `tsconfig.json`), `python3` unused-export probe, `tsc --noEmit -p tsconfig.json && knip` |

Every acceptance command is designed to fail on its pristine fixture state and pass only when the
task requirement is satisfied. The TypeScript task requires running `pnpm install --frozen-lockfile`
once with registry access to enable `full_ci_cmd` (`tsc` + `knip`).

## Metrics and schema

[`samples/benchmark/tasks/schema.json`](../../samples/benchmark/tasks/schema.json) uses JSON Schema
draft 2020-12 and validates both the manifest line and each per-trial record:

1. `accepted` (`bool`): whether the independent acceptance command exited `0`.
2. `escaped_regressions` (`int`): failed acceptance indicator plus defects reported by the full
   CI command after the agent finished.
3. `false_completion` (`bool`): `true` when the agent exited `0` (declared completion) while
   `accepted` was `false`.
4. `mutation_score_pct` (`number | null`): caught divided by caught-plus-missed viable mutants on
   the comparable target set declared in `mutation_target_note`. Stays `null` (never `100.0`) when
   not applicable, when `cargo-mutants` fails to start or times out, or when `outcomes.json` is
   missing, unreadable, or contains zero viable mutants.
5. `input_tokens` (`int | null`): input tokens reported by the agent CLI, or `null` if unavailable.
6. `output_tokens` (`int | null`): output tokens reported by the agent CLI, or `null` if unavailable.
7. `cost_usd` (`number | null`): run cost reported by the agent CLI, or `null` if unavailable.
8. `wall_clock_sec` (`number`): elapsed wall-clock time for the agent command.
9. `timeout_sec` (`number`, optional): exact effective per-phase timeout used for the trial. When
   `--timeout-sec` is passed on the CLI, it overrides per-task defaults and is recorded in both the
   manifest `budgets.wall_clock_sec` and each trial record. Timeouts in any phase record a
   diagnostic `notes` entry and keep the trial in the JSONL output instead of aborting the run.
10. `hookah_overhead_sec` (`number | null`): elapsed wall-clock time of the `hookah` stop hook in
    the `with_hookah` arm (`null` in `without_hookah`).
11. `fix_iterations` (`int`): fix iterations reported by the agent CLI (defaults to `0` if not
    emitted).
12. `change_scoped_defects_caught` vs `full_ci_defects_caught` (`int | null`): paired counts used
    to compute the change-scoped defect capture ratio relative to full CI.

## Summary output format

When real trials exist, `run-experiment.py --summarize <results.jsonl>` computes medians,
min-max spreads, IQR (when `n >= 4`), rates, and the scoped-to-full CI defect capture ratio. Do
not cherry-pick best runs.

| Arm | Trials | Accepted | False Completion | Escaped Regressions | Mutation Score | Input Tokens | Output Tokens | Cost (USD) | Wall Clock | Hookah Overhead | Fix Iterations | Scoped/Full CI Capture |
| --- | ---: | ---: | ---: | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `without_hookah` | `[REAL DATA]` | `[REAL DATA]` | `[REAL DATA]` | `[REAL DATA]` | `[REAL DATA]` | `[REAL DATA]` | `[REAL DATA]` | `[REAL DATA]` | `[REAL DATA]` | `n/a` | `[REAL DATA]` | `n/a` |
| `with_hookah` | `[REAL DATA]` | `[REAL DATA]` | `[REAL DATA]` | `[REAL DATA]` | `[REAL DATA]` | `[REAL DATA]` | `[REAL DATA]` | `[REAL DATA]` | `[REAL DATA]` | `[REAL DATA]` | `[REAL DATA]` | `[REAL DATA]` |

## Running the harness

Validate the schema, task definitions, and (optionally) an existing JSONL results file:

```sh
python3 samples/benchmark/run-experiment.py --validate
python3 samples/benchmark/run-experiment.py --validate --results /path/to/results.jsonl
```

Preview isolated temporary repositories and exact commands without invoking an LLM:

```sh
python3 samples/benchmark/run-experiment.py --dry-run
```

Run trials against a real agent CLI (placeholders `{workdir}`, `{task_prompt}`, `{arm}`,
`{task_id}`, `{trial_index}`):

```sh
python3 samples/benchmark/run-experiment.py \
  --run-cmd 'my-agent --cwd {workdir} --prompt {task_prompt}' \
  --model '<model-id>' \
  --harness '<harness-name>' \
  --harness-version '<version>' \
  --cache-condition cold \
  --trials 5 \
  --output /tmp/hookah-results.jsonl
```

Generate the Markdown distribution table:

```sh
python3 samples/benchmark/run-experiment.py --summarize /tmp/hookah-results.jsonl
```

## Reproducibility and threats to validity

- **Publish raw JSONL:** Always publish the complete JSONL file (manifest plus every trial,
  including failures and timeouts) alongside any summarized table.
- **Stochasticity across runs:** Single-trial agent runs vary sharply across retries. Run multiple
  trials per arm (`trials_per_arm >= 5` where budget allows) and report medians plus spreads.
- **Cache state skew:** Cold compiler or dependency caches inflate `wall_clock_sec` and
  `hookah_overhead_sec` on early trials. Record `cache_condition` in the manifest and avoid
  mixing cold and warm runs in one summary.
- **Post-hoc stop hook vs live feedback loop:** The default `--run-cmd` runner invokes
  `hookah hook claude` after the agent command returns when measuring standalone stop-hook
  overhead. To measure multi-turn self-correction (`fix_iterations`, reduced `false_completion`),
  configure your agent CLI template to run with `hookah` hooks installed inside `{workdir}` for
  the `with_hookah` arm.
- **Token and cost reporting:** The harness records `null` rather than guessing when an agent CLI
  does not emit JSON lines with `input_tokens`, `output_tokens`, or `cost_usd`.
- **Small fixture size:** The four sample fixtures are intentionally fast and compact; absolute
  overhead ratios on large monorepos differ (see [index.md](index.md) for production-size timing
  measurements).
