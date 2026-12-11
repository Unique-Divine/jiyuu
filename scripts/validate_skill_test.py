import shutil
import subprocess
import sys
from pathlib import Path

import pytest

from validate_skill import validate_skill


VALID_FRONTMATTER = "name: sample\ndescription: A sample skill."
VALIDATOR = Path(__file__).with_name("validate_skill.py")


def write_skill(directory: Path, frontmatter: str = VALID_FRONTMATTER) -> Path:
    directory.mkdir(parents=True)
    (directory / "SKILL.md").write_text(
        f"---\n{frontmatter}\n---\n\n# Sample\n", encoding="utf-8"
    )
    return directory


def run_validator(
    *directories: Path, script: Path = VALIDATOR
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(script), *(str(directory) for directory in directories)],
        check=False,
        capture_output=True,
        text=True,
    )


def test_valid_skill(tmp_path: Path) -> None:
    skill = write_skill(tmp_path / "sample")
    assert validate_skill(skill) == (True, "Skill frontmatter is valid.")


@pytest.mark.parametrize(
    ("frontmatter", "expected"),
    [
        ("name: [", "Invalid YAML in frontmatter"),
        ("name: sample", "Missing 'description' in frontmatter"),
    ],
)
def test_bad_frontmatter(tmp_path: Path, frontmatter: str, expected: str) -> None:
    skill = write_skill(tmp_path / "sample", frontmatter)
    valid, message = validate_skill(skill)
    assert not valid
    assert expected in message


def test_nested_routers(tmp_path: Path) -> None:
    skill = write_skill(tmp_path / "sample")
    nested = [
        write_skill(skill / "examples" / "demo") / "SKILL.md",
        write_skill(skill / "references") / "SKILL.md",
    ]
    valid, message = validate_skill(skill)
    assert not valid
    assert message.splitlines() == [
        "Only <skill>/SKILL.md is allowed. Invalid paths:",
        *(str(path) for path in nested),
    ]


@pytest.mark.parametrize("private", [True, False])
def test_private_skill_metadata(tmp_path: Path, private: bool) -> None:
    skill = write_skill(
        tmp_path / "boku" / "priv-skills" / "sample",
        f"{VALID_FRONTMATTER}\nmetadata:\n  private: {str(private).lower()}",
    )
    valid, message = validate_skill(skill)
    assert valid is private
    if not private:
        assert "require metadata.private: true" in message


def test_public_checkout_rejects_private_metadata(tmp_path: Path) -> None:
    checkout = tmp_path / "checkout"
    script = checkout / "scripts" / VALIDATOR.name
    script.parent.mkdir(parents=True)
    shutil.copyfile(VALIDATOR, script)
    skill = write_skill(
        checkout / "ai-skills" / "sample",
        f"{VALID_FRONTMATTER}\nmetadata:\n  private: true",
    )
    result = run_validator(skill, script=script)
    assert result.returncode == 1
    assert "Public skills in jiyuu/ai-skills must omit metadata.private" in result.stdout


def test_cli_checks_every_directory(tmp_path: Path) -> None:
    first = write_skill(tmp_path / "first")
    second = write_skill(tmp_path / "second")
    assert run_validator(first, second).returncode == 0

    nested = write_skill(first / "references") / "SKILL.md"
    result = run_validator(first, second)
    assert result.returncode == 1
    assert str(nested) in result.stdout
    assert f"{second}: Skill frontmatter is valid." in result.stdout
