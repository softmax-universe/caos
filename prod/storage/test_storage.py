"""Host-script regression fixtures. No Docker daemon, AWS or prod filesystem.
Run: python3 prod/storage/test_storage.py (requires bash, git, jq, GNU tools).
"""
import datetime
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


class StorageTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="caos-storage-")
        self.addCleanup(self.tmp.cleanup)
        self.base = Path(self.tmp.name)
        self.bin = self.base / "bin"
        self.bin.mkdir()
        self.env = dict(os.environ, PATH=f"{self.bin}:{os.environ['PATH']}",
                        LOG=str(self.base / "commands"), FIXTURE=str(self.base / "fixture"))
        self.fixture = {}
        self.mock("docker", '''#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
args=sys.argv[1:]
f=json.loads(Path(os.environ['FIXTURE']).read_text())
with open(os.environ['LOG'], 'a') as log: log.write(json.dumps(args)+'\\n')
if args[:1]==['ps']:
    if f.get('list_failure'): sys.exit(1)
    print('\\n'.join(f.get('ids', [])))
elif args[:1]==['inspect']: print(json.dumps([f['containers'][args[1]]]))
elif args[:1]==['rm'] and args[1] in f.get('rm_refused', []): sys.exit(1)
elif args[:1]==['exec']: print('caos:result:one\\ncaos:result:two\\ncaos:image:three\\nunprefixed')
''')

    def mock(self, name, body):
        path = self.bin / name
        path.write_text(body)
        path.chmod(0o755)

    def run_script(self, name, *args, success=True):
        (self.base / "fixture").write_text(json.dumps(self.fixture))
        result = subprocess.run(["bash", str(ROOT / name), *map(str, args)],
                                env=self.env, text=True, capture_output=True)
        self.assertEqual(result.returncode == 0, success, result.stdout + result.stderr)
        return result

    def commands(self):
        return [json.loads(s) for s in (self.base / "commands").read_text().splitlines()]

    def repo(self):
        state = self.base / "stack"
        repo = state / "git"
        subprocess.run(["git", "init", "--bare", str(repo)], check=True, capture_output=True)
        tree = subprocess.run(["git", f"--git-dir={repo}", "mktree"], input="", text=True,
                              capture_output=True, check=True).stdout.strip()
        for ref in ["refs/caos/req/a", "refs/caos/res/b", "refs/heads/keep"]:
            # Branch refs require commits, so keep this unrelated ref outside heads.
            ref = ref.replace("refs/heads/keep", "refs/other/keep")
            subprocess.run(["git", f"--git-dir={repo}", "update-ref", ref, tree], check=True)
        return state, repo

    def test_census_offline_is_read_only(self):
        state, repo = self.repo()
        blobs = state / "registry/docker/registry/v2/blobs/sha256"
        blobs.mkdir(parents=True)
        (blobs / "fixture").write_bytes(b"blob")
        nix = self.base / "nix"
        nix.mkdir()
        self.env["CENSUS_NIX_STORE"] = str(nix)
        before = {p.relative_to(state): p.read_bytes() for p in state.rglob("*") if p.is_file()}
        report = self.run_script("prod/storage/store-census", state, "--offline").stdout
        self.assertIn("refs/caos/req: 1", report)
        self.assertIn("refs/caos/res: 1", report)
        self.assertIn("Registry blobs bytes:", report)
        self.assertIn("skipped (--offline)", report)
        after = {p.relative_to(state): p.read_bytes() for p in state.rglob("*") if p.is_file()}
        self.assertEqual(before, after)
        self.assertFalse((self.base / "commands").exists())

    def test_census_online_probes_only_reads(self):
        self.env["CENSUS_NIX_STORE"] = str(self.base)
        report = self.run_script("prod/storage/store-census", self.base / "absent").stdout
        self.assertIn("caos:result: 2", report)
        self.assertEqual(self.commands(), [["exec", "caos-stack", "redis-cli", "--scan"],
                                          ["system", "df"]])

    def test_interactive_marker_including_alone(self):
        state, repo = self.repo()
        (repo / "caos-interactive").touch()
        before = {p.relative_to(repo): p.read_bytes() for p in repo.rglob("*") if p.is_file()}
        for args in [(), ("--alone",)]:
            self.run_script("stack/prune-dev-refs", repo, *args)
        self.assertEqual(before, {p.relative_to(repo): p.read_bytes()
                                 for p in repo.rglob("*") if p.is_file()})
        (repo / "caos-interactive").unlink()
        self.run_script("stack/prune-dev-refs", repo, "--alone")
        refs = subprocess.run(["git", f"--git-dir={repo}", "for-each-ref", "--format=%(refname)"],
                              capture_output=True, text=True, check=True).stdout
        self.assertNotIn("refs/caos/req", refs)
        self.assertNotIn("refs/caos/res", refs)
        self.assertIn("refs/other/keep", refs)

    def test_prune_scope_age_mount_and_running_guards(self):
        now = datetime.datetime.now(datetime.timezone.utc)
        def container(name="/caos-worker-old", hours=48, owner="runner", running=False, mount=None):
            return {"Name": name, "Config": {"Labels": {"caos.runnerd.owner": owner}},
                    "State": {"Running": running,
                              "FinishedAt": (now-datetime.timedelta(hours=hours)).isoformat()},
                    "Mounts": [] if mount is None else [{"Source": mount}]}
        containers = {
            "old": container(), "fresh": container(hours=1),
            "stack": container(name="/caos-stack"), "runner": container(name="/caos-runner"),
            "unowned": container(owner=""), "running": container(running=True),
            "mounted": container(mount="/data/caos/stack/git"),
            "parent": container(mount="/data"), "root": container(mount="/"),
        }
        self.fixture = {"ids": list(containers), "containers": containers}
        self.run_script("prod/storage/docker-prune")
        commands = self.commands()
        self.assertEqual([c for c in commands if c[0] == "rm"], [["rm", "old"]])
        self.assertEqual(commands[-3:], [
            ["image", "prune", "--force", "--filter", "until=168h"],
            ["builder", "prune", "--force", "--filter", "until=168h"],
            ["image", "prune", "--all", "--force", "--filter", "until=720h"]])

    def test_prune_refused_rm_does_not_abort_sweep(self):
        # A container restarted between inspect and rm makes docker refuse it;
        # under `set -e` that used to end the sweep and skip every image prune.
        old = (datetime.datetime.now(datetime.timezone.utc)
               - datetime.timedelta(hours=48)).isoformat()
        def container(name):
            return {"Name": name, "Config": {"Labels": {"caos.runnerd.owner": "r"}},
                    "State": {"Running": False, "FinishedAt": old}, "Mounts": []}
        self.fixture = {"ids": ["a", "b"], "rm_refused": ["a"],
                        "containers": {"a": container("/caos-worker-a"),
                                       "b": container("/caos-worker-b")}}
        result = self.run_script("prod/storage/docker-prune")
        self.assertIn("left a (rm refused)", result.stderr)
        commands = self.commands()
        self.assertEqual([c for c in commands if c[0] == "rm"], [["rm", "a"], ["rm", "b"]])
        self.assertEqual(commands[-1][:3], ["image", "prune", "--all"])

    def test_prune_list_failure_is_fatal(self):
        self.fixture = {"list_failure": True}
        self.run_script("prod/storage/docker-prune", success=False)
        self.assertEqual(len(self.commands()), 1)

    def test_registry_requires_offline_and_defaults_dry_run(self):
        image = "sha256:" + "a" * 64
        self.mock("systemctl", "#!/bin/sh\necho active\n")
        self.run_script("prod/storage/registry-gc", "--confirm-offline", image, success=False)
        self.assertFalse((self.base / "commands").exists())
        self.mock("systemctl", "#!/bin/sh\necho inactive\n")
        self.run_script("prod/storage/registry-gc", "--confirm-offline", image)
        command = self.commands()[-1]
        self.assertIn("--dry-run", command)
        self.assertIn("/bin/registry", command)
        self.assertNotIn("--delete-untagged", command)
        self.run_script("prod/storage/registry-gc", "--confirm-offline", image, "--delete")
        self.assertNotIn("--dry-run", self.commands()[-1])

    def test_registry_rejects_running_state_mount(self):
        self.mock("systemctl", "#!/bin/sh\necho inactive\n")
        self.fixture = {"ids": ["writer"], "containers": {
            "writer": {"Name": "/other", "Mounts": [{"Source": "/data/caos/stack"}]}}}
        self.run_script("prod/storage/registry-gc", "--confirm-offline", "sha256:"+"a"*64,
                        success=False)
        self.assertFalse(any(c[0] == "run" for c in self.commands()))


if __name__ == "__main__":
    unittest.main(verbosity=2)
