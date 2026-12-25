# Product Demo: Catching Weak Tests at Stop

This directory holds a self-contained Rust fixture and runner that demonstrate why passing unit
tests alone can hide missing boundary assertions, and how `hookah` catches them at the stop hook
using `cargo-mutants`.

Because this directory does not contain `project/` and `scenarios/`, `samples/run.sh` ignores it.

## Layout

- `fixture/`: zero-dependency Rust 2024 library crate (`demo-fixture`) with `discount_percent`.
- `run-demo.sh`: copies `fixture/` into a temporary Git repository and runs three steps:
  1. Adds a weak unit test covering only `(25_000, 24)` inside `#[cfg(test)]` and runs `cargo test`.
  2. Sends a Claude Code `Stop` payload to `hookah hook claude` against the same weak test.
  3. Adds separate single-Act boundary tests for `(10_000, 12)`, `(9_999, 12)`, and `(10_000, 11)` and re-runs the stop hook.
- `logs/`: real captured output from running `run-demo.sh --save-logs` and the real local agent run:
  - `without-hookah.log`
  - `with-hookah-caught.log`
  - `with-hookah-fixed.log`
  - `agent-session.log` (real two-pass `agy 1.6.4` / `gemini-helium-high` session transcript)
- `render-gif.py`: reads `logs/*.log` directly (with zero hardcoded terminal output) and renders
  the static preview `docs/assets/demo-mutation-preview.png` and the animated walkthrough
  `docs/assets/demo-mutation-loop.gif` at `960x540` using Pillow and `ffmpeg`.

## Run it

Prerequisites: Rust toolchain (or `mise install`), `cargo-mutants`, and `hookah` (set `HOOKAH_BIN`
to use a specific binary).

```sh
samples/demo/run-demo.sh
```

Refresh the checked-in logs:

```sh
samples/demo/run-demo.sh --save-logs
```

Re-render the static preview PNG and animated GIF from `logs/` (requires `uv` and `ffmpeg`):

```sh
PYTHONDONTWRITEBYTECODE=1 uv run --with pillow python3 samples/demo/render-gif.py
```

The runner sets `HOOKAH_BASELINE_FOREGROUND=1` and `HOOKAH_NO_UPDATE=1`, normalizes only the
temporary directory path to `<demo-root>`, and leaves all command output intact.

See [docs/benchmarks/demo.md](../../docs/benchmarks/demo.md) for the walkthrough and notes on
recording an interactive coding agent session.
