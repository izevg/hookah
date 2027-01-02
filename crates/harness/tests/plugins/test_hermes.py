"""Behavior of the single-file plugin as loaded by Hermes."""

import importlib.util
import json
import subprocess
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

SOURCE = Path(__file__).resolve().parents[2] / "src/plugins/hermes/plugin.py"
spec = importlib.util.spec_from_file_location("hookah_hermes", SOURCE)
plugin = importlib.util.module_from_spec(spec)
spec.loader.exec_module(plugin)


class HermesTest(unittest.TestCase):
    def setUp(self):
        self.hooks = {}
        plugin.register(SimpleNamespace(register_hook=self.hooks.__setitem__))

    def test_model_lifecycle_and_verification_attempts(self):
        self.hooks["pre_llm_call"](session_id="s", model=" example ")
        edit = self.hooks["transform_tool_result"]
        verify = self.hooks["pre_verify"]
        with patch.object(plugin, "_call", side_effect=[
            {"model_text": "advice"}, {"block": True, "model_text": "fix"}, {"block": False}, {},
        ]) as call:
            result = edit("write_file", {"path": "a"}, '{"resolved_path":"b"}', session_id="s")
            self.assertEqual(json.loads(result), {"hookah": "advice", "resolved_path": "b"})
            self.assertEqual(verify("s"), {"action": "continue", "message": "fix"})
            self.assertIsNone(verify("s", attempt=1))
            self.hooks["on_session_end"]("s")
            verify("s")
        first, stop, retry, cleared = [item.args[0] for item in call.call_args_list]
        self.assertEqual(first, {"event": "edit", "session_id": "s", "model": "example", "files": ["b"]})
        self.assertFalse(stop["already_continuing"])
        self.assertTrue(retry["already_continuing"])
        self.assertEqual(retry["model"], "example")
        self.assertNotIn("model", cleared)

    def test_failed_edits_are_ignored_and_plain_text_results_remain_text(self):
        edit = self.hooks["transform_tool_result"]
        with patch.object(plugin, "_call", return_value={"model_text": "hint"}) as call:
            self.assertIsNone(edit("write_file", {"path": "a"}, '{"success":false}'))
            call.assert_not_called()
            self.assertEqual(edit("write_file", {"path": "a"}, "ok"), "ok\n\nhint")
            self.assertEqual(call.call_args.args[0]["files"], ["a"])

    def test_errors_warn_and_allow_the_turn_to_end(self):
        for problem, expected in [
            (FileNotFoundError(), "not found"),
            (subprocess.TimeoutExpired("hookah", 1), "timed out"),
            (RuntimeError("runner"), "cannot run"),
            (SimpleNamespace(returncode=0, stdout="{", stderr=""), "unreadable reply"),
            (SimpleNamespace(returncode=0, stdout='{"v":2}', stderr=""), "unknown reply version"),
        ]:
            with self.subTest(expected=expected), patch.object(subprocess, "run", side_effect=[problem]):
                with self.assertLogs("hookah", level="WARNING") as logs:
                    self.assertIsNone(self.hooks["pre_verify"]("s"))
                self.assertIn(expected, logs.output[0])

    def test_optional_hooks_do_not_prevent_required_hooks_from_registering(self):
        hooks = {}

        def register(name, handler):
            if name in ("pre_llm_call", "on_session_end"):
                raise ValueError(name)
            hooks[name] = handler

        with self.assertLogs("hookah", level="DEBUG") as logs:
            plugin.register(SimpleNamespace(register_hook=register))
        self.assertEqual(len(logs.output), 2)
        self.assertEqual(set(hooks), {"on_session_start", "transform_tool_result", "pre_verify"})
