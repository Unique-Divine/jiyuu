"""Publish a verified npm tarball, or confirm that npm already has it."""

import base64
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tarfile
from urllib.error import HTTPError
from urllib.parse import quote
from urllib.request import urlopen


def registry_integrity(name: str, version: str) -> str | None:
    url = f"https://registry.npmjs.org/{quote(name, safe='')}/{quote(version, safe='')}"
    try:
        with urlopen(url, timeout=15) as response:
            manifest = json.load(response)
    except HTTPError as error:
        if error.code == 404:
            return None
        raise
    integrity = manifest.get("dist", {}).get("integrity")
    if not isinstance(integrity, str) or not integrity:
        raise ValueError(f"npm returned no integrity for {name}@{version}")
    return integrity


def publish(archive: Path) -> None:
    with tarfile.open(archive, "r:gz") as package:
        member = package.extractfile("package/package.json")
        if member is None:
            raise ValueError("npm archive has no package manifest")
        manifest = json.load(member)
    name, version = manifest["name"], manifest["version"]
    with archive.open("rb") as source:
        digest = hashlib.file_digest(source, "sha512").digest()
    expected = "sha512-" + base64.b64encode(digest).decode("ascii")

    def already_published() -> bool:
        existing = registry_integrity(name, version)
        if existing is None:
            return False
        if existing != expected:
            raise ValueError(f"npm already has a different archive for {name}@{version}")
        print(f"Verified {name}@{version} is already published")
        return True

    if already_published():
        return
    subprocess.run(
        ["npx", "--yes", "npm@12.2.0", "publish", str(archive.resolve()), "--access", "public"],
        check=True,
    )


if __name__ == "__main__":
    for argument in sys.argv[1:]:
        publish(Path(argument))
