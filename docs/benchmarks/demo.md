# Demo: Your agent says it's done. Is it?

A coding agent can write a green unit test that leaves boundary bugs untested. This demo runs a
small, zero-dependency Rust crate (`samples/demo/fixture`) through `cargo test`, then sends the
exact same change into `hookah hook claude` as a Claude Code `Stop` event with `cargo-mutants`
enabled, and finally re-runs the stop hook after adding boundary assertions.

All logs shown below are real outputs captured by `samples/demo/run-demo.sh --save-logs` and a real
two-pass local coding agent run (`agy 1.6.4`, model `gemini-helium-high`, `hookah 0.7.2`,
`cargo-mutants 27.1.0`), checked into [`samples/demo/logs/`](../../samples/demo/logs/). Temporary
directory paths are normalized to `<demo-root>`.

<img src="../assets/demo-mutation-preview.png" width="960" height="540" alt="Static preview of Hookah Stop hook catching three surviving boundary mutants in discount_percent and exiting 2">

<details>
<summary>Play animated terminal walkthrough (GIF, 15.9s)</summary>

<img src="../assets/demo-mutation-loop.gif" width="960" height="540" loading="lazy" alt="Animated walkthrough of cargo test passing on a weak test, Hookah blocking with three surviving boundary mutants, and passing exit 0 after boundary tests are added">

[Open demo-mutation-loop.gif directly](../assets/demo-mutation-loop.gif) (collapse this section to stop playback).

</details>

Both images are generated directly from `samples/demo/logs/*.log` by
[`samples/demo/render-gif.py`](../../samples/demo/render-gif.py) (`960x540`, `60` frames, `15.88s`,
`73.8 KB` GIF, `39.7 KB` PNG preview, flat dark-slate palette with no window chrome). Showing a
static PNG on load with a collapsed `<details>` disclosure avoids autoplaying a looping animation
longer than 5 seconds and respects users who prefer reduced motion.

## Fixture

`samples/demo/fixture/src/lib.rs` defines one pricing helper and one starter test:

```rust
pub fn discount_percent(order_cents: u64, loyalty_months: u32) -> u8 {
    if order_cents < 10_000 || loyalty_months < 12 {
        0
    } else {
        10
    }
}

#[cfg(test)]
mod tests {
    use super::discount_percent;

    #[test]
    fn small_new_order_gets_no_discount() {
        let actual = discount_percent(0, 0);
        assert_eq!(actual, 0);
    }
}
```

Orders of at least 10,000 cents from accounts at least 12 months old receive `10`. Every other
order receives `0`.

## Step 1: Without hookah (`cargo test` passes)

The change adds a single test inside `#[cfg(test)]` that checks only an interior point far from
both thresholds:

```rust
#[test]
fn eligible_order_gets_discount() {
    let actual = discount_percent(25_000, 24);
    assert_eq!(actual, 10);
}
```

Running `cargo test` passes and exits `0`. Captured output from
[`without-hookah.log`](../../samples/demo/logs/without-hookah.log):

```text
command: cargo test
exit: 0
--- stdout

running 2 tests
test tests::eligible_order_gets_discount ... ok
test tests::small_new_order_gets_no_discount ... ok

test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s


running 0 tests

test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

--- stderr
   Compiling demo-fixture v0.1.0 (<demo-root>)
    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.23s
     Running unittests src/lib.rs (target/debug/build/demo-fixture/4f7f9e4d67266065/out/demo_fixture-4f7f9e4d67266065)
   Doc-tests demo_fixture
```

Because both inputs sit far from `10_000` and `12` and both conditions evaluate the same way in
each test (`false || false` in one, `true || true` in the other), neither the boundary operators
nor the `||` operator are exercised.

## Step 2: With hookah stop hook (surviving mutants caught)

Because the diff edits only lines inside the inline `#[cfg(test)]` module, `hookah` classifies
`src/lib.rs` as a test edit and runs `cargo-mutants` scoped to `src/lib.rs`. Captured output from
[`with-hookah-caught.log`](../../samples/demo/logs/with-hookah-caught.log):

```text
command: hookah hook claude (Stop payload)
exit: 2
--- stdout
--- stderr
hookah: 3 problems. Fix before finishing.
src/lib.rs:6: [mutation] mutant survived: replace < with <= in discount_percent
src/lib.rs:6: [mutation] mutant survived: replace < with == in discount_percent
src/lib.rs:6: [mutation] mutant survived: replace || with && in discount_percent
```

`hookah` exits `2` and prints three compact lines identifying the exact line and surviving
mutants instead of raw `cargo-mutants` logs.

## Step 3: After adding boundary assertions

Adding three separate single-Act boundary tests inside `#[cfg(test)]` fixes all three gaps:

```rust
#[test]
fn eligible_order_gets_discount() {
    let actual = discount_percent(25_000, 24);
    assert_eq!(actual, 10);
}

#[test]
fn exact_minimum_order_and_loyalty_gets_discount() {
    let actual = discount_percent(10_000, 12);
    assert_eq!(actual, 10);
}

#[test]
fn order_below_minimum_gets_no_discount() {
    let actual = discount_percent(9_999, 12);
    assert_eq!(actual, 0);
}

#[test]
fn loyalty_below_minimum_gets_no_discount() {
    let actual = discount_percent(10_000, 11);
    assert_eq!(actual, 0);
}
```

Re-running the Claude Code `Stop` payload passes and exits `0`. Captured output from
[`with-hookah-fixed.log`](../../samples/demo/logs/with-hookah-fixed.log):

```text
command: hookah hook claude (Stop payload)
exit: 0
--- stdout
--- stderr
```

## Reproduce locally

Prerequisites: Rust toolchain (or `mise install`), `cargo-mutants`, and `hookah`.

```sh
samples/demo/run-demo.sh
```

To regenerate the checked-in logs in `samples/demo/logs/`:

```sh
samples/demo/run-demo.sh --save-logs
```

Set `HOOKAH_BIN=/path/to/hookah` to test a specific binary. The script sets
`HOOKAH_BASELINE_FOREGROUND=1` and `HOOKAH_NO_UPDATE=1`, creates a temporary Git repository,
runs all three steps, and removes the temporary directory on exit.

## Harness blocking semantics

In Claude Code, a `Stop` hook exits `2` with findings on stderr to block completion and return
feedback to the agent. Other harnesses differ: some plugins and non-blocking hooks surface the
same findings as feedback without preventing the turn from ending. See
[docs/setup/agents.md](../setup/agents.md) for each harness's hook contract.

## Real local agent run (`agent-session.log`)

[`agent-session.log`](../../samples/demo/logs/agent-session.log) records a two-pass run of `agy`
(`1.6.4`, model `gemini-helium-high`) against a temporary Git copy of `samples/demo/fixture/`:

In Pass A (without Hookah), `HOOKAH_MODELS=never-match` prevented the user-installed Antigravity
`Stop` hook from firing so the baseline stayed isolated. Prompted to add
`eligible_order_gets_discount` checking `discount_percent(25_000, 24) == 10`, the agent added only
that test, ran `cargo test` (`2 passed; 0 failed`), and exited `0`. Running `hookah hook claude`
with a `Stop` payload against that exact diff exited `2` with the three surviving mutants on
`src/lib.rs:6` (`<` to `<=`, `<` to `==`, `||` to `&&`).

In Pass B (with Hookah feedback), the verbatim `Stop` stderr was sent back to `agy`. The agent
added three boundary tests inside `#[cfg(test)]` without modifying `discount_percent`:

- `exact_minimum_order_and_loyalty_gets_discount`: `(10_000, 12) == 10`
- `order_below_minimum_gets_no_discount`: `(9_999, 12) == 0`
- `loyalty_below_minimum_gets_no_discount`: `(10_000, 11) == 0`

`cargo test` passed (`5 passed; 0 failed`), and re-running `hookah hook claude` with the `Stop`
payload exited `0` with empty stderr.

In an earlier unisolated check where the user-installed Antigravity `Stop` hook remained active,
`agy` automatically entered the fix turn after the first edit and added equivalent boundary tests
to kill all three surviving mutants before finishing in a single prompt.

## Reproduce the preview and GIF

```sh
PYTHONDONTWRITEBYTECODE=1 uv run --with pillow python3 samples/demo/render-gif.py
```

Requires `uv` (to run Pillow without global installs) and `ffmpeg` (`/opt/homebrew/bin/ffmpeg` or
on `PATH`).

## Deterministic hook run vs live agent recording

The deterministic hook logs (`without-hookah.log`, `with-hookah-caught.log`, and
`with-hookah-fixed.log`) come from `samples/demo/run-demo.sh`, which drives `hookah hook claude`
directly with a `Stop` JSON payload. `agent-session.log` records the real `agy 1.6.4` two-pass
transcript verbatim with only the temporary directory path normalized to `<demo-root>`.

To record your own session with another local coding agent:

1. Copy `samples/demo/fixture/` into a temporary Git repository and run `git init && git add -A && git commit -m pristine`.
2. Install `hookah` hooks for your chosen agent harness in that temporary repo.
3. Start recording with `asciinema rec demo.cast` (or your preferred terminal recorder).
4. Prompt the agent to add unit tests for `discount_percent` inside `#[cfg(test)]` in `src/lib.rs`, and observe the stop hook output when the agent tries to finish with weak assertions.
5. Stop the recording and publish the raw cast or transcript alongside the exact model name, harness version, and `hookah --version`.
