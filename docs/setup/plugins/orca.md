# Orca

## Mechanism

[Orca](https://github.com/stablyai/orca) is a desktop orchestrator: it runs coding agents (Claude
Code, Codex, Qoder, Kimi Code, opencode, and others) in managed git worktrees. It has no hook
protocol of its own for `hookah` to speak, so there are two layers, and they do different jobs.

1. **Per-edit feedback comes from the agent Orca hosts.** An agent in an Orca worktree runs its own
   hooks, so `hookah setup <harness>` is all it takes. See the guide of that harness:
   [Antigravity](../hooks/cli/antigravity/index.md), [Claude Code](../hooks/cli/claude-code.md),
   [Codex](../hooks/cli/codex.md), [Qoder](../hooks/cli/qoder.md), [Kimi Code](../hooks/cli/kimi.md),
   [opencode](opencode.md), and [ZCode](../hooks/zcode.md).
2. **The Orca plugin adds what only Orca knows.** It is a small Orca plugin that ships inside the
   `hookah` binary. It never touches your code. It does three things:
   - shows the health of the focused project in a sidebar panel and summarizes checks and diffs
     across local worktrees in the status bar;
   - adds palette commands to check a worktree and to set up hooks for it;
   - suggests hook setup by default and can set up `hookah` right before Orca starts an agent.

The plugin runs the `hookah` binary. It reads saved checks with `hookah status --json`,
detects tools with `hookah detect` and hooks with `hookah setup --detect`, and reads sloppiness
evidence with `hookah slop --json`. **Check** runs `hookah check --changed` and **Setup project hooks**
runs `hookah setup` for the installed agents that need project hooks.

### What it shows

`hookah` records the outcome of each run (an edit hook or a stop hook) per project, in its cache
directory, and `hookah status` reads it back. The plugin asks for it again whenever an agent
finishes a turn, a workspace is created or removed, or the focus moves.

The **status bar** shows the focused worktree's latest check result. Hover for a summary of
check standing, changed file counts, and changed-file sloppiness across local worktrees. The
focused worktree comes first, followed by worktrees with failures or diffs. The tooltip scans
up to 12 local worktrees and fits in 256 characters. Click the status item for a report of all
local worktrees with their branches and up to two active findings per failing worktree.

The **hookah** sidebar follows the focused Orca project and remembers the selected tab for
each workspace. **Check** and **Refresh** act on the worktree shown in the header.

![Hookah sidebar panel inside Orca showing check status, Sloppiness Index, tool health, and navigation tabs](../../assets/panels/orca-overview.png)

| Tab | What it shows |
| --- | --- |
| **Overview** | Latest check and age, sloppiness evidence, tool counts, and agent hook readiness. Tool health is shown by project root. **Branch diff** opens the branch comparison. **Active findings** appears when a check recorded findings or a skip reason, or when reading status or starting a check failed. |
| **Slop** | Switch between **Project**, **Branch**, and **Changed**. Project and Changed show structural limits, duplicated eligible lines, review categories, hotspots, and findings. Branch compares Evidence Vector v2 before and after the branch diff. |
| **Worktrees** | Check status and diff metrics for each local worktree in the focused project. Select a sibling to open its **Overview** and use **Back to focused** to return. |
| **Settings** | Installed agents and their hook status, project hook setup, user hook commands, missing tool install hints, and live plugin settings. |

Tool health uses the latest recorded result and its visible findings. An edit-hook run covers
the edited file. A stop run or **Check** covers changed files. A stop run on a clean tree
records a pass, so a fixed problem disappears once the worktree is checked again.

Structural shows the full measured population beside the subset over a limit. Duplication
shows the share of eligible lines duplicated. Review shows counts and a rate per thousand source lines.
Configured external analyzers appear below the native evidence with their own status,
findings, and health score when reported.

### Branch comparison

Open **Branch diff** from Overview or select **Branch** in Slop. The plugin uses Orca's base
ref when available. Use **Browse branches** and type part of a name, or enter and apply a
base such as `origin/main` or `release/0.9.0` for a
stacked branch or when Orca has no base. The override is saved per worktree. **Reset** returns
to Orca's base. The comparison shows the resolved base ref and merge base SHA.

The sidebar runs [`hookah slop --base REF`](../../slop/index.md#branch-comparison) on the
worktree host, including on paired WSL and SSH hosts. It compares the merge base with HEAD.
Enable **Include uncommitted changes** to add staged, unstaged, and untracked changes. Update
Hookah on that host if its binary does not support `--base`.

The comparison summarizes improvements and regressions, with signed counts and paired
charts for structural limits and duplicated lines. Expand **Metric comparison** and
**Measurement coverage** to inspect the underlying values. **On changed lines** limits target findings to added or modified
lines. **All findings** also shows findings such as warnings on an unchanged function
declaration. Local finding links open the reported line in Orca. Remote findings show
copyable `path:line` locations.

### Palette commands

| Command | What it does |
| --- | --- |
| `hookah: check this worktree` | Runs `hookah check --changed` in the focused worktree in the background, then shows the result as a notification. This is the stop phase: static checks over every changed file, then related tests and mutation testing. |
| `hookah: set up hooks for this worktree` | Writes missing **project** hooks for installed agents that can use them. For Kimi Code and ZCode, it prints the user-scope setup command. |
| `hookah: show local worktree status` | Shows the check and diff report for all local worktrees. The status bar item runs it. |

### Setting hookah up for hosted agents

Setup writes into the repository (`.claude/settings.json`, `.codex/config.toml`, and so on), and
those are usually tracked files, so the plugin never does it unasked. The setting **Hooks for
hosted agents** decides:

| Value | What happens when Orca is about to start an agent in a worktree where `hookah` is not set up for it |
| --- | --- |
| `suggest` (default) | A notification, once per worktree and agent: "hookah is not set up for claude". Nothing is written. |
| `auto` | Runs `hookah setup <agent> --scope project` before agents that can use project hooks start. Kimi Code and ZCode get a notification with the user-scope setup command. |
| `off` | Nothing. |

When an installed agent is missing hooks, the plugin checks which scope the agent can use.
Orca launches the standalone ZCode CLI, which reads user hooks. Run
`hookah setup zcode --scope user` in a terminal, even if ZCode Desktop uses hooks in the same
worktree. The plugin leaves user settings to you. When user hooks are already configured, the
plugin stays silent. When you use `auto` with project hooks, review the project config and choose
whether to commit it or ignore it. Some agents ask you to approve new hooks the first time.

The launch hook only prepares. It never blocks or changes the launch, it passes on any error
(Orca also passes after 2 s), and it never installs anything.

## Setup

Install `hookah` first (see [the install guide](../agents.md)) so that the `hookah` command works
for the account that runs Orca. A desktop app often has a shorter `PATH` than your shell: the plugin
also tries `~/.local/bin/hookah` (and `%LOCALAPPDATA%\hookah\bin\hookah.exe` on Windows), and the
setting **hookah command** takes an absolute path.

Write the plugin's files to a folder, then install it:

```sh
hookah plugin orca --out ~/.hookah-orca-plugin
orca plugin install ~/.hookah-orca-plugin
```

`orca plugin install` lists exactly what the plugin asks for and prints a command with an
`--approve` fingerprint. Read the list, and run that command only if you agree. The plugin asks
for:

| Access | Why |
| --- | --- |
| Run its own code (`trusted-worker`) | It starts the `hookah` binary with your account's access. |
| `workspace:read` | List worktrees and their paths, and know which one is focused. |
| `agent:read` | Learn when an agent finishes a turn, to refresh the status. |
| `notifications:show` | Show the result of a check and the setup notices. |
| `settings:own` | Read and save its five settings. |
| `storage:own` | Save and reset the Git base ref override for each worktree. |

It does **not** ask to type into terminals, launch agents, create or change workspaces, or read
terminal output. It needs Orca `>= 1.4.248`.

To develop or try it without installing, use `orca plugin dev load ~/.hookah-orca-plugin`. After
upgrading `hookah`, write the folder again (`hookah plugin orca --out` replaces only its own files)
and install it again with `orca plugin install`, so plugin and binary match. Files you add to the
folder stay.

### Settings

Edit these in the panel's **Settings** tab or in Orca's native plugin Settings. Changes refresh
the panel and status bar immediately. The hook mode saves on selection. Use **Save command**,
**Save timeout**, **Save WSL distribution**, **Save remote hosts**, or Enter from a field to save
its value.

| Setting | Default | Meaning |
| --- | --- | --- |
| hookah command | `hookah` | The executable. Use an absolute path if Orca cannot find it. |
| Hooks for hosted agents | `suggest` | `suggest`, `auto`, or `off`; see above. |
| Check timeout (seconds) | `300` | How long **hookah: check this worktree** may run, tests included. Accepts whole seconds from 10 to 1800. |
| WSL distribution (paired server) | empty | Optional WSL distribution for a paired Orca Server on Windows, such as `Ubuntu` or `hostId=Ubuntu, otherHost=Debian`. Leave empty to disable the WSL bridge. |
| Remote hosts (SSH mapping) | empty | Optional comma- or semicolon-separated `hostId=sshTarget` mappings for remote servers and SSH hosts, such as `ssh:mybox=dev@mybox.internal, runtime:env1=prod-box`. Leave empty to auto-resolve connected Orca SSH hosts. |

### Remote servers and SSH hosts

When a focused worktree lives on a remote SSH host or a paired Orca environment, the plugin resolves
its transport automatically from `orca host list --json` (cached for 30 seconds with an 8-second
timeout) or from explicit **Remote hosts (SSH mapping)** overrides:

- **Connected SSH hosts (`ssh:*`).** The plugin matches the worktree's `hostId` against connected
  SSH entries in `orca host list --json`, keeps same-host project siblings together, and shows an
  `SSH: <target>` badge in the sidebar header. Disconnected SSH hosts always report an actionable
  diagnostic without spawning `ssh`, even when a target is mapped in **Remote hosts (SSH mapping)**.
- **Paired Orca environments.** When a focused workspace ID is absent from local `workspace.list`
  and is not matched by an explicit WSL host mapping or found in a default WSL distribution, the
  plugin queries `orca worktree list --environment <selector> --json`, keeps only rows owned locally
  by that server, matches strictly by exact workspace ID (never by branch or display name), pairs
  the environment with a connected SSH host of the same name (or an explicit `Remote hosts` mapping
  when no matching SSH host is reported disconnected), and shows a `Remote: <name>` badge.

Remote commands run over non-interactive SSH (`ssh -o BatchMode=yes -o ConnectTimeout=10`) with
OpenSSH connection multiplexing on POSIX (`ControlMaster=auto`, `ControlPersist=60`, and a private
user-owned `0700` `ControlPath` under `$XDG_RUNTIME_DIR`, `$HOME/.cache/hk-ssh`, or `/tmp/hk-<uid>`
within Unix socket length limits; multiplexing is omitted on Windows or whenever a private socket
directory cannot be guaranteed). Every remote path and argument is POSIX-single-quoted, and
`$HOME/.local/bin`, `$HOME/.cargo/bin`, `/opt/homebrew/bin`, and `/usr/local/bin` are prepended to
`PATH`. Concurrent SSH commands per target are capped (at most 3 on POSIX, 2 on Windows) and cold
host discovery and version probes are deduplicated so ProxyJump hops and multi-project monorepos
stay below `sshd` `MaxStartups` and `MaxSessions` limits. You need passwordless key-based SSH
authentication to the target host and `hookah` installed on that host. Before rendering status or
sloppiness data, the plugin verifies that the reported `root` matches the remote worktree path.

Per-host binary paths and short-lived unreachable failures are cached so an offline remote server
never stalls status bar refreshes or local worktree polling. Clicking **Refresh** clears cached
host discovery and short-lived unreachable entries immediately so reconnected or recovered hosts
retry right away while keeping warm binary paths, and saving settings clears the full host cache.
On-demand **Check**, sibling inspection, and manual **Setup project hooks** work on verified remote
worktrees over SSH; `agent.launch.before` stays strictly local-only and never runs SSH or modifies
remote configs automatically.

### Paired Orca Server in WSL (Windows)

When Orca Desktop on Windows pairs with an Orca Server running in WSL, the server owns the
worktrees inside Linux while the plugin worker runs on Windows. By default the bridge is off, so
focusing a paired workspace shows a **Paired workspace** callout in the sidebar and
`hookah: remote` in the status bar.

To follow WSL paired worktrees from the sidebar, set **WSL distribution (paired server)** to either:

- a single distribution name (for example `Ubuntu`), used for paired server workspaces without a
  more specific host entry; or
- comma- or semicolon-separated `hostId=Distro` mappings (for example
  `runtime:abc=Ubuntu, wsl:debian=Debian`).

With the bridge enabled, the plugin runs `orca worktree list --json` inside the configured WSL
distribution via `wsl.exe --exec` (bypassing the distro login shell and without shell
interpolation), keeps only worktrees hosted locally on that WSL server, matches the focused
workspace strictly by exact workspace ID (never by branch or display name), and runs Linux
`hookah` inside that distribution at the matched worktree path. Before displaying status or sloppiness data, it checks
that the `root` field returned by `hookah status --json` and `hookah slop --json` matches the
verified WSL worktree path. The header shows a `WSL: <distro>` badge while viewing a bridged
worktree. Hosted-agent launch hooks remain local-only and never write configs into remote or WSL
repositories automatically.

### Verify

1. In a worktree, ask an agent to edit a file with a problem. The status bar item turns red.
2. Open the **hookah** panel from the right sidebar. The dashboard shows the problem count and
   the findings for the focused worktree.
3. Run **hookah: check this worktree** from the palette. A notification shows the report.

From a terminal, the same facts are one command away:

```sh
hookah status --root <worktree>          # text
hookah status --root <worktree> --json   # what the plugin reads
hookah check --changed --root <worktree> # what the palette command runs
```

`hookah status` prints one JSON document: `{"v":1,"root":...,"overall":"fail"|"degraded"|"pass"|null,
"projects":[{"root":...,"status":null|{"phase":"edit"|"stop","standing":...,"problems":3,
"detail":null,"at_ms":...,"lines":[...]}}]}`. `overall` is the worst standing of the projects that
have a record, and `null` when none has. It runs no checks and always exits 0.

## Limitations

- **Non-interactive SSH required for remote hosts.** Remote SSH and paired environment workspaces
  require non-interactive SSH access (`BatchMode=yes`, key-based auth without password prompts) and
  `hookah` installed on the remote machine. When a remote host is disconnected, unmapped, or lacks
  `hookah`, the sidebar shows a diagnostic callout with **Open Settings**, and you can run
  `hookah ui` inside the worktree on that server instead.
- **The status is the latest run.** It is not a history, and two agents in one project overwrite
  each other's record.
- **No inline results.** The plugin reports; the hooks of the hosted agent still feed findings to
  the agent. A verdict never travels through Orca.
- **Agents supported at launch.** Setup on launch covers `antigravity`, `claude`, `codex`, `qoder`,
  `kimi`, `opencode`, and `zcode`. Launching ZCode through Orca requires a working `zcode` terminal
  launcher on `PATH`.

## Development

The sources are in `crates/harness/src/plugins/orca/plugin/` (`orca-plugin.json`, `src/`, and tests in
`test/`). `hookah plugin orca` embeds the manifest and `src/` with `include_str!`.

```sh
cd crates/harness/src/plugins/orca/plugin
orca plugin types .   # writes the typings into .orca/ (git-ignored)
npx tsc -p . --noEmit # type-check
orca plugin test .    # worker, panel, and client tests
orca plugin check .   # renders the panel once
```
