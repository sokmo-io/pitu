"""Check a release tag from the workspace root with Python 3.11 or later."""
import re
import sys
import tomllib
from datetime import date
from pathlib import Path


def manifest(path):
    with path.open("rb") as file:
        return tomllib.load(file)


def dated_entry(version):
    heading = rf"^## \[{re.escape(version)}\] - (\d{{4}}-\d{{2}}-\d{{2}})$"
    changelog = Path("CHANGELOG.md").read_text(encoding="utf-8")
    match = re.search(heading, changelog, re.MULTILINE)
    if not match:
        return False
    try:
        date.fromisoformat(match[1])
    except ValueError:
        return False
    return True


def problems(tag):
    try:
        workspace = manifest(Path("Cargo.toml"))["workspace"]
        version = workspace["package"]["version"]
        members = workspace["members"]
    except (OSError, ValueError, KeyError, TypeError):
        yield "Check the workspace version and members in Cargo.toml."
        return
    if not isinstance(version, str) or not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        yield "Use a version in the form X.Y.Z in Cargo.toml."
        return
    if tag != f"v{version}":
        yield f"The tag must be v{version} to match Cargo.toml."

    if not isinstance(members, list) or not all(isinstance(m, str) for m in members):
        yield "List the workspace members as paths in Cargo.toml."
        members = []
    for member in members:
        path = Path(member) / "Cargo.toml"
        try:
            package = manifest(path)["package"]
            declared = package.get("version")
        except (OSError, ValueError, KeyError, AttributeError):
            yield f"Could not read the package in {path}."
            continue
        if package.get("publish") is False:
            continue
        if declared not in (None, {"workspace": True}, version):
            yield f"Set the package version in {path} to {version} or inherit it from the workspace."

    try:
        dated = dated_entry(version)
    except (OSError, UnicodeError):
        yield "Could not read CHANGELOG.md."
        return
    if not dated:
        yield f"Add a heading like '## [{version}] - YYYY-MM-DD' with the release date in CHANGELOG.md."


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("Give one release tag in the form vX.Y.Z.")
    errors = list(problems(sys.argv[1]))
    for error in errors:
        print(error, file=sys.stderr)
    sys.exit(bool(errors))
