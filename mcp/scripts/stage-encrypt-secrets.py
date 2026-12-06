"""Add the published native dependency to an MCP release checkout.

Run after source-tree tests. Development runs can use a locally built helper.
"""

import json
import sys
from pathlib import Path
from urllib.parse import quote
from urllib.request import urlopen


def main() -> None:
    server, = sys.argv[1:]
    root = Path(__file__).resolve().parents[1]
    version = json.loads((root / "encrypt-secrets-version.json").read_text())["version"]
    if server in ("slack", "discord"):
        name = "@uniquedivine/encrypt-secrets"
        targets = ("linux-x64", "linux-arm64", "darwin-x64", "darwin-arm64")
        dependencies = {f"{name}-{target}": version for target in targets}
        for package in (name, *dependencies):
            url = f"https://registry.npmjs.org/{quote(package, safe='')}/{version}"
            with urlopen(url, timeout=15) as response:
                metadata = json.load(response)
            if (
                metadata.get("version") != version
                or metadata.get("repository", {}).get("url")
                != "git+https://github.com/Unique-Divine/jiyuu.git"
                or (package == name and metadata.get("optionalDependencies") != dependencies)
            ):
                raise SystemExit(f"Expected the Jiyuu release of {package}@{version}")
        path = root / server / "package.json"
        manifest = json.loads(path.read_text())
        manifest.setdefault("dependencies", {})[name] = version
        path.write_text(json.dumps(manifest, indent=2) + "\n")
    elif server == "telegram":
        name = "uniquedivine-encrypt-secrets"
        with urlopen(f"https://pypi.org/pypi/{name}/{version}/json", timeout=15) as response:
            metadata = json.load(response)
        platforms = (
            "manylinux2014_x86_64", "manylinux2014_aarch64",
            "musllinux_1_2_x86_64", "musllinux_1_2_aarch64",
            "macosx_11_0_x86_64", "macosx_11_0_arm64",
        )
        wheels = {
            f"uniquedivine_encrypt_secrets-{version}-py3-none-{platform}.whl"
            for platform in platforms
        }
        available = {item["filename"] for item in metadata.get("urls", []) if not item.get("yanked")}
        if (
            metadata.get("info", {}).get("project_urls", {}).get("Source")
            != "https://github.com/Unique-Divine/jiyuu/tree/main/encrypt-secrets"
            or not wheels.issubset(available)
        ):
            raise SystemExit(f"Expected all Jiyuu wheels for {name}=={version}")
        path = root / server / "pyproject.toml"
        text = path.read_text()
        marker = "\ndependencies = [\n"
        if text.count(marker) != 1:
            raise SystemExit("Telegram project dependency table missing")
        path.write_text(text.replace(marker, f'{marker}    "{name}=={version}",\n', 1))
    else:
        raise SystemExit(f"Unknown MCP: {server}")


if __name__ == "__main__":
    main()
