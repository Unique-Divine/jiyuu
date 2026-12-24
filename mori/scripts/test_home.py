"""Run with python3 scripts/test_home.py ../target/debug/mori.

On Linux, add --default to run migration tests with a private /tmp.
Set MORI_0151 to the released executable to exercise cross-version startup.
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
            self.stderr = err
            self.assertEqual(child.returncode == 0, ok, (args, out, err))
            return out if ok else err


@unittest.skipIf(BINARY is None, "pass the path to a linked Mori binary")
class Home(Sandbox):
    def test_fresh(self):
        self.call("config", "set", "auto_watch", "false")
        self.assertTrue((self.cache / "_config.db").is_file())
        self.assertFalse(self.old.exists())

    def test_install(self):
        self.registration(False)

    def test_upgrade_registration(self):
        self.registration(True)

    def registration(self, existing):
        import tomllib
        for name in (".claude", ".codex"):
            (self.root / name).mkdir()
        (self.root / ".claude.json").write_text("{}")
        if existing:
            self.call("install")
        home = 'test "home"'
        for _ in range(2):
            self.call("install", "--home", home)
        claude = json.loads((self.root / ".claude.json").read_text())
        codex = tomllib.loads((self.root / ".codex/config.toml").read_text())
        for servers in (claude["mcpServers"], codex["mcp_servers"]):
            self.assertTrue(servers["mori-graph"]["args"] == [f"--home={self.root / home}"])

    def test_repeated_home(self):
        for args in ([], ["cli", "list_projects"], ["install", "--dry-run"],
                     ["daemon", "status"], ["daemon", "status", "--home=c"]):
            with self.subTest(args=args):
                self.assertIn("--home", self.call("--home=a", "--home", "b", *args, ok=False))
        self.assertIn("--home", self.call("--home=a", "daemon", "status", "--home=b", ok=False))
        self.assertFalse((self.root / "a").exists())
        self.assertFalse((self.root / "b").exists())

    def test_hook_storage_errors(self):
        (self.root / "file").touch()
        for args in (["--home", ""], ["--home=file"], ["--home=a", "--home=b"]):
            with self.subTest(args=args):
                self.call(*args, "hook-augment", data="{}")
                self.assertEqual(self.stderr, "")
        self.assertFalse((self.root / "a").exists())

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
        for args in ([], ["cli", "list_projects"]):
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
        self.call("daemon", "stop")
        self.wait_idle(self.runtime)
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
        self.notice()
        self.call("config", "get", "auto_watch")
        self.notice()
        (self.cache / "project.db").touch()
        self.call("config", "get", "auto_watch")
        self.assertEqual(self.stderr, "")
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

    def notice(self):
        self.assertEqual(len(self.stderr.splitlines()), 1, self.stderr)
        self.assertIn(".cache/codebase-memory-mcp", self.stderr)
        self.assertIn(".cache/mori", self.stderr)

    def fallback(self):
        self.call("config", "set", "auto_watch", "false")
        self.notice()
        self.assertTrue((self.old / "_config.db").exists())
        self.assertFalse(self.cache.exists())

    def test_runtime_only(self):
        self.env["CBM_RUNTIME_DIR"] = str(self.runtime)
        self.call("config", "set", "auto_watch", "false")
        self.assertFalse(self.old.exists())
        self.assertTrue((self.cache / "_config.db").exists())

    def test_hooks_never_move(self):
        self.hook()
        self.assertTrue((self.old / "logs/hook-augment-timeouts.log").exists())
        self.assertFalse(self.cache.exists())

    def hook(self):
        payload = json.dumps({"hook_event_name": "PreToolUse", "tool_name": "Bash",
                              "tool_input": {"command": "ls"}, "cwd": str(self.root)})
        self.call("hook-augment", data=payload)
        self.assertEqual(self.stderr, "")

    def test_open_file(self):
        with (self.old / "held").open("w"):
            self.fallback()
            self.assertIn("open", self.stderr)
        self.call("config", "get", "auto_watch")
        self.assertFalse(self.old.exists())

    def test_mount(self):
        subprocess.run(["mount", "-t", "tmpfs", "tmpfs", self.old], check=True)
        self.old.chmod(0o700)
        self.addCleanup(subprocess.run, ["umount", self.old], check=True)
        self.fallback()
        self.assertIn("busy", self.stderr.lower())

    def test_rapid_init(self):
        result = subprocess.run(
            [sys.executable, str(Path(__file__).with_name("test_mcp_rapid_init.py")), BINARY],
            cwd=self.root, env=self.env, capture_output=True, timeout=15,
        )
        self.assertEqual(result.returncode, 0)
        self.assertFalse(self.cache.exists())
        self.assertFalse(list(self.old.iterdir()))

    def test_live(self):
        self.live(BINARY, False)

    @unittest.skipUnless(os.getenv("MORI_0151"), "requires Mori 0.15.1")
    def test_release(self):
        self.live(os.environ["MORI_0151"], False)

    @unittest.skipUnless(os.getenv("MORI_0151"), "requires Mori 0.15.1")
    def test_private_release(self):
        self.live(os.environ["MORI_0151"], True)

    def live(self, binary, private):
        env = dict(self.env, CBM_CACHE_DIR=str(self.old))
        if private:
            env["CBM_RUNTIME_DIR"] = str(self.runtime)
        subprocess.run([binary, "daemon", "start"], cwd=self.root, env=env,
                       capture_output=True, check=True, timeout=30)
        try:
            if private:
                self.fallback()
                self.assertIn("open", self.stderr)
                self.env["CBM_RUNTIME_DIR"] = str(self.runtime)
            else:
                self.assertTrue(self.endpoint.is_socket())
            self.hook()
            self.assertIn("daemon: active", self.call("daemon", "status"))
            self.notice()
            request = {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}
            self.assertIn("result", json.loads(self.call(data=json.dumps(request) + "\n")))
            self.notice()
            self.assertFalse(self.cache.exists())
        finally:
            if private:
                self.env["CBM_RUNTIME_DIR"] = str(self.runtime)
            self.call("daemon", "stop")
        self.wait_idle(self.runtime if private else self.endpoint.parent)
        self.call("cli", "list_projects")
        self.assertFalse(self.old.exists(), self.stderr)

    def wait_idle(self, runtime):
        for _ in range(500):
            if not list(runtime.rglob("*.sock")):
                return
            time.sleep(0.01)
        self.fail("daemon did not stop")

    def test_lifetime_lock_without_socket(self):
        import fcntl
        self.endpoint.parent.mkdir(mode=0o700)
        lock = self.endpoint.with_suffix(".lifetime.lock")
        with lock.open("w") as stream:
            lock.chmod(0o600)
            fcntl.lockf(stream, fcntl.LOCK_EX)
            self.env["CBM_RUNTIME_DIR"] = str(self.runtime)
            self.fallback()

    def test_runtime_socket_only(self):
        endpoint = self.runtime / self.endpoint.parent.name / self.endpoint.name
        endpoint.parent.mkdir(mode=0o700)
        self.env["CBM_RUNTIME_DIR"] = str(self.runtime)
        with socket.socket(socket.AF_UNIX) as listener:
            listener.bind(str(endpoint))
            listener.listen()
            self.call("install")
            self.notice()
            self.assertFalse(self.cache.exists())

    def test_socket_only(self):
        self.endpoint.parent.mkdir(mode=0o700, exist_ok=True)
        with socket.socket(socket.AF_UNIX) as listener:
            listener.bind(str(self.endpoint))
            listener.listen()
            self.env["CBM_RUNTIME_DIR"] = str(self.runtime)
            self.fallback()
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
