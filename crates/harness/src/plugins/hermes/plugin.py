"""hookah plugin for Hermes Agent: runs the project's own format, lint, and test checks on what
the agent edits. Install it with `hookah setup hermes`, or by hand into
`~/.hermes/plugins/hookah/` (this file as `__init__.py`, plus a `plugin.yaml`) and enable it with
`hermes plugins enable hookah`. See docs/setup/assistants/hermes.md.

Start: when a new session begins it runs `hookah hook hermes` with `event: "start"`, which records
the problems the project already has (in the background) so later reports only show what the
agent introduced.

Edit phase: after a file-writing tool (`write_file`, `patch`) it runs `hookah hook hermes` and
appends hookah's report to the tool result the model reads (`transform_tool_result`).

Stop phase: when the agent is about to finish a turn in which it edited files (`pre_verify`), it
runs the checks over the whole session. If they fail, it asks the agent to continue once with the
report. If the checks still fail on the next attempt, it only warns the user (no loop).

The plugin and the binary talk through one JSON document each way (contract version `v: 1`).
Everything fails open: a problem in the plugin or in hookah never breaks a tool call or a turn.

Settings (environment): `HOOKAH_BIN` is the binary to run (default `hookah` from PATH). It may
be a wrapper script, for example one that runs `mise exec -- hookah "$@"`. Hermes abandons a
plugin hook that runs longer than `plugins.hook_callback_timeout` (30 s by default); raise it in
`config.yaml` if the stop checks run slow tests.
"""

import json
import logging
import os
import re
import subprocess

CONTRACT = 1
EDIT_TIMEOUT_S = 30
STOP_TIMEOUT_S = 120
START_TIMEOUT_S = 10
MAX_SESSIONS = 256
MAX_IN_FLIGHT = 4096

log = logging.getLogger("hookah")


def _warn(text):
    """Tells the user only (never the model): a line in Hermes's own log."""
    log.warning("%s", text if text.startswith("hookah:") else "hookah: " + text)


def _cwd(task_id=""):
    """The directory the agent stands in: the base Hermes resolves the session's relative paths
    against (the gateway process that runs the agent stands elsewhere), else the terminal's
    working directory, else the process's."""
    try:
        from tools.file_tools_paths import _resolve_base_dir

        cwd = str(_resolve_base_dir(task_id or "default"))
        if os.path.isabs(cwd) and os.path.isdir(cwd):
            return cwd
    except Exception as error:
        log.debug("Hermes base directory unavailable: %s", error)
    return os.environ.get("TERMINAL_CWD") or os.getcwd()


def _call(payload, timeout, task_id=""):
    """Runs `hookah hook hermes`. Never raises; a failure becomes a warning and `None`."""
    binary = os.environ.get("HOOKAH_BIN") or "hookah"
    try:
        body = json.dumps({"v": CONTRACT, "cwd": _cwd(task_id), **payload})
        done = subprocess.run(
            [binary, "hook", "hermes"],
            input=body,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout,
        )
        return _reply(done, payload, binary)
    except FileNotFoundError:
        _warn("`%s` not found; install hookah or set HOOKAH_BIN; skipping checks" % binary)
    except subprocess.TimeoutExpired:
        _warn("%s timed out after %ss; skipping checks" % (binary, timeout))
    except Exception as error:
        _warn("cannot run %s: %s; skipping checks" % (binary, error))
    return None


def _reply(done, payload, binary):
    # hookah's own warnings (malformed payload, internal error) arrive on stderr.
    warning = done.stderr.strip()
    if done.returncode == 0 and payload.get("event") == "shell" and not done.stdout.strip():
        if warning:
            _warn(warning)
        return None
    if done.returncode != 0 or not done.stdout.strip():
        _warn("%s; skipping checks" % (warning or "%s exited %s" % (binary, done.returncode)))
        return None
    try:
        reply = json.loads(done.stdout)
    except ValueError:
        _warn("unreadable reply; skipping checks")
        return None
    return _validate_reply(reply, warning)


def _validate_reply(reply, warning):
    if not isinstance(reply, dict) or reply.get("v") != CONTRACT:
        _warn("unknown reply version; skipping checks")
        return None
    if warning:
        _warn(warning)
    return reply


_HEADER = re.compile(r"^\*\*\*\s*(Update|Add)\s+File:\s*(.+?)\s*$", re.MULTILINE)
_MOVE = re.compile(r"^\*\*\*\s*Move\s+File:\s*.+?\s*->\s*(.+?)\s*$", re.MULTILINE)


def _patched_files(patch):
    """Added, updated, and moved-to files of a V4A patch; deletions are skipped."""
    files = [m.group(2) for m in _HEADER.finditer(patch)]
    files.extend(m.group(1) for m in _MOVE.finditer(patch))
    return list(dict.fromkeys(files))


def _result_data(result):
    if not isinstance(result, str):
        return None
    try:
        return json.loads(result)
    except ValueError:
        # Plain text is also a valid tool result. Use the paths from the arguments.
        return None


def _reported_files(data):
    """None means Hermes did not report paths. An empty list means the write failed."""
    if not isinstance(data, dict):
        return None
    if data.get("error") or data.get("success") is False:
        return []
    landed = data.get("files_modified")
    if isinstance(landed, list) and landed:
        return [str(p) for p in landed if p]
    if data.get("resolved_path"):
        return [str(data["resolved_path"])]
    return None


def _edited_files(tool, args, result):
    if tool not in ("write_file", "patch") or not isinstance(args, dict):
        return []
    files = _reported_files(_result_data(result))
    if files is not None:
        return files
    if tool == "patch" and args.get("mode") == "patch":
        patch = args.get("patch")
        return _patched_files(patch) if isinstance(patch, str) else []
    path = args.get("path")
    return [path] if isinstance(path, str) and path else []


def _shell_command(tool, args):
    if tool not in ("bash", "terminal", "exec", "shell", "exec_command") or not isinstance(args, dict):
        return None
    command = args.get("command") or args.get("cmd")
    return command if isinstance(command, str) and command.strip() else None


def _with_report(result, text):
    """`result` with hookah's report in it. Hermes' own bookkeeping parses a file tool's result
    as JSON (it decides from it whether the write landed), so the report goes in as a field of
    that JSON, never as loose text after it."""
    data = _result_data(result)
    if isinstance(data, dict):
        data["hookah"] = text
        return json.dumps(data, ensure_ascii=False)
    return "%s\n\n%s" % (result, text)


def _shell_payload(command, args, task_id):
    payload = {"event": "shell", "command": command}
    workdir = args.get("workdir") or args.get("cwd")
    if isinstance(workdir, str) and workdir:
        payload["cwd"] = os.path.abspath(os.path.join(_cwd(task_id), workdir))
    return payload


class _Sessions:
    def __init__(self):
        self.models = {}
        self.in_flight = {}
        self.dirty = {}

    def _touch(self, table, sid):
        if not sid:
            return
        table.pop(sid, None)
        table[sid] = True
        while len(table) > MAX_IN_FLIGHT:
            victim = next(iter(table))
            table.pop(victim, None)
            if table is self.in_flight and victim not in self.dirty:
                self.models.pop(victim, None)

    def _evict_models(self):
        while len(self.models) > MAX_SESSIONS:
            victim = next((sid for sid in self.models if sid not in self.in_flight and sid not in self.dirty), None)
            if victim is not None:
                self.models.pop(victim, None)
                continue
            if len(self.models) <= MAX_IN_FLIGHT:
                break
            victim = next((sid for sid in self.models if sid not in self.dirty), None)
            if victim is None:
                victim = next(iter(self.models))
            self.models.pop(victim, None)
            self.in_flight.pop(victim, None)
            self.dirty.pop(victim, None)

    def _model_for(self, session_id, kwargs):
        raw = kwargs.get("model")
        if isinstance(raw, str) and raw.strip():
            model = raw.strip()
            if session_id:
                self.models.pop(session_id, None)
                self.models[session_id] = model
                self._evict_models()
            return model
        if session_id and session_id in self.models:
            model = self.models.pop(session_id)
            self.models[session_id] = model
            return model
        return None

    def on_session_end(self, session_id="", task_id="", **_kwargs):
        sid = session_id or task_id or ""
        if sid:
            self.models.pop(sid, None)
            self.in_flight.pop(sid, None)
            self.dirty.pop(sid, None)

    def on_llm_call(self, session_id="", task_id="", **kwargs):
        try:
            sid = session_id or task_id or ""
            self._touch(self.in_flight, sid)
            self._model_for(sid, kwargs)
        except Exception as error:
            log.debug("model tracking failed: %s", error)

    def on_session_start(self, session_id="", **kwargs):
        try:
            if session_id:
                payload = {"event": "start", "session_id": session_id}
                self._check(payload, START_TIMEOUT_S, session_id, kwargs)
        except Exception as error:
            _warn("session start failed: %s" % error)

    def _check(self, payload, timeout, task_id, kwargs):
        model = self._model_for(payload["session_id"], kwargs)
        if model:
            payload["model"] = model
        reply = _call(payload, timeout, task_id)
        if payload["event"] != "start" and reply and reply.get("user_text"):
            _warn(reply["user_text"])
        return reply

    def _tool_payload(self, tool_name, args, result, sid, task_id):
        files = _edited_files(tool_name, args, result)
        command = _shell_command(tool_name, args)
        if not command and not files:
            return None
        if command:
            payload = _shell_payload(command, args, task_id)
        else:
            self._touch(self.dirty, sid)
            self._touch(self.in_flight, sid)
            payload = {"event": "edit", "files": files}
        return payload

    def on_result(self, tool_name="", args=None, result=None, session_id="", task_id="", **kwargs):
        try:
            sid = session_id or task_id or ""
            task = task_id or session_id
            payload = self._tool_payload(tool_name, args, result, sid, task)
            if payload is None:
                return None
            payload["session_id"] = sid or None
            reply = self._check(payload, EDIT_TIMEOUT_S, task, kwargs)
            text = reply and reply.get("model_text")
            if text and isinstance(result, str):
                return _with_report(result, text)
        except Exception as error:
            _warn("edit check failed: %s" % error)
        return None

    def on_verify(self, session_id="", attempt=0, **kwargs):
        try:
            payload = {
                "event": "stop",
                "session_id": session_id or None,
                "already_continuing": bool(attempt),
            }
            reply = self._check(payload, STOP_TIMEOUT_S, session_id, kwargs)
            if not reply:
                return None
            if reply.get("block") and reply.get("model_text"):
                return {"action": "continue", "message": reply["model_text"]}
            if session_id:
                self.dirty.pop(session_id, None)
                self.in_flight.pop(session_id, None)
                self._evict_models()
        except Exception as error:
            _warn("stop check failed: %s" % error)
        return None


def register(ctx):
    sessions = _Sessions()
    ctx.register_hook("on_session_start", sessions.on_session_start)
    for name, handler in (("on_session_end", sessions.on_session_end), ("pre_llm_call", sessions.on_llm_call)):
        try:
            ctx.register_hook(name, handler)
        except Exception as error:
            log.debug("optional hook %s unavailable: %s", name, error)
    ctx.register_hook("transform_tool_result", sessions.on_result)
    ctx.register_hook("pre_verify", sessions.on_verify)
