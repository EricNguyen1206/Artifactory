import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from urllib.error import HTTPError
from urllib.request import urlopen
from unittest.mock import patch, MagicMock

from script import verify_ui


class VisualTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.baselines = self.root / verify_ui.BASELINE_DIR
        self.baselines.mkdir(parents=True)
        host = patch.object(sys, "platform", "darwin")
        host.start()
        self.addCleanup(host.stop)

    def test_missing_baseline(self):
        with patch("subprocess.run") as runner:
            self.assertEqual(verify_ui.native(self.root), "BLOCKED")
            runner.assert_not_called()
        for name in ("verify", "verify_ui.py"):
            shutil.copy(Path("script") / name, self.root / name)
        subprocess.run(["git", "init", "-q"], cwd=self.root, check=True)
        subprocess.run(["git", "-c", "user.name=Test", "-c", "user.email=test@example.org",
                        "commit", "--allow-empty", "-qm", "base"], cwd=self.root, check=True)
        (self.root / ".git/info/exclude").write_text("*\n")
        result = subprocess.run([sys.executable, "-S", "verify", "ui"], cwd=self.root,
                                text=True, capture_output=True)
        self.assertEqual(result.returncode, 2, result)
        self.assertIn("BLOCKED native", result.stdout)

    def test_unsupported_host(self):
        with patch.object(sys, "platform", "linux"):
            self.assertEqual(verify_ui.native(self.root), "BLOCKED")

    @patch.dict(os.environ, UPDATE_BASELINE="1", VISUAL_TEST_OUTPUT_DIR=str(verify_ui.BASELINE_DIR))
    def test_no_update(self):
        for name in verify_ui.BASELINE_NAMES:
            (self.baselines / (name + ".png")).write_bytes(b"reviewed")
        with patch("subprocess.run") as runner:
            runner.return_value.returncode = 0
            runner.return_value.stdout = "Passed: 5\nFailed: 0\n"
            self.assertEqual(verify_ui.native(self.root), "PASS")
            child_env = runner.call_args.kwargs["env"]
            self.assertNotIn("UPDATE_BASELINE", child_env)
            self.assertNotIn("VISUAL_TEST_OUTPUT_DIR", child_env)
            runner.return_value.stdout = ""
            self.assertEqual(verify_ui.native(self.root), "BLOCKED")

    def test_disposable_comparison(self):
        cargo = self.root / "cargo"
        cargo.write_text(
            "#!/bin/sh\n"
            f"cmp actual.png {verify_ui.BASELINE_DIR}/project_panel.png || exit 1\n"
            "echo 'Passed: 5'\necho 'Failed: 0'\n"
        )
        cargo.chmod(0o755)
        for name in verify_ui.BASELINE_NAMES:
            (self.baselines / (name + ".png")).write_bytes(b"reviewed")
        with patch.dict(os.environ, PATH=str(self.root) + os.pathsep + os.environ["PATH"]):
            actual = self.root / "actual.png"
            actual.write_bytes(b"reviewed")
            self.assertEqual(verify_ui.native(self.root), "PASS")
            actual.write_bytes(b"different")
            self.assertEqual(verify_ui.native(self.root), "FAIL")

    def test_preview_server(self):
        for name in (*verify_ui.ASSETS, "private.txt"):
            path = self.root / name
            path.parent.mkdir(exist_ok=True, parents=True)
            path.write_bytes(b"test")
        with self.assertRaises(HTTPError) as response:
            with verify_ui.serve(self.root.resolve()) as url:
                with urlopen(url, timeout=2) as gallery:
                    self.assertEqual(gallery.read(), b"test")
                urlopen(url.removesuffix(verify_ui.GALLERY) + "private.txt", timeout=2)
        self.assertEqual(response.exception.code, 404)
        response.exception.close()
        with self.assertRaises(OSError):
            urlopen(url, timeout=2)

    def test_absent_browser(self):
        with patch.dict(sys.modules, {"playwright.sync_api": None}):
            self.assertEqual(verify_ui.browser(self.root), "BLOCKED")

    def test_broken_gallery(self):
        page = MagicMock()
        callbacks = {}
        page.on.side_effect = callbacks.__setitem__
        page.goto.side_effect = lambda url: callbacks["pageerror"]("broken script")
        with self.assertRaisesRegex(AssertionError, "broken script"):
            verify_ui.preview(page, "file:///storybook.html")
