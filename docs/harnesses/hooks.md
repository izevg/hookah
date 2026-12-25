# Cross-platform coding agent hooks

Coding agents disagree on hook registration files, stdin JSON schemas, exit codes, and stop-loop guards. Hookah isolates those differences in `crates/harness/src/` behind a single Rust trait so use cases, toolchain detectors, and verdict rules remain identical across every harness.

For exact per-harness events, feedback channels, and blocking limits, see the [Harness compatibility matrix](matrix.md).

## One hexagonal contract

Ten command-hook and plugin adapters implement `Harness` in [`crates/harness/src/protocol.rs`](../../crates/harness/src/protocol.rs):

```rust
pub trait Harness {
    fn parse_event(&self, stdin: &str) -> Result<Parsed, PayloadError>;
    fn render(&self, invocation: &Invocation, outcome: &Outcome) -> Response;
}
```

Antigravity CLI uses its own `Event` enum (`Event::ShellCommand` and a multi-root `PreInvocation` feedback queue) and dedicated CLI handler ([`crates/cli/src/hooks/antigravity.rs`](../../crates/cli/src/hooks/antigravity.rs)). It still feeds the same `CheckEdit` and `CheckSession` use cases and shared shell-guard analyzer.

`parse_event` converts raw stdin JSON into two values:

- `Invocation`: `Start`, `Edit`, `EditBatch`, `Stop { request, already_continuing }`, `ShellCommand`, or `Ignore`.
- `ModelHint`: optional model ID, transcript path, session ID, working directory, and multi-root workspace paths.

`render` translates the use case `Outcome` (`Verdict::Pass`, `Verdict::Fail(Report)`, or `Verdict::Degraded(reason)` plus `Notice` values) into a harness-specific `Response` (`exit_code`, `stdout`, `stderr`).

The shared fail-open helper `blocking_report(outcome)` returns `Some(&Report)` only for `Verdict::Fail`. `Pass` and `Degraded` never block the agent.

## Two integration mechanisms

Hookah groups adapters by how the host agent calls external checks:

1. **Command hooks (`crates/harness/src/hooks/`):** The agent invokes `hookah hook <harness>` as a subprocess, writes the event JSON to stdin, and reads the exit code, stdout, and stderr. This covers Claude Code, Codex CLI, Cursor, Qoder, ZCode, Kimi Code, and Antigravity CLI.
2. **Bundled plugins and extensions (`crates/harness/src/plugins/`):** The agent has an in-process plugin API instead of command hooks. Hookah ships a small script or extension (`hookah plugin <harness>`) that calls `hookah hook <harness>` using a versioned v1 JSON contract (`{"v": 1, "block": bool, "model_text": "...", "user_text": "..."}`). This covers opencode, Hermes Agent, Pi, and OpenClaw.

## Inspecting and setting up hooks

Use `hookah setup` to detect installed agents, preview exact configuration merges, and register hooks safely:

```sh
hookah setup --detect
hookah setup claude --dry-run
hookah setup codex --scope user
hookah setup opencode
```

To feed a real or sample payload through an adapter without running any checks, use `hookah config --hook <harness>`:

```sh
printf '%s\n' '{"conversationId":"s","workspacePaths":["'"$PWD"'"],"modelName":"gemini-4-neon-low"}' \
  | hookah config --hook antigravity
```

This prints the detected event, extracted model identifier and its source (payload, session cache, or transcript), effective config scope, and whether model filtering allows or skips the hook.

## Key protocol differences normalized by Hookah

### Feedback delivery

- **Exit code 2 + stderr:** Claude Code (`PostToolUse` and `Stop`) and Qoder (`Stop`).
- **JSON `decision: block` + `reason` (exit 0):** Codex CLI (`PostToolUse` and `Stop`) and ZCode (`Stop`).
- **JSON `additionalContext` (exit 0, non-blocking):** Qoder (`PostToolUse`), ZCode (`PostToolUse`), and rewrite/shell advisories on Claude Code and Codex CLI.
- **Deferred injection:** Antigravity CLI queues `PostToolUse` feedback and delivers it once on the next `PreInvocation` via `injectSteps`.
- **Follow-up prompt:** Cursor `stop` emits `followup_message`; Antigravity CLI `Stop` emits `decision: continue`.
- **Plain stdout:** Kimi Code `PostToolUse` prints compact findings directly to stdout.
- **Plugin v1 JSON:** opencode, Hermes Agent, Pi, and OpenClaw separate `model_text` (appended tool output or continuation prompt) from `user_text` (toasts, notifications, or logs).

### Stop-loop prevention

Every stop-capable adapter refuses to block twice in a row on the same failing state:

- Claude Code, Codex CLI, Qoder, and ZCode read `stop_hook_active` from the payload.
- Cursor checks `loop_count > 0`.
- Antigravity CLI stores a per-prompt continuation claim and resets it on a clean stop.
- Hermes Agent checks `bool(attempt)` from `pre_verify`.
- opencode, Pi, and OpenClaw track active `continuing` state inside the plugin.
- Kimi Code omits the stop phase altogether because its upstream `Stop` hook provides no loop guard.

### Shell-bypass guard

When an agent edits a supported source file through a shell command (`cat > file.rs`, `sed -i`, `python3 -c`, `git apply`, PowerShell `Set-Content`), file-edit hooks do not fire. The 10 `Harness` trait adapters route shell events to `Invocation::ShellCommand`, and Antigravity CLI routes them to `Event::ShellCommand` in its dedicated CLI handler ([`crates/cli/src/hooks/antigravity.rs`](../../crates/cli/src/hooks/antigravity.rs)). All 11 harnesses feed the shared shell-guard analyzer and emit a single-line non-blocking advisory via `shell_response` or `post_tool_advisory` telling the agent to run `hookah check`. Shell events never run checks and never block. See [Shell guard](../shell-guard/index.md).

### Model filtering

If `models` is configured in `.hookah.toml` or user config, Hookah checks `ModelHint` before invoking toolchains. Harnesses that omit model metadata from hook payloads (currently Kimi Code, Qoder, and ZCode) skip checks when `models` is restricted. See [Configuration](../configuration.md#filtering-by-model-models).

## Limitations

- Hookah cannot grant stronger blocking semantics than the host agent's hook API provides.
- Hooks run on a cold binary start; heavy checks such as tests and mutation testing belong at `stop`, not `edit`.
- Plugin-based harnesses require re-running `hookah setup <harness>` after upgrading Hookah if a plugin updates its event subscriptions.
- Manual `hookah check` bypasses `models` filtering and shell guard so developers and CI can run the same verification pipeline directly.
