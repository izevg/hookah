# Demo: Your agent says it's done. Is it?

A coding agent can write a green unit test that leaves boundary bugs untested. This demo runs a
small, zero-dependency Rust crate (`samples/demo/fixture`) through `cargo test`, then sends the
exact same change into `hookah hook claude` as a Claude Code `Stop` event with `cargo-mutants`
enabled, and finally re-runs the stop hook after adding boundary assertions.

All logs shown below are real outputs captured by `samples/demo/run-demo.sh --save-logs` and
checked into [`samples/demo/logs/`](../../samples/demo/logs/). Temporary directory paths are
normalized to `<demo-root>`.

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
        assert_eq!(discount_percent(0, 0), 0);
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
    assert_eq!(discount_percent(25_000, 24), 10);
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
    Finished `test` profile [unoptimized + debuginfo] target(s) in 0.19s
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

Adding exact boundary and single-condition cases to `eligible_order_gets_discount` fixes all three
gaps:

```rust
#[test]
fn eligible_order_gets_discount() {
    assert_eq!(discount_percent(25_000, 24), 10);
    assert_eq!(discount_percent(10_000, 12), 10);
    assert_eq!(discount_percent(9_999, 12), 0);
    assert_eq!(discount_percent(10_000, 11), 0);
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

## Deterministic hook run vs live agent recording

The logs above come from `samples/demo/run-demo.sh`, which drives `hookah hook claude` directly
with a deterministic `Stop` JSON payload. This page does not include a fabricated agent
transcript.

To record a live interactive session with a local coding agent:

1. Copy `samples/demo/fixture/` into a temporary Git repository and run `git init && git add -A && git commit -m pristine`.
2. Install `hookah` hooks for your chosen agent harness in that temporary repo.
3. Start recording with `asciinema rec demo.cast` (or your preferred terminal recorder).
4. Prompt the agent to add unit tests for `discount_percent` inside `#[cfg(test)]` in `src/lib.rs`, and observe the stop hook output when the agent tries to finish with weak assertions.
5. Stop the recording and publish the raw cast or transcript alongside the exact model name, harness version, and `hookah --version`.
