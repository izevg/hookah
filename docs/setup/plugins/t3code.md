# T3 Code

Hookah runs inside the desktop T3 Code Browser panel as a project action. Your hosted agents
supply the normal Hookah events through their own hooks. Set those up through the
[agent setup guide](../agents.md) to see checks recorded during sessions.

## Add the dashboard to a project

Run this in the project directory.

```sh
hookah ui --install-t3
```

This creates or updates the **Hookah Dashboard** action in `t3.json`, preserving other
project actions and settings. Run the action from the thread details panel or command palette
to start the dashboard and open its preview. T3 Code stops the action when the thread settles.

For a manual install, run `hookah ui --print-t3-json` and insert the resulting object into the
`scripts` array in your [T3 Code project configuration](https://github.com/pingdotgg/t3code/blob/main/docs/user/t3-json.md).

```json
{
  "scripts": [
    {
      "name": "Hookah Dashboard",
      "command": "hookah ui --port 43117",
      "icon": "lint",
      "stopOnSettle": true,
      "previewUrl": "http://127.0.0.1:43117",
      "autoOpenPreview": true
    }
  ]
}
```

Use `--port N` with either configuration command to select a different fixed port. Keep
the port in the action command and preview URL the same.

## Open in a standalone browser

```sh
hookah ui --open
```

Run from the project directory or pass `--root DIR`. Without a port argument, Hookah tries
ports 43117 through 43130 before requesting an available port from the operating system.
The terminal displays the selected URL. An explicit port must be available.

## Read the dashboard

![Hookah dashboard inside a narrow T3 Code Browser sidebar showing the Overview tab and Sloppiness Index gauge](../../assets/panels/t3-overview.png)

![Hookah dashboard in a standalone desktop browser showing the wide Overview layout](../../assets/panels/t3-desktop.png)

![Hookah dashboard Slop tab showing dimension bars, sortable hotspots, and findings explorer](../../assets/panels/t3-slop.png)

- **Overview** shows the last recorded check, active findings, detected tools and agent hooks,
  project and changed-file evidence, and a **Branch diff** action.
- **Slop** shows structural, duplication, and review evidence for **Project**, **Branch**,
  and **Changed**. Sort file hotspots and filter findings by category, search text, or file.
  In [Branch](../../slop/index.md#branch-comparison), you can also limit findings to changed lines.
- **Worktrees** lists check state and diff evidence for Git worktrees in the same repository.
  Select **Inspect** to open a sibling worktree.
- **Setup & Config** shows agent hook status, missing tool instructions, the effective Slop
  configuration, and a copyable T3 Code action. You can apply project-scoped hooks here.

## Local access

The server listens only on `127.0.0.1` and verifies the request host. Actions that change state
require a dashboard request header and validate the origin when the browser sends one. Reads
display workspace information without modifying project files. **Check now** runs the same
checks as `hookah check --changed`. **Setup project hooks** writes only project-scoped agent
configuration, and the dashboard shows user-scoped setup commands for you to run separately.
