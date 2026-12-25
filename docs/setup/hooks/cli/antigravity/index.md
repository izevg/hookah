# Antigravity CLI (agy)

Install [Antigravity CLI](https://antigravity.google/docs/cli-features) and put `hookah` on
`PATH`. From the project root, run:

```sh
hookah setup antigravity
hookah setup --detect
```

Restart `agy` and use `/hooks` to inspect the registrations. Setup writes
`.agents/hooks.json` by default. Add `--scope user` to use
`~/.gemini/config/hooks.json`, the global hook file shared by Antigravity surfaces.
Choose one scope per workspace.

## Hook lifecycle

The [Antigravity hook contract](https://antigravity.google/docs/hooks) has four events
that hookah handles, dispatching on `hookEventName` (with field-presence fallback for older
payloads) and falling back to `cwd` when `workspacePaths` has no absolute paths:

- `SessionStart` records the baseline.
- `PostToolUse` runs formatting and lint after successful workspace edits (`write_file`,
  `edit_file`, `write_to_file`, `replace_file_content`, `multi_replace_file_content`) and
  queues a manual-check advisory after detected source writes through `run_command`.
  Artifact writes (`IsArtifact: true` or `ArtifactMetadata`) are ignored.
- `PreInvocation` injects pending edit feedback into the next model call using
  Antigravity's strict `protojson` response shape (`injectSteps` with
  `terminationBehavior: ""`), including which files to re-read after formatting. Each batch
  is delivered once. Setup configures a 10-second timeout so workspace scans fit comfortably
  inside the hook budget.
- `Stop` checks changed files when the turn ends with `fullyIdle: true` and an ordinary
  completion (`NO_TOOL_CALL` or `model_stop`). Findings request a continuation on a fresh
  turn (`continuationActive: false`) and stop without looping when `continuationActive` is
  `true`, printing remaining findings to stderr. Older payloads without
  `continuationActive` fall back to one continuation per prompt.

## Troubleshooting with hook tracing

Set `HOOKAH_HOOK_TRACE` to inspect how `hookah hook antigravity` classifies incoming
payloads without modifying protocol stdout:

- `HOOKAH_HOOK_TRACE=/path/to/trace.jsonl` appends one JSON line per invocation with
  `ts_ns`, `hookEventName`, `event`, `session`, `roots`, `decision`, and `reason`.
- `HOOKAH_HOOK_TRACE=stderr` (or `1`) writes the same JSON line to stderr.

Tracing fails open: if the trace path cannot be opened or written, hook execution and
stdout remain unaffected.

## Manual configuration and removal

To print the manual JSON configuration, run:

```sh
hookah setup antigravity --print
```

Copy the `hookah` group into the hook file. To remove the managed entries, run
`hookah uninstall antigravity` with the same scope you chose at setup.
