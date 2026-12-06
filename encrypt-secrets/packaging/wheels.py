"""Build platform-tagged wheels from the same verified files as npm."""

import base64
import csv
import hashlib
import io
import sys
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo


PLATFORMS = {
    "linux-x64": ("manylinux2014_x86_64", "musllinux_1_2_x86_64"),
    "linux-arm64": ("manylinux2014_aarch64", "musllinux_1_2_aarch64"),
    "darwin-x64": ("macosx_11_0_x86_64",),
    "darwin-arm64": ("macosx_11_0_arm64",),
}

LAUNCHER = b"""import os
import sys
from pathlib import Path


def binary_path() -> Path:
    return Path(__file__).with_name("encrypt-secrets")


def main() -> None:
    binary = binary_path()
    os.execv(binary, [str(binary), *sys.argv[1:]])
"""


def build(version: str, stage: Path, output: Path) -> None:
    packaging_dir = Path(__file__).resolve().parent
    license_text = (packaging_dir.parents[1] / "LICENSE").read_bytes()
    readme = (packaging_dir.parent / "README.md").read_text(encoding="utf-8")
    module = "uniquedivine_encrypt_secrets"
    dist_info = f"{module}-{version}.dist-info"
    for platform, tags in PLATFORMS.items():
        binary = (stage / platform / "bin/encrypt-secrets").read_bytes()
        for tag in tags:
            wheel_tag = f"py3-none-{tag}"
            records = io.StringIO()
            record = csv.writer(records, lineterminator="\n")
            files = {
                f"{module}/__init__.py": LAUNCHER,
                f"{module}/encrypt-secrets": binary,
                f"{dist_info}/METADATA": (
                    f"Metadata-Version: 2.4\nName: uniquedivine-encrypt-secrets\n"
                    f"Version: {version}\nSummary: Pipe-based encrypted local credential storage\n"
                    "Requires-Python: >=3.10\nLicense-Expression: MIT\nLicense-File: LICENSE\n"
                    "Project-URL: Source, https://github.com/Unique-Divine/jiyuu/tree/main/encrypt-secrets\n"
                    "Description-Content-Type: text/markdown\n\n"
                    f"{readme}"
                ).encode(),
                f"{dist_info}/WHEEL": (
                    "Wheel-Version: 1.0\nRoot-Is-Purelib: false\n"
                    f"Tag: {wheel_tag}\n"
                ).encode(),
                f"{dist_info}/licenses/LICENSE": license_text,
                f"{dist_info}/entry_points.txt": (
                    f"[console_scripts]\nencrypt-secrets = {module}:main\n"
                ).encode(),
            }
            with ZipFile(output / f"{module}-{version}-{wheel_tag}.whl", "w") as archive:
                for name, content in files.items():
                    info = ZipInfo(name)
                    info.create_system = 3
                    info.external_attr = (0o100755 if name.endswith("/encrypt-secrets") else 0o100644) << 16
                    archive.writestr(info, content, compress_type=ZIP_DEFLATED)
                    digest = base64.urlsafe_b64encode(hashlib.sha256(content).digest())
                    record.writerow((name, f"sha256={digest.rstrip(b'=').decode()}", len(content)))
                path = f"{dist_info}/RECORD"
                record.writerow((path, "", ""))
                archive.writestr(path, records.getvalue())


if __name__ == "__main__":
    version, stage, output = sys.argv[1:]
    build(version, Path(stage), Path(output))
