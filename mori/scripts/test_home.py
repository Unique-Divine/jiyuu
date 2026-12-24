"""Run with python3 scripts/test_home.py ../target/debug/mori.

On Linux, add --default to run migration tests with a private /tmp.
"""

import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import unittest


BINARY = Path(sys.argv[1]).resolve() if __name__ == "__main__" else None
DEFAULT = __name__ == "__main__" and "--isolated" in sys.argv


class Sandbox(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory(dir="/tmp")
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.cache = self.root / ".cache/mori"
        self.old = self.cache.with_name("codebase-memory-mcp")
        self.runtime = self.root / "run"
        self.runtime.mkdir()
        self.env = dict(
            HOME=str(self.root), PATH=os.defpath, CBM_RUNTIME_DIR=str(self.runtime)
        )

    def start(self, *args):
        return subprocess.Popen(
            [BINARY, *args], env=self.env, cwd=self.root, text=True,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )

    def call(self, *args, data="", ok=True):
        with self.start(*args) as child:
            try:
                out, err = child.communicate(data, timeout=30)
            except subprocess.TimeoutExpired:
                child.kill()
                raise
            self.assertEqual(child.returncode == 0, ok, (args, out, err))
            return out if ok else err


@unittest.skipIf(BINARY is None, "pass the path to a linked Mori binary")
class Home(Sandbox):
    def test_fresh(self):
        self.call("config", "set", "auto_watch", "false")
        self.assertTrue((self.cache / "_config.db").is_file())
        self.assertFalse(self.old.exists())

    def test_runtime_override_skips_migration(self):
        self.old.mkdir(parents=True)
        self.call("config", "set", "auto_watch", "false")
        self.assertTrue(self.old.exists())
        self.assertTrue((self.cache / "_config.db").exists())

    def test_overrides(self):
        self.old.mkdir(parents=True)
        unused = self.root / "unused"
        self.env["CBM_CACHE_DIR"] = str(unused)
        self.call("--home", "a", "config", "set", "auto_watch", "false")
        self.assertIn("false", self.call("config", "--home", "a", "get", "auto_watch"))
        self.call("cli", "--home", "a", "list_projects")
        self.assertTrue(list((self.root / "a/runtime").rglob("*.lock")))
        for role in ("install", "update"):
            self.call("--home", role, role, "--dry-run", ok=role == "install")
            self.assertFalse((self.root / role).exists())
        payload = json.dumps({"hook_event_name": "PreToolUse", "tool_name": "Bash",
                              "tool_input": {"command": "ls"}, "cwd": str(self.root)})
        for args in (["--home", "b", "hook-augment"], ["hook-augment", "--home=b"]):
            self.call(*args, data=payload)
            log = self.root / "b/logs/hook-augment-timeouts.log"
            self.assertTrue(log.exists())
            log.unlink()
        request = {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}
        reply = self.call("--home=c", data=json.dumps(request) + "\n")
        self.assertIn("result", json.loads(reply))
        self.assertTrue((self.root / "c/logs/cbm-daemon.log").exists())
        self.assertFalse(unused.exists())
        self.assertFalse(list(self.runtime.iterdir()))
        self.assertTrue(self.old.exists())
        self.assertFalse(self.cache.exists())

    def test_invalid(self):
        for args in ([], ["hook-augment"], ["cli", "list_projects"]):
            self.assertIn("--home", self.call("--home", "", *args, ok=False))
        err = self.call("--home", "x" * 90, "daemon", "status", ok=False)
        self.assertIn("shorter --home", err)

    def test_two_daemons(self):
        self.env["CBM_CACHE_DIR"] = str(self.root / "unused")
        for home in ("a", "b"):
            self.call("--home", home, "daemon", "start")
            self.addCleanup(self.call, "--home", home, "daemon", "stop")
        statuses = [self.call("daemon", "status", "--home", home) for home in ("a", "b")]
        for status in statuses:
            self.assertIn("daemon: active", status)
        self.assertNotEqual(*statuses)
        self.assertFalse(list(self.runtime.iterdir()))
        self.assertFalse((self.root / "unused").exists())


@unittest.skipUnless(DEFAULT, "needs a private /tmp for the default socket")
class Migration(Sandbox):
    def setUp(self):
        subprocess.run(["mount", "-t", "tmpfs", "tmpfs", "/tmp"], check=True)
        super().setUp()
        self.old.mkdir(parents=True, mode=0o700)
        self.env.pop("CBM_RUNTIME_DIR")
        self.endpoint = Path(f"/tmp/cbm-daemon-{os.geteuid()}/cbm-c888acc3ae367a1e.sock")

    def test_fresh_default(self):
        self.old.rmdir()
        self.call("config", "set", "auto_watch", "false")
        self.assertEqual(list(self.cache.parent.iterdir()), [self.cache])
        self.assertTrue((self.cache / "_config.db").is_file())
        self.assertTrue(self.endpoint.parent.is_dir())

    def test_cache_override(self):
        self.env["CBM_CACHE_DIR"] = str(self.root / "chosen")
        self.call("config", "set", "auto_watch", "false")
        self.assertTrue((self.root / "chosen/_config.db").is_file())
        self.assertTrue(self.old.exists())
        self.assertFalse(self.cache.exists())

    def test_contents(self):
        repo = self.root / "repo"
        repo.mkdir()
        (repo / "sample.py").write_text("def example(): return 42\n")
        self.env["CBM_CACHE_DIR"] = str(self.old)
        self.env["CBM_RUNTIME_DIR"] = str(self.runtime)
        result = self.call("cli", "index_repository", "--repo-path", str(repo))
        project = json.loads(result)["project"]
        adr = ["cli", "manage_adr", "--project", project, "--mode"]
        self.call(*adr, "update", "--content", "# Keep this decision")
        self.call("config", "set", "auto_watch", "false")
        self.env.pop("CBM_CACHE_DIR")
        self.env.pop("CBM_RUNTIME_DIR")
        self.assertIn("false", self.call("config", "get", "auto_watch"))
        self.assertFalse(self.old.exists())
        self.assertIn(project, self.call("cli", "list_projects"))
        self.assertIn("Keep this decision", self.call(*adr, "get"))

    def test_dry_run(self):
        self.call("install", "--dry-run")
        self.assertTrue(self.old.exists())
        self.assertFalse(self.cache.exists())

    def test_both(self):
        self.cache.mkdir(mode=0o700)
        (self.old / "original").write_bytes(b"old")
        self.call("config", "set", "auto_watch", "false")
        contents = {p.name: p.read_bytes() for p in self.old.iterdir()}
        self.assertEqual(contents, {"original": b"old"})

    def test_concurrent(self):
        (self.old / "original").write_bytes(b"old")
        args = ("cli", "list_projects")
        with self.start(*args) as first, self.start(*args) as second:
            for child in (first, second):
                out, err = child.communicate(timeout=30)
                self.assertEqual(child.returncode, 0, (out, err))
        self.assertEqual((self.cache / "original").read_bytes(), b"old")
        self.assertFalse(self.old.exists())

    def blocked(self):
        err = self.call("cli", "list_projects", ok=False)
        self.assertIn("mori daemon stop", err)
        self.assertTrue(self.old.exists())
        self.assertFalse(self.cache.exists())

    def test_live(self):
        self.env["CBM_CACHE_DIR"] = str(self.old)
        self.call("daemon", "start")
        self.env.pop("CBM_CACHE_DIR")
        try:
            self.assertTrue(self.endpoint.is_socket())
            self.blocked()
        finally:
            self.call("daemon", "stop")
        for _ in range(200):
            if not self.endpoint.exists():
                break
            time.sleep(0.01)
        self.call("cli", "list_projects")
        self.assertFalse(self.old.exists())

    def test_lifetime_lock_without_socket(self):
        import fcntl
        self.endpoint.parent.mkdir(mode=0o700)
        lock = self.endpoint.with_suffix(".lifetime.lock")
        with lock.open("w") as stream:
            lock.chmod(0o600)
            fcntl.lockf(stream, fcntl.LOCK_EX)
            self.blocked()

    def test_socket_only(self):
        self.endpoint.parent.mkdir(mode=0o700, exist_ok=True)
        with socket.socket(socket.AF_UNIX) as listener:
            listener.bind(str(self.endpoint))
            listener.listen()
            self.blocked()
        self.endpoint.unlink()
        self.call("config", "set", "auto_watch", "false")
        self.assertFalse(self.old.exists())


if __name__ == "__main__":
    if "--default" in sys.argv or (
        "--auto" in sys.argv
        and shutil.which("unshare")
        and subprocess.run(["unshare", "-Urm", "true"], capture_output=True).returncode == 0
    ):
        os.execvp("unshare", [
            "unshare", "-Urm", sys.executable, __file__, str(BINARY), "--isolated"
        ])
    if DEFAULT:
        if os.geteuid() != 0 or Path("/proc/self/uid_map").read_text().split()[-1] != "1":
            sys.exit("run with unshare -Urm")
    unittest.main(argv=[sys.argv[0]], verbosity=2)
