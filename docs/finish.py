"""Archive a completed Wu plan and its explicitly replaced design."""

import argparse
import datetime
import os
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def active(path, kind):
    folder = ROOT / "docs" / kind
    source = ROOT / path
    suffix = "-design" if kind == "specs" else ""
    match = re.fullmatch(
        r"(\d{4}-\d{2}-\d{2})-([a-z0-9]+(?:-[a-z0-9]+)*)" + suffix + r"\.md",
        source.name,
    )
    if not match or source.parent != folder or folder.resolve() != folder or source.is_symlink():
        raise ValueError(f"Invalid active {kind} path: {path}")
    return source, datetime.date.fromisoformat(match[1]), match[2]


def field(content, name, optional=False):
    lines = [line for line in content.splitlines() if line.startswith(f"**{name}:**")]
    if optional and not lines:
        return None
    if len(lines) != 1 or not (value := lines[0].split("**", 2)[2].strip()):
        raise ValueError(f"Expected one **{name}:** path")
    return value


def sources(plan_path):
    plan, _, feature = active(plan_path, "plans")
    content = plan.read_text(encoding="utf-8")
    tasks = re.findall(r"^\s*(?:[-*+]|\d+\.)\s+\[([ xX])\]", content, re.M)
    if not tasks or " " in tasks:
        raise ValueError("Plan needs completed checkboxes and no open tasks")
    current, date, key = active(field(content, "Spec"), "specs")
    if key != feature:
        raise ValueError("Plan and spec feature keys differ")
    previous = field(current.read_text(encoding="utf-8"), "Supersedes", optional=True)
    if not previous:
        return [plan]
    old, old_date, old_key = active(previous, "specs")
    if old_key != key or old_date >= date:
        raise ValueError("Supersedes must identify an older design for the same feature")
    return [plan, old]


def archive(files, dry_run):
    linked = []
    try:
        for source in files:
            folder = source.parent / "archived"
            if folder.is_symlink() or not source.is_file():
                raise ValueError(f"Unsafe destination or missing file for {source}")
            target = folder / source.name
            print(f"{source.relative_to(ROOT)} -> {target.relative_to(ROOT)}")
            if not dry_run:
                folder.mkdir(exist_ok=True)
                # Hard links reserve every destination without listing or replacing archived files.
                os.link(source, target)
                linked.append(target)
    except (OSError, ValueError):
        for target in reversed(linked):
            target.unlink()
        raise
    if not dry_run:
        for source in files:
            source.unlink()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("plan")
    parser.add_argument("--dry-run", action="store_true")
    arguments = parser.parse_args()
    try:
        archive(sources(arguments.plan), arguments.dry_run)
    except (OSError, ValueError) as error:
        parser.error(str(error))
