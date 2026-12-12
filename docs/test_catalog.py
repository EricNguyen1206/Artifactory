import importlib.util
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from urllib.parse import unquote, urlsplit

ROOT = Path(__file__).resolve().parents[1]
SKILL = ".agents/skills/wu-dev/SKILL.md"


class DocumentTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        for directory in ("docs/plans", "docs/specs", ".agents/skills/wu-dev"):
            (self.root / directory).mkdir(parents=True)
        (self.root / SKILL).write_text("---\nname: wu-dev\ndescription: Test\n---\n")
        (self.root / "docs/ARCHITECTURE.md").write_text("")
        (self.root / "docs/README.md").write_text("```\n[example](missing)\n```")
        (self.root / "docs/plans/2026-01-01-demo.md").write_text(
            "**Spec:** docs/specs/2026-01-01-demo-design.md\n"
        )
        (self.root / "docs/specs/2026-01-01-demo-design.md").touch()

    def check_documents(self, root):
        docs = root / "docs"
        paths = [root / SKILL, docs / "README.md", docs / "ARCHITECTURE.md"]
        for directory in (docs, docs / "plans", docs / "specs"):
            self.assertFalse(directory.is_symlink(), directory)
            paths.extend(directory.glob("*.md"))
        for path in dict.fromkeys(paths):
            owner = str(path.relative_to(root))
            self.assertFalse(path.is_symlink(), owner)
            self.assertTrue(path.is_file(), owner)
            source = path.read_text()
            if owner == SKILL:
                header = re.match(r"---\n(.*?)\n---(?:\n|$)", source, re.S)
                self.assertIsNotNone(header, owner)
                self.assertRegex(header[1], r"(?m)^name: wu-dev$", owner)
                self.assertRegex(header[1], r"(?m)^description: +\S", owner)
            if path.name == "ARCHITECTURE.md":
                self.assertLess(len(source.splitlines()), 200, owner)

            body = re.sub(r"(?ms)^ {0,3}(`{3,}|~{3,})[^\n]*\n.*?^ {0,3}\1[ \t]*$", "", source)
            if path.parent in (docs / "plans", docs / "specs"):
                is_plan = path.parent == docs / "plans"
                header = "Spec" if is_plan else "Supersedes"
                date = r"\d{4}-\d{2}-\d{2}"
                suffix = "" if is_plan else "-design"
                name = re.fullmatch(date + r"-([a-z0-9]+(?:-[a-z0-9]+)*)" + suffix, path.stem)
                self.assertIsNotNone(name, owner)
                references = re.findall(rf"^\*\*{header}:\*\* (.+)$", body, re.M)
                if is_plan or f"**{header}:" in body:
                    self.assertEqual(len(references), 1, owner)
                    reference = references[0]
                    self.assertRegex(reference, rf"^docs/specs/{date}-{name[1]}-design\.md$", owner)
                    target = root / reference
                    self.assertFalse(target.is_symlink(), owner)
                    self.assertTrue(target.is_file(), f"{owner}: {reference}")
                    if not is_plan:
                        self.assertLess(target.name, path.name, owner)

            for link in re.findall(r"\]\(([^)]+)\)", body):
                url = urlsplit(link)
                if url.scheme or url.netloc or not url.path:
                    continue
                target = Path(os.path.abspath(path.parent / unquote(url.path)))
                message = f"{owner}: {link}"
                self.assertTrue(target.is_relative_to(root), message)
                current = root
                for part in target.relative_to(root).parts:
                    self.assertNotEqual(part.casefold(), "archived", message)
                    current /= part
                    self.assertFalse(current.is_symlink(), message)
                self.assertTrue(target.exists(), message)

    def test_active_references(self):
        sentinel = self.root / "docs/plans/archived"
        sentinel.mkdir()
        (sentinel / "invalid.md").write_text("[missing](missing)")
        self.check_documents(self.root)
        for owner, bad in [
            ("docs/README.md", "[broken](missing.md)"),
            ("docs/README.md", "[forbidden](plans/archived/invalid.md)"),
            ("docs/plans/2026-01-01-demo.md", "**Spec:** docs/specs/2026-01-01-other-design.md"),
            ("docs/plans/2026-01-01-demo.md", "```\n**Spec:** docs/specs/2026-01-01-demo-design.md\n```"),
            ("docs/specs/2026-01-01-demo-design.md", "**Supersedes:** docs/specs/2025-01-01-demo-design.md"),
            (SKILL, "---\nname: wu-dev\n---"),
            (SKILL, (self.root / SKILL).read_text() + "[broken](missing.md)"),
        ]:
            with self.subTest(owner=owner):
                path = self.root / owner
                original = path.read_text()
                path.write_text(bad)
                with self.assertRaisesRegex(AssertionError, re.escape(owner)):
                    self.check_documents(self.root)
                path.write_text(original)

    def test_architecture_limit(self):
        path = self.root / "docs/ARCHITECTURE.md"
        path.write_text("line\n" * 199)
        self.check_documents(self.root)
        path.write_text("line\n" * 200)
        with self.assertRaisesRegex(AssertionError, "ARCHITECTURE.md"):
            self.check_documents(self.root)

    def test_repository(self):
        self.check_documents(ROOT)


class CatalogTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        subprocess.run(["git", "init", "-q"], cwd=self.root, check=True)
        (self.root / "docs").mkdir()
        self.script = self.root / "docs/scan_ui.py"
        shutil.copy(ROOT / "docs/scan_ui.py", self.script)
        components = self.root / "crates/ui/src/components"
        components.mkdir(parents=True)
        components.with_suffix(".rs").write_text("pub use demo::*;\npub use unknown::*;")
        (components / "demo.rs").write_text("impl Render for Demo {}")
        self.page = self.root / "docs/storybook.html"
        self.page.write_text('<script id="inventory">[]</script>')

    def test_missing_dependencies(self):
        result = subprocess.run([sys.executable, "-I", "-S", self.script, "--check"], capture_output=True)
        self.assertEqual(result.returncode, 2)
        self.assertIn(b"tree-sitter", result.stderr)

    def test_check_preserves_bytes(self):
        if not all(importlib.util.find_spec(name) for name in (
            "tree_sitter", "tree_sitter_rust", "tree_sitter_typescript"
        )):
            self.skipTest("Install scanner dependencies per docs/DESIGN.md")
        command = [sys.executable, self.script]
        before = self.page.read_bytes()
        result = subprocess.run([*command, "--check"], capture_output=True)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(self.page.read_bytes(), before)
        subprocess.run(command, check=True, capture_output=True)
        self.assertIn(b'"Demo"', self.page.read_bytes())
        result = subprocess.run([*command, "--check"], capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(b"unknown", result.stderr)
        self.page.write_text('<script id="inventory">invalid</script>')
        result = subprocess.run([*command, "--check"], capture_output=True)
        self.assertEqual(result.returncode, 2)
