"""Install the release tarballs through Bunx without publishing or using a cache."""

import base64
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
from tempfile import TemporaryDirectory
from threading import Thread
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import unquote, urlsplit


def smoke(archives: Path, version: str) -> None:
    files = {archive.name: archive for archive in archives.glob("*.tgz")}
    manifests = {}
    for name, archive in files.items():
        with tarfile.open(archive) as package:
            manifest = json.load(package.extractfile("package/package.json"))
        digest = hashlib.sha512(archive.read_bytes()).digest()
        integrity = "sha512-" + base64.b64encode(digest).decode("ascii")
        manifests[manifest["name"]] = (manifest, name, integrity)

    class Registry(BaseHTTPRequestHandler):
        def do_GET(self) -> None:
            path = unquote(urlsplit(self.path).path).lstrip("/")
            if path.startswith("files/") and path[6:] in files:
                data = files[path[6:]].read_bytes()
                content_type = "application/octet-stream"
            elif path in manifests:
                manifest, filename, integrity = manifests[path]
                versioned = {
                    **manifest,
                    "dist": {
                        "tarball": f"http://127.0.0.1:{server.server_port}/files/{filename}",
                        "integrity": integrity,
                    },
                }
                data = json.dumps({
                    "name": path,
                    "dist-tags": {"latest": manifest["version"]},
                    "versions": {manifest["version"]: versioned},
                }).encode()
                content_type = "application/json"
            else:
                self.send_error(404)
                return
            self.send_response(200)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    with ThreadingHTTPServer(("127.0.0.1", 0), Registry) as server, TemporaryDirectory() as directory:
        root = Path(directory)
        registry = f"http://127.0.0.1:{server.server_port}"
        (root / "bunfig.toml").write_text(f'[install]\nregistry = "{registry}"\n')
        env = {
            **os.environ,
            "BUN_INSTALL_CACHE_DIR": str(root / "cache"),
            "npm_config_registry": registry,
        }
        thread = Thread(target=server.serve_forever)
        thread.start()
        try:
            result = subprocess.check_output(
                ["bunx", "--package", f"@uniquedivine/encrypt-secrets@{version}",
                 "encrypt-secrets", "--version"],
                cwd=root, env=env, text=True, timeout=45,
            )
            if result.strip() != f"encrypt-secrets {version}":
                raise ValueError("Bunx resolved an unexpected encrypt-secrets version")
        finally:
            server.shutdown()
            thread.join()


if __name__ == "__main__":
    smoke(Path(sys.argv[1]).resolve(), sys.argv[2])
