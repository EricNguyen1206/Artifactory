import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


class ArchiveTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        self.plans = self.root / "docs/plans"
        self.specs = self.root / "docs/specs"
        self.plans.mkdir(parents=True)
        self.specs.mkdir()
        shutil.copy(Path(__file__).with_name("finish.py"), self.root / "docs")
        self.old = self.specs / "2026-01-01-key-design.md"
        self.old.write_text("original")
        self.html = self.specs / "2026-01-01-key.html"
        self.html.write_text("preview")
        self.current = self.specs / "2026-01-02-key-design.md"
        self.current.write_text(f"**Supersedes:** docs/specs/{self.old.name}\n")
        self.first = self.plans / "2026-01-03-key.md"
        self.second = self.plans / "2026-01-04-key.md"
        self.completed = f"**Spec:** docs/specs/{self.current.name}\n- [x] done\n"
        self.first.write_text(self.completed)
        self.second.write_text(self.completed)

    def finish(self, plan, *options, interrupt=False):
        command = ["docs/finish.py"]
        if interrupt:
            command = ["-c", """
import runpy
from pathlib import Path
unlink = Path.unlink
def fail(path, *args, **kwargs):
    if path.name == "2026-01-01-key-design.md":
        raise PermissionError("second unlink")
    return unlink(path, *args, **kwargs)
Path.unlink = fail
runpy.run_path("docs/finish.py", run_name="__main__")
"""]
        return subprocess.run(
            [sys.executable, *command, str(plan.relative_to(self.root)), *options],
            cwd=self.root, capture_output=True, text=True,
            env=dict(os.environ, WU_FINISH_STATE=str(self.root / "state")),
        )

    def success(self, plan, *options):
        result = self.finish(plan, *options)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_shared_design(self):
        self.success(self.first)
        self.success(self.second)
        self.assertFalse(self.first.exists() or self.second.exists())
        self.assertFalse(self.old.exists() or self.html.exists())
        self.assertIn(self.old.name, self.current.read_text())
        self.assertNotIn("**Supersedes:**", self.current.read_text())

    def test_last_consumer(self):
        pending = f"**Spec:** docs/specs/{self.old.name}\n- [ ] work"
        self.second.write_text(pending)
        self.success(self.first)
        self.assertTrue(self.old.exists() and self.html.exists())
        self.second.write_text(pending.replace("[ ]", "[x]"))
        self.success(self.second)
        self.assertFalse(self.old.exists() or self.html.exists())
        self.assertTrue(self.current.exists())

    def test_collision(self):
        destination = self.specs / "archived"
        destination.mkdir()
        (destination / self.html.name).write_text("occupied")
        before = {p: p.read_bytes() for p in (self.first, self.old, self.html, self.current)}
        self.assertNotEqual(self.finish(self.first).returncode, 0)
        self.assertEqual(before, {p: p.read_bytes() for p in before})
        self.assertEqual(self.first.stat().st_nlink, 1)

    def test_dry_run(self):
        self.success(self.first, "--dry-run")
        self.assertEqual(set(self.plans.iterdir()), {self.first, self.second})
        self.assertEqual(set(self.specs.iterdir()), {self.current, self.html, self.old})
        self.assertFalse((self.root / "state").exists())

    def test_fences(self):
        self.first.write_text(self.completed + "~~~md\n- [ ] example\n~~~\n")
        self.success(self.first)

    def test_unchecked(self):
        self.first.write_text(self.completed + "- [ ] work")
        self.assertNotEqual(self.finish(self.first).returncode, 0)

    def test_only_example(self):
        self.first.write_text(self.completed.replace("- [x] done", "```\n- [x] done\n```"))
        self.assertNotEqual(self.finish(self.first).returncode, 0)

    def test_cross_feature(self):
        self.current.write_text("**Supersedes:** docs/specs/2026-01-01-other-design.md")
        (self.specs / "2026-01-01-other-design.md").touch()
        self.assertNotEqual(self.finish(self.first).returncode, 0)

    def test_symlink(self):
        self.html.unlink()
        self.html.symlink_to(self.current)
        self.assertNotEqual(self.finish(self.first).returncode, 0)
        self.assertTrue(self.first.exists())

    def test_missing(self):
        self.old.unlink()
        self.assertNotEqual(self.finish(self.first).returncode, 0)
        self.first.unlink()
        self.assertNotEqual(self.finish(self.first).returncode, 0)

    def test_retry(self):
        self.assertIn("second unlink", self.finish(self.first, interrupt=True).stderr)
        self.assertFalse(self.first.exists())
        self.success(self.first)
        self.assertFalse(self.old.exists() or self.html.exists())
        self.success(self.first)

    def test_replaced_source(self):
        self.assertIn("second unlink", self.finish(self.first, interrupt=True).stderr)
        self.old.unlink()
        self.old.write_text("replacement")
        self.assertNotEqual(self.finish(self.first).returncode, 0)
        self.assertEqual(self.old.read_text(), "replacement")

    def test_retry_with_new_consumer(self):
        self.assertIn("second unlink", self.finish(self.first, interrupt=True).stderr)
        self.second.write_text(f"**Spec:** docs/specs/{self.old.name}\n- [ ] work")
        self.success(self.first)
        self.assertTrue(self.old.exists() and self.html.exists())
        self.assertEqual(self.old.stat().st_nlink, 1)
        self.assertEqual(self.html.stat().st_nlink, 1)
        self.second.write_text(self.second.read_text().replace("[ ]", "[x]"))
        self.success(self.second)
        self.assertFalse(self.old.exists() or self.html.exists())
        self.success(self.first)

    def test_three_generations(self):
        newest = self.specs / "2026-01-03-key-design.md"
        newest.write_text(f"**Supersedes:** docs/specs/{self.current.name}\n")
        self.first.write_text(self.completed.replace(self.current.name, newest.name))
        self.second.write_text(self.completed.replace(self.current.name, self.old.name))
        self.success(self.first)
        self.assertFalse(self.current.exists())
        self.assertTrue(self.old.exists() and self.html.exists())
        self.assertIn(f"**Supersedes:** docs/specs/{self.old.name}", newest.read_text())
        self.success(self.second)
        self.assertFalse(self.old.exists() or self.html.exists())
        self.assertNotIn("**Supersedes:**", newest.read_text())

    def test_middle_generation_finishes_last(self):
        newest = self.specs / "2026-01-03-key-design.md"
        newest.write_text(f"**Supersedes:** docs/specs/{self.current.name}\n")
        self.first.write_text(self.completed.replace(self.current.name, newest.name))
        self.success(self.first)
        self.assertTrue(self.current.exists())
        self.success(self.second)
        self.assertFalse(self.current.exists() or self.old.exists() or self.html.exists())
        self.assertNotIn("**Supersedes:**", newest.read_text())

    def test_retry_with_edited_successor(self):
        self.assertIn("second unlink", self.finish(self.first, interrupt=True).stderr)
        self.current.write_text("different")
        self.assertNotEqual(self.finish(self.first).returncode, 0)
        self.assertTrue(self.old.exists() and self.html.exists())
        self.assertEqual(self.current.read_text(), "different")
