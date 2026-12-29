# VS Code and Cursor dashboard

Install Hookah 0.7.0 or later. Each editor has its own installer command.

```sh
hookah ui --install-vscode
hookah ui --install-cursor
```

Run each installer separately. The installer prints the installed folder and removes
older Hookah Dashboard versions from that editor's extensions directory. Run
**Developer: Reload Window**, open a trusted workspace, and select **Hookah** in the
activity bar. The extension needs VS Code 1.85 or later, or a compatible Cursor version.
It uses `hookah` from the extension host's PATH by default. If the editor cannot find it,
set `hookah.binary` to the executable's absolute path in the editor's user settings.

For a manual install, export the package with
`hookah plugin vscode --out <dir>`. Put the exported folder under the editor's extensions
directory as `hookah.hookah-dashboard-0.7.0` and reload the window. The default directories
are `~/.vscode/extensions` and `~/.cursor/extensions`. The one-command installer also honors
`VSCODE_EXTENSIONS_DIR` and `CURSOR_EXTENSIONS_DIR` for custom directories.

## Using the dashboard

The sidebar uses the same **Overview**, **Slop**, **Worktrees**, and **Setup & Config** tabs as
`hookah ui`. It follows the editor theme until you choose a theme in the dashboard.
In a multi-root workspace, the view follows the folder of the active editor.
Click the Hookah status item to open the sidebar. It shows the latest recorded check
standing and the most recent recorded sloppiness score, where available.

Choose **Branch diff** in Overview to compare the selected worktree with a Git base.
The Slop tab shows before and after evidence, touched files, coverage, and an
**On changed lines** filter. The base override is saved for the selected worktree.
See [Branch comparison](../../slop/index.md#branch-comparison) for base detection and
working-tree options.

### Command Palette

- **Hookah: Open Dashboard** reveals the sidebar.
- **Hookah: Check Changed Files** starts a check for the current workspace folder and reports the result.
- **Hookah: Refresh Dashboard** reloads the view's data and status bar.

## Local connection

The editor starts a Hookah process on an ephemeral loopback port for each workspace folder
and stops it when the folder is removed or the extension is deactivated. The webview has a
content security policy that blocks direct network access. It uses `postMessage` to
send API requests to the extension host, which forwards only GET and POST requests under
`/api/` to that workspace folder's local Hookah process.

## Uninstall

Find **Hookah Dashboard** in the Extensions view, choose **Uninstall**, and reload
the window. For a manual removal, close the editor and delete the installed
`hookah.hookah-dashboard-0.7.0` directory from its extensions directory.
