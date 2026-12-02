import importlib.util
import subprocess
import unittest
from pathlib import Path
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location(
    "caos_hooks", Path(__file__).resolve().parents[1] / "plugins/caos-hooks/__init__.py"
)
assert SPEC is not None and SPEC.loader is not None
hooks = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(hooks)


class HooksTest(unittest.TestCase):
    def setUp(self):
        hooks._ref_cache.clear()
        hooks._pending_refs.clear()
        hooks._appended.clear()

    def test_repeated_turns_resolve_each_ref_once(self):
        def run(argv, **kwargs):
            if argv[0] == "git":
                return subprocess.CompletedProcess(argv, 0, "abc123\trefs/heads/main\n", "")
            return subprocess.CompletedProcess(argv, 0, "{}", "")

        with patch.object(hooks, "_read_profile_env", return_value={"CAOS_MCP_DEFAULT_SERVER": "local"}), patch.object(hooks, "_caos_bin", return_value="caos"), patch.object(hooks.subprocess, "run", side_effect=run) as mocked:
            for _ in range(3):
                hooks.on_pre_llm_call(session_id="s", user_message="hello")
                hooks.on_post_llm_call(session_id="s")
        probes = [call.args[0] for call in mocked.call_args_list if call.args[0][0] == "git"]
        self.assertEqual(probes.count(["git", "ls-remote", "local", "refs/caos/dev"]), 1)
        self.assertEqual(probes.count(["git", "ls-remote", "https://github.com/softmax-universe/caos-session", "main"]), 1)

    def test_negative_cache_and_ttl(self):
        with patch.object(hooks.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "", "")) as run, patch.object(hooks.time, "monotonic", return_value=1):
            self.assertIsNone(hooks._remote_sha("local", "main"))
            self.assertIsNone(hooks._remote_sha("local", "main"))
            self.assertEqual(run.call_count, 1)
        with patch.object(hooks.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "new\tmain", "")) as run, patch.object(hooks.time, "monotonic", return_value=62):
            self.assertEqual(hooks._remote_sha("local", "main"), "new")
            run.assert_called_once()

    def test_failure_logs_stderr(self):
        with patch.object(hooks, "_read_profile_env", return_value={"CAOS_MCP_DEFAULT_SERVER": "local"}), patch.object(hooks, "_caos_bin", return_value="caos"), patch.object(hooks, "_llm_step_arg", return_value="step"), patch.object(hooks, "_base_args", return_value=[]), patch.object(hooks.subprocess, "run", return_value=subprocess.CompletedProcess([], 1, "", "server unavailable")), self.assertLogs(hooks.logger, level="WARNING") as logged:
            self.assertIsNone(hooks._run_hook({}))
        self.assertIn("server unavailable", "\n".join(logged.output))

    def test_post_exception_cleans_both_maps(self):
        hooks._pending_refs["s"] = "ref"
        hooks._appended["s"] = "suffix"
        with patch.object(hooks, "_run_hook", side_effect=RuntimeError("boom")), self.assertRaises(RuntimeError):
            hooks.on_post_llm_call(session_id="s")
        self.assertNotIn("s", hooks._pending_refs)
        self.assertNotIn("s", hooks._appended)

    def test_pre_exception_cleans_stale_state(self):
        hooks._pending_refs["s"] = "ref"
        hooks._appended["s"] = "suffix"
        with patch.object(hooks, "_run_hook", side_effect=RuntimeError("boom")), self.assertRaises(RuntimeError):
            hooks.on_pre_llm_call(session_id="s", user_message="hello")
        self.assertNotIn("s", hooks._pending_refs)
        self.assertNotIn("s", hooks._appended)

    def test_transform_exception_cleans_pending(self):
        hooks._pending_refs["s"] = "ref"
        with self.assertRaises(TypeError):
            hooks.on_transform_llm_output(session_id="s", response_text=None)
        self.assertNotIn("s", hooks._pending_refs)
        self.assertNotIn("s", hooks._appended)


if __name__ == "__main__":
    unittest.main()
