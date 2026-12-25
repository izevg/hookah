# Comparative Benchmark Harness

This directory holds the reproducible experiment harness comparing coding agent runs
`without_hookah` versus `with_hookah`. It uses only the Python 3 standard library.

Because this directory does not contain `project/` and `scenarios/`, `samples/run.sh` ignores it.

## Layout

- `tasks/schema.json`: JSON Schema (draft 2020-12) for experiment manifests and per-trial JSONL
  results.
- `tasks/tasks.json`: four benchmark tasks grounded in real sample fixtures in this repository
  (`samples/demo/fixture`, `samples/rust/workspace/project`, `samples/python/uv-src-layout/project`,
  and `samples/node/pnpm-knip/project`).
- `run-experiment.py`: validates tasks and results, prints dry-run plans in isolated temporary
  repositories, executes user-supplied agent CLIs across both arms, and summarizes raw JSONL
  results into Markdown distribution tables.

## Commands

Validate the task list and schema:

```sh
python3 samples/benchmark/run-experiment.py --validate
```

Preview the isolated worktrees and commands without calling a model:

```sh
python3 samples/benchmark/run-experiment.py --dry-run
```

Run trials with your own agent CLI (placeholders: `{workdir}`, `{task_prompt}`, `{arm}`,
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

Summarize raw trial records:

```sh
python3 samples/benchmark/run-experiment.py --summarize /tmp/hookah-results.jsonl
```

The harness never fabricates transcripts, token counts, costs, or benchmark results. Token and
cost fields stay `null` unless the agent CLI emits structured JSON lines containing
`input_tokens`, `output_tokens`, or `cost_usd`.

See [docs/benchmarks/experiment.md](../../docs/benchmarks/experiment.md) for the full protocol,
metrics, and threats to validity.
