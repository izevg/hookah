# Shell guard

Coding agents occasionally bypass their file-edit tools (`Edit`, `Write`, `apply_patch`) and modify
source files through a shell command instead — for example with `cat <<'EOF' > src/lib.rs`,
`sed -i`, `python3 -c`, or `git apply`. Because those writes go through the terminal tool rather
than the file-edit tool, the agent's edit hooks never fire and formatting, lint, typecheck, and
slop checks are silently skipped.

**Shell guard** closes that gap. Whenever a shell tool finishes, hookah inspects the command text
in pure Rust without running any checks or blocking the turn. If the command explicitly writes to a
supported source file, hookah returns a single-line model advisory telling the agent to run
`hookah check` manually and use the file-edit tool next time.

## How it works

1. **Text-only inspection.** The guard lexes and parses the completed shell command string in
   memory. It performs no filesystem I/O, spawns no subprocesses, and executes no linters or tests.
   Typical latency is under **20 µs**, so ordinary terminal commands (`git status`, builds, tests)
   pay effectively zero overhead.
2. **Strict source-file filtering.** Only explicit writes targeting a supported source extension
   trigger the guard. Documentation, Markdown, prose, and configuration files are ignored.
3. **Single-line non-blocking advisory.** Shell guard never exits non-zero and never blocks the
   agent. When a bypass is detected, it emits a single-line advisory on the harness's model-context
   channel:

```text
[hookah] Caught you dodging the file-edit tool via shell on src/lib.rs. Because you bypassed the write tool like a coward, hookah did NOT check your changes — so NOW run 'hookah check src/lib.rs' BY HAND and fix EVERY SINGLE FINDING yourself. Use the edit tool next time.
```

- For **1 to 3** targeted source files, the advisory names each file (relativized against the
  project root) and prints the exact `hookah check <files...>` command.
- For **4 or more** targeted source files, it lists the first three plus `(+N more)` and tells the
  agent to run `hookah check --changed`.

## What it detects

### Supported source extensions

Shell guard flags writes to files matching any of hookah's supported source languages
(case-insensitive):

| Ecosystem | Extensions |
| --- | --- |
| Rust | `.rs` |
| TypeScript / JavaScript | `.ts`, `.tsx`, `.mts`, `.cts`, `.js`, `.jsx`, `.mjs`, `.cjs` |
| Python | `.py`, `.pyi` |
| Java | `.java` |
| PHP | `.php`, `.phtml` |

### Detected write vectors

| Category | Commands and forms |
| --- | --- |
| Shell redirects and streams | `>`, `>>`, `>|`, `<>`, `1>`, `&>`, `tee`, `sponge` |
| In-place editors and rewriters | `sed -i`, `perl -i`, `ruby -i`, `awk`/`gawk -i inplace`, `sd` (without `-p`/`--preview`), `ruplacer --go`, `fastmod`, `comby -i`/`-in-place`, `ast-grep`/`sg -U`/`--update-all`, `ed`, `ex`, `vim`, `nvim` |
| Inline interpreter writes | `python`/`python3` (`open(..., 'w')`, `Path(...).write_text`/`write_bytes`, `shutil.copy*`/`move`, `os.replace`/`rename`), `node`/`bun`/`deno` (`writeFileSync`, `writeFile`, `appendFile*`, `createWriteStream`, `writeTextFile*`, `Bun.write`), `php` (`file_put_contents`, `fwrite`, `fopen(..., 'w')`), `ruby` (`File.write`, `File.binwrite`, `IO.write`, `File.open(..., 'w')`) via `-c`/`-e`/`-r`, heredocs, or piped stdin |
| Transfers, downloads, and patches | `cp`, `mv`, `install`, `rsync`, `dd of=`, `truncate`, `curl -o`, `wget -O`, `patch`, `git apply` |
| Nested shells and PowerShell | Recursive parsing (up to depth 16) of `sh`, `bash`, `zsh`, `dash`, `pwsh`, `powershell` (`-c`, `-Command`, heredocs, pipelines, subshells), plus PowerShell `Set-Content`, `Add-Content`, `Out-File`, `sc`, `ac`, `[IO.File]::WriteAllText`, and `[IO.File]::AppendAllText` |

### What it intentionally ignores

To keep false positives near zero, the guard never flags:

- **Non-code files:** `.md`, `.txt`, `.toml`, `.json`, `.yaml`, `.yml`, `.xml`, `.env`, lockfiles,
  and any other extension outside the table above.
- **Read-only commands:** `cat`, `rg`, `grep`, `git diff`, `sed` without `-i`, `python -c` opening
  a file in read mode, `sd --preview`, `ruplacer` without `--go`, `Set-Content -WhatIf`, and
  `-Stream` alternate data streams.
- **Dynamic or ambiguous targets:** unresolved shell variables (`$TARGET`, `~/...`), globs
  (`src/*.rs`), device paths (`/dev/null`, `/dev/...`), and directory targets ending in `/`.

When copying into a directory with `cp`, `mv`, `install`, or `rsync`, use a trailing slash
(`cp src/a.rs backup/`) or an explicit target-directory flag (`-t`/`--target-directory`) so the
guard identifies the destination as a directory rather than a file.

## Harness support and upgrading

Shell guard works across all 11 supported harnesses: **Claude Code**, **Codex CLI**, **Cursor**,
**Qoder**, **ZCode**, **Kimi Code**, **Antigravity CLI**, **opencode**, **Hermes Agent**, **Pi**,
and **OpenClaw**.

If you already had hookah configured before `v0.7.0`, updating the binary alone does not update
your existing harness hook matchers or bundled plugins. After upgrading `hookah`, re-run setup for
your harness so the shell hook is registered:

```sh
hookah update                       # upgrade the hookah binary
hookah setup <harness>              # add --scope user if configured globally
```

Then restart your harness (and approve updated hooks if prompted, for example `/hooks` in Claude
Code or Codex CLI). Setup merges cleanly into existing settings and leaves non-hookah entries
untouched.

## Configuration

Shell guard is **enabled by default** and applies independently of `models` filtering.

To disable it for a repository, a local clone, or every project of a user, add `[shell_guard]` to
`.hookah.toml`, `.hookah.local.toml`, or the user config (`~/.config/hookah/config.toml` on
Linux/macOS, `%APPDATA%\hookah\config.toml` on Windows):

```toml
[shell_guard]
enabled = false
```

The `HOOKAH_SHELL_GUARD` environment variable takes highest priority:

- `off`, `0`, or `false` disables the guard for that process.
- `on`, `1`, or `true` enables it even if a config file disables it.

Precedence from highest to lowest:

1. `HOOKAH_SHELL_GUARD` environment variable
2. `<project root>/.hookah.local.toml`
3. `<project root>/.hookah.toml`
4. User config (`~/.config/hookah/config.toml` / `%APPDATA%\hookah\config.toml`)
5. Built-in default (`enabled = true`)

See [Configuration](../configuration.md#shell-guard) for the full configuration file reference.
