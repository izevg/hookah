//! Installation metadata in Target declaration order.
use super::Target;

pub(super) struct Details {
    pub(super) name: &'static str,
    pub(super) binaries: &'static [&'static str],
    pub(super) title: &'static str,
    pub(super) directory: &'static str,
    pub(super) restart_hint: &'static str,
}

pub(super) const TARGETS: [Details; Target::ALL.len()] = [
    Details {
        name: "claude",
        binaries: &["claude"],
        title: "Claude Code",
        restart_hint: "Restart Claude Code, or run /hooks in it to review and approve the new hooks.",
        directory: ".claude",
    },
    Details {
        name: "codex",
        binaries: &["codex"],
        title: "Codex",
        restart_hint: "Restart Codex, then run /hooks in it to review and trust the new hooks.",
        directory: ".codex",
    },
    Details {
        name: "qoder",
        binaries: &["qodercli", "qoder"],
        title: "Qoder",
        restart_hint: "Restart Qoder so it loads the new hooks.",
        directory: ".qoder",
    },
    Details {
        name: "zcode",
        binaries: &["zcode"],
        title: "ZCode",
        restart_hint: "Enable Hookah in ZCode Settings → Hooks and trust workspace hooks if prompted. Restart ZCode or run /reload.",
        directory: ".zcode",
    },
    Details {
        name: "kimi",
        binaries: &["kimi", "kimi-code"],
        title: "Kimi Code",
        restart_hint: "Restart Kimi Code so it loads the new hooks.",
        directory: ".kimi-code",
    },
    Details {
        name: "antigravity",
        binaries: &["agy"],
        title: "Antigravity CLI",
        restart_hint: "Restart Antigravity CLI and run /hooks to check the new hooks.",
        directory: ".agents",
    },
    Details {
        name: "cursor",
        binaries: &["cursor-agent", "cursor"],
        title: "Cursor",
        restart_hint: "Restart Cursor (or the cursor-agent session), then check the Hooks tab in Cursor Settings.",
        directory: ".cursor",
    },
    Details {
        name: "opencode",
        binaries: &["opencode"],
        title: "opencode",
        restart_hint: "Restart opencode. The plugin runs `hookah` from PATH, or from HOOKAH_BIN if set.",
        directory: ".opencode",
    },
    Details {
        name: "hermes",
        binaries: &["hermes"],
        title: "Hermes",
        restart_hint: "Restart Hermes so it loads the plugin. The plugin runs `hookah` from PATH, or from HOOKAH_BIN if set.",
        directory: ".hermes",
    },
    Details {
        name: "pi",
        binaries: &["pi"],
        title: "Pi",
        restart_hint: "Restart Pi, or run /reload in it. The extension runs `hookah` from PATH, or from HOOKAH_BIN if set.",
        directory: ".pi",
    },
    Details {
        name: "openclaw",
        binaries: &["openclaw"],
        title: "OpenClaw",
        restart_hint: "Run `openclaw plugins enable hookah` and `openclaw config set \
                 plugins.entries.hookah.hooks.allowConversationAccess true`, then restart the \
                 OpenClaw Gateway. The plugin runs `hookah` from PATH, or from HOOKAH_BIN if set.",
        directory: ".openclaw",
    },
];
