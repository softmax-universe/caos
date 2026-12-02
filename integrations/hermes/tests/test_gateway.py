"""Offline gateway fixture: fake Hermes/dumbpipe, no listeners or real secrets."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from dotenv import dotenv_values

GATEWAY = Path(__file__).resolve().parents[1] / "gateway"


class GatewayTest(unittest.TestCase):
    def test_shell_syntax(self):
        cli = GATEWAY.parents[1] / "claude-code/cli/run"
        for script in [GATEWAY, cli]:
            with self.subTest(script=script):
                result = subprocess.run(["bash", "-n"], input=script.read_bytes(), capture_output=True)
                self.assertEqual(result.returncode, 0, result.stderr)

    def test_password_and_dotenv_are_literal(self):
        with tempfile.TemporaryDirectory(prefix="caos-gateway-", dir=os.environ.get("TMPDIR")) as tmp:
            root = Path(tmp)
            bins = root / "bin"
            bins.mkdir()
            state = root / "state"
            home = state / "hermes"
            home.mkdir(parents=True)
            hostile = "spaces 'double\" $cash $(touch NEVER) \\ slash # hash"
            (state / "hermes-gateway.secret").write_text(hostile + "\n")
            (home / ".env").write_text("EXISTING_KEY='keep me'\n")
            module = root / "plugins/dashboard_auth"
            module.mkdir(parents=True)
            (module / "basic.py").write_text("import os\nfrom pathlib import Path\ndef hash_password(password):\n    Path(os.environ['CAPTURE']).write_text(password)\n    return 'fixture-hash'\n")
            hermes = bins / "hermes"
            hermes.write_text(f"#!/bin/bash\nexport HERMES_PYTHON='{sys.executable}'\nif [ \"$1\" = serve ]; then exit 0; fi\nexit 0\n")
            hermes.chmod(0o755)
            dumbpipe = bins / "dumbpipe"
            dumbpipe.write_text("#!/bin/bash\necho 'dumbpipe connect-tcp fixtureticket' >&2\n")
            dumbpipe.chmod(0o755)
            env = dict(os.environ, PATH=str(bins) + os.pathsep + os.environ['PATH'], PYTHONPATH=str(root), CAPTURE=str(root / "password"))
            command = ["bash", str(GATEWAY), "--state=" + str(state), "--profile=" + hostile, "--cli=" + hostile, "--server=" + hostile, "--secret-readers=" + hostile, "--default-tools=no"]
            # The fixture members immediately exit; gateway must then stop too.
            result = subprocess.run(command, env=env, cwd=root, capture_output=True, text=True, timeout=15)
            self.assertEqual(result.returncode, 1, result.stderr)
            self.assertIn("a member exited", result.stderr)
            self.assertEqual((root / "password").read_text(), hostile)
            values = dotenv_values(home / ".env")
            for key in ["CAOS_HERMES_DIST_DIR", "CAOS_BIN", "CAOS_MCP_DEFAULT_SERVER", "CAOS_SECRET_READERS"]:
                self.assertEqual(values[key], hostile)
            self.assertEqual(values['EXISTING_KEY'], 'keep me')
            self.assertFalse((root / "NEVER").exists())
            self.assertEqual((home / ".env").stat().st_mode & 0o777, 0o600)
            original_env = (home / ".env").read_text()
            for invalid in ["line\nbreak", "${HOME}"]:
                invalid_command = ["--server=" + invalid if arg.startswith("--server=") else arg for arg in command]
                rejected = subprocess.run(invalid_command, env=env, cwd=root, capture_output=True, text=True, timeout=15)
                self.assertEqual(rejected.returncode, 2, rejected.stderr)
                self.assertIn("newline or dotenv interpolation", rejected.stderr)
                self.assertEqual((home / ".env").read_text(), original_env)


if __name__ == "__main__":
    unittest.main()
