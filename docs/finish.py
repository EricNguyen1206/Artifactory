"""Archive a completed Wu plan and its explicitly replaced design."""

import argparse
import datetime
import hashlib
import json
import os
import re
import stat
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PLANS = ROOT / "docs/plans"
SPECS = ROOT / "docs/specs"
JOURNAL = PLANS / ".finish.json"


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


def prose(content):
    fence = None
    for index, line in enumerate(content.splitlines(keepends=True)):
        if fence:
            if line.strip().startswith(fence) and not line.strip().strip(fence[0]):
                fence = None
        elif match := re.match(r"\s*(`{3,}|~{3,})", line):
            fence = match[1]
        else:
            yield index, line


def field(content, name, optional=False):
    lines = [line for _, line in prose(content) if line.startswith(f"**{name}:**")]
    if optional and not lines:
        return None
    if len(lines) != 1 or not (value := lines[0].split("**", 2)[2].strip()):
        raise ValueError(f"Expected one **{name}:** path")
    return value


def design(plan):
    _, _, feature = active(plan, "plans")
    content = plan.read_text(encoding="utf-8")
    current, _, key = active(field(content, "Spec"), "specs")
    if key != feature or not current.is_file():
        raise ValueError(f"Missing or mismatched spec for {plan}")
    return current


def predecessor(current):
    _, date, key = active(current, "specs")
    previous = field(current.read_text(encoding="utf-8"), "Supersedes", optional=True)
    if previous:
        old, old_date, old_key = active(previous, "specs")
        if old_key != key or old_date >= date or not old.is_file():
            raise ValueError("Supersedes must identify an older design for the same feature")
        return old


def successor(old):
    _, _, key = active(old, "specs")
    matches = [
        candidate
        for candidate in SPECS.glob(f"????-??-??-{key}-design.md")
        if candidate != old and predecessor(candidate) == old
    ]
    if len(matches) > 1:
        raise ValueError(f"Ambiguous successors for {old}")
    return matches[0] if matches else None


def identity(path):
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode):
        raise ValueError(f"Expected regular file: {path}")
    return [info.st_dev, info.st_ino]


def digest(content):
    return hashlib.sha256(content).hexdigest()


def receipt(plan):
    if directory := os.getenv("WU_FINISH_STATE"):
        return Path(directory) / plan.name
    git_dir = subprocess.check_output(
        ["git", "rev-parse", "--absolute-git-dir"], cwd=ROOT, text=True
    ).strip()
    return Path(git_dir) / "wu-finish" / plan.name


def companion(old):
    return old.with_name(old.name.removesuffix("-design.md") + ".html")


def pending(plan):
    identity(JOURNAL)
    data = json.loads(JOURNAL.read_bytes())
    files = [ROOT / path for path in data["paths"]]
    if not files or files[0] != plan:
        raise ValueError("Retry the interrupted plan first")
    if len(files) > 1:
        _, newer, feature = active(data["successor"], "specs")
        if feature != active(plan, "plans")[2]:
            raise ValueError("Invalid journal feature")
        html = None
        for path in files[1:]:
            if path == html:
                html = None
                continue
            old, date, key = active(path, "specs")
            if key != feature or date >= newer:
                raise ValueError("Invalid journal design")
            newer = date
            html = companion(old)
    return files, data


def sources(plan_path: str) -> list[Path]:
    plan, _, _ = active(plan_path, "plans")
    if os.path.lexists(JOURNAL):
        return pending(plan)[0]
    if not plan.exists():
        proof = receipt(plan)
        if proof.is_file() and re.fullmatch(r"[0-9a-f]{64}", proof.read_text()):
            print(f"Already completed {plan.name}")
            return []
        raise ValueError(f"Unknown plan: {plan}")
    current = design(plan)
    content = "".join(line for _, line in prose(plan.read_text(encoding="utf-8")))
    tasks = re.findall(r"^\s*(?:[-*+]|\d+[.)])\s+\[([ xX])\](?=\s|$)", content, re.M)
    if not tasks or " " in tasks:
        raise ValueError("Plan needs completed checkboxes and no open tasks")
    consumers = {design(other) for other in PLANS.glob("*.md") if other != plan}
    old = current if current not in consumers and successor(current) else predecessor(current)
    files = [plan]
    while old and old not in consumers:
        files.append(old)
        html = companion(old)
        if os.path.lexists(html):
            files.append(html)
        old = predecessor(old)
    return files


def atomic_write(path, content, exclusive=False):
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as stream:
        temporary = Path(stream.name)
        stream.write(content)
    try:
        if exclusive:
            os.link(temporary, path)
        else:
            if path.exists():
                temporary.chmod(stat.S_IMODE(path.stat().st_mode))
            temporary.replace(path)
    finally:
        temporary.unlink(missing_ok=True)


def consume(content, files, deferred):
    lines = content.decode().splitlines(keepends=True)
    for index, line in prose(content.decode()):
        if line.startswith("**Supersedes:**"):
            newline = "\r\n" if line.endswith("\r\n") else "\n"
            history = [
                f"**Superseded:** {path.relative_to(ROOT)}"
                for path in files[1:] if path.suffix == ".md"
            ]
            if deferred:
                history.append(f"**Supersedes:** {deferred}")
            lines[index] = newline.join(history) + (newline if line.endswith("\n") else "")
            return "".join(lines).encode()
    raise ValueError("Missing Supersedes header")


def prepare(files):
    data = {
        "paths": [str(path.relative_to(ROOT)) for path in files],
        "identities": [identity(path) for path in files],
        "digests": [digest(path.read_bytes()) for path in files],
    }
    if len(files) > 1:
        current = successor(files[1])
        if not current:
            raise ValueError("Missing successor")
        data["successor"] = str(current.relative_to(ROOT))
        content = current.read_bytes()
        data["before"] = digest(content)
        designs = [path for path in files[1:] if path.suffix == ".md"]
        for newer, older in zip(designs, designs[1:]):
            if successor(older) != newer:
                raise ValueError(f"Invalid design chain at {older}")
        deferred = predecessor(designs[-1])
        data["deferred"] = str(deferred.relative_to(ROOT)) if deferred else None
        data["after"] = digest(consume(content, files, data["deferred"]))
    return data


def archive(files: list[Path], dry_run: bool) -> None:
    if not files:
        return
    plan = files[0]
    retry = os.path.lexists(JOURNAL)
    if retry:
        files, data = pending(plan)
    else:
        data = prepare(files)
    defer_from = len(files)
    if len(files) > 1:
        current = ROOT / data["successor"]
        identity(current)
        if digest(current.read_bytes()) not in (data["before"], data["after"]):
            raise ValueError(f"Successor changed: {current}")
        consumers = {design(other) for other in PLANS.glob("*.md") if other != plan}
        for index, path in enumerate(files[1:], start=1):
            if path in consumers:
                if not retry or digest(current.read_bytes()) != data["before"]:
                    raise ValueError(f"Design still needed: {path}")
                defer_from = index
                break
    proof = receipt(plan)
    moves = []
    for source, expected, checksum in zip(files, data["identities"], data["digests"], strict=True):
        target = source.parent / "archived" / source.name
        if target.parent.is_symlink():
            raise ValueError(f"Unsafe destination: {target}")
        present = os.path.lexists(source)
        if present and (identity(source) != expected or digest(source.read_bytes()) != checksum):
            raise ValueError(f"Source changed: {source}")
        reserved = os.path.lexists(target)
        if reserved and (not retry or identity(target) != expected):
            raise ValueError(f"Destination occupied: {target}")
        if not present and not reserved:
            raise ValueError(f"Missing source and reservation: {source}")
        if len(moves) < defer_from:
            print(f"{source.relative_to(ROOT)} -> {target.relative_to(ROOT)}")
        elif not present:
            raise ValueError(f"Cannot defer missing source: {source}")
        else:
            print(f"Deferring {source.relative_to(ROOT)}")
        moves.append((source, target, expected, present, reserved))
    if dry_run:
        return
    proof.parent.mkdir(parents=True, exist_ok=True)
    if defer_from < len(files):
        # Release only our own reservations while their active copies still exist.
        for source, target, expected, present, reserved in moves[defer_from:]:
            if reserved:
                if identity(source) != expected or identity(target) != expected:
                    raise ValueError(f"Reservation changed: {source}")
                target.unlink()
        data["deferred"] = data["paths"][defer_from]
        for name in ("paths", "identities", "digests"):
            data[name] = data[name][:defer_from]
        moves = moves[:defer_from]
        files = files[:defer_from]
        if len(files) > 1:
            content = current.read_bytes()
            if digest(content) != data["before"]:
                raise ValueError(f"Successor changed: {current}")
            data["after"] = digest(consume(content, files, data["deferred"]))
        atomic_write(JOURNAL, json.dumps(data).encode())
    if not retry:
        atomic_write(JOURNAL, json.dumps(data).encode(), exclusive=True)
    for source, target, expected, present, reserved in moves:
        if not reserved:
            target.parent.mkdir(exist_ok=True)
            os.link(source, target, follow_symlinks=False)
    for move, checksum in zip(moves, data["digests"], strict=True):
        source, target, expected, present, reserved = move
        if present:
            if identity(source) != expected or identity(target) != expected:
                raise ValueError(f"Reservation changed: {source}")
            if digest(source.read_bytes()) != checksum:
                raise ValueError(f"Source changed: {source}")
            source.unlink()
    if len(files) > 1:
        current = ROOT / data["successor"]
        identity(current)
        content = current.read_bytes()
        if digest(content) != data["after"]:
            if digest(content) != data["before"]:
                raise ValueError(f"Successor changed: {current}")
            updated = consume(content, files, data["deferred"])
            if digest(updated) != data["after"]:
                raise ValueError("Invalid successor update")
            atomic_write(current, updated)
    atomic_write(proof, data["digests"][0].encode())
    JOURNAL.unlink()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("plan")
    parser.add_argument("--dry-run", action="store_true")
    arguments = parser.parse_args()
    try:
        archive(sources(arguments.plan), arguments.dry_run)
    except (OSError, ValueError, KeyError, TypeError, subprocess.CalledProcessError) as error:
        parser.error(str(error))
