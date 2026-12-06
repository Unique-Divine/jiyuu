import base64
import hashlib
import json
import tarfile
from io import BytesIO
from pathlib import Path
from unittest.mock import Mock
from urllib.error import HTTPError

import publish_npm
import pytest

PACKAGE = "@uniquedivine/encrypt-secrets-linux-arm64"
VERSION = "0.1.0"
REGISTRY_URL = (
    "https://registry.npmjs.org/%40uniquedivine%2Fencrypt-secrets-linux-arm64/0.1.0"
)


@pytest.fixture
def archive(tmp_path: Path) -> Path:
    archive_path = tmp_path / "test-package.tgz"
    manifest = json.dumps({"name": PACKAGE, "version": VERSION}).encode()
    with tarfile.open(archive_path, "w:gz") as package:
        member = tarfile.TarInfo("package/package.json")
        member.size = len(manifest)
        package.addfile(member, BytesIO(manifest))
    return archive_path


@pytest.fixture
def registry(monkeypatch: pytest.MonkeyPatch) -> Mock:
    request = Mock()
    monkeypatch.setattr(publish_npm, "urlopen", request)
    return request


@pytest.fixture
def npm(monkeypatch: pytest.MonkeyPatch) -> Mock:
    run = Mock()
    monkeypatch.setattr(publish_npm.subprocess, "run", run)
    return run


def test_publishes_when_package_version_is_missing(
    archive: Path, registry: Mock, npm: Mock
) -> None:
    registry.side_effect = HTTPError(REGISTRY_URL, 404, "Not found", {}, None)

    publish_npm.publish(archive)

    registry.assert_called_once_with(REGISTRY_URL, timeout=15)
    npm.assert_called_once_with(
        ["npx", "--yes", "npm@12.2.0", "publish", str(archive), "--access", "public"],
        check=True,
    )


def test_skips_publishing_when_registry_has_identical_archive(
    archive: Path, registry: Mock, npm: Mock
) -> None:
    digest = hashlib.sha512(archive.read_bytes()).digest()
    integrity = "sha512-" + base64.b64encode(digest).decode()
    registry.return_value = BytesIO(
        json.dumps({"dist": {"integrity": integrity}}).encode()
    )

    publish_npm.publish(archive)

    registry.assert_called_once_with(REGISTRY_URL, timeout=15)
    npm.assert_not_called()


def test_refuses_publishing_when_registry_has_different_archive(
    archive: Path, registry: Mock, npm: Mock
) -> None:
    registry.return_value = BytesIO(b'{"dist":{"integrity":"sha512-other"}}')

    with pytest.raises(ValueError, match="already has a different archive"):
        publish_npm.publish(archive)

    npm.assert_not_called()


def test_refuses_publishing_when_registry_is_unavailable(
    archive: Path, registry: Mock, npm: Mock
) -> None:
    registry.side_effect = HTTPError(REGISTRY_URL, 503, "Unavailable", {}, None)

    with pytest.raises(HTTPError, match="503"):
        publish_npm.publish(archive)

    npm.assert_not_called()
