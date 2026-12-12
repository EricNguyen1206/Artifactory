from io import StringIO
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
        streams = patch.multiple(sys, stdout=StringIO(), stderr=StringIO())
        streams.start()
        self.addCleanup(streams.stop)
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.baselines = self.root / verify_ui.BASELINE_DIR
        self.baselines.mkdir(parents=True)
        host = patch.object(sys, "platform", "darwin")
        host.start()
        self.addCleanup(host.stop)

    def test_component_token_paths(self):
        root = Path(__file__).resolve().parents[1]
        gallery = (root / verify_ui.GALLERY).read_text()
        for name in ("spacing.rs", "typography.rs"):
            source = f"components/styles/{name}"
            with self.subTest(source=source):
                self.assertIn(source, verify_ui.ASSETS)
                self.assertIn(f"read('{source}')", gallery)
                self.assertTrue((root / source).is_file())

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
            output = Path(child_env["VISUAL_TEST_OUTPUT_DIR"])
            self.assertTrue(output.is_absolute())
            self.assertEqual(output.parent, self.root.resolve() / "target/visual_tests")
            self.assertEqual(list(output.iterdir()), [])
            runner.return_value.stdout = ""
            self.assertEqual(verify_ui.native(self.root), "BLOCKED")
            self.assertNotEqual(str(output), runner.call_args.kwargs["env"]["VISUAL_TEST_OUTPUT_DIR"])

    def test_symlinked_baseline(self):
        for name in verify_ui.BASELINE_NAMES:
            (self.baselines / (name + ".png")).write_bytes(b"reviewed")
        fixture = self.baselines / "project_panel.png"
        output = self.root / "target/visual_tests/project_panel.png"
        output.parent.mkdir(parents=True)
        fixture.rename(output)
        fixture.symlink_to(output)
        with patch("subprocess.run") as runner:
            self.assertEqual(verify_ui.native(self.root), "BLOCKED")
            runner.assert_not_called()

    def test_disposable_comparison(self):
        cargo = self.root / "cargo"
        cargo.write_text(
            "#!/bin/sh -u\n"
            'test -n "$VISUAL_TEST_OUTPUT_DIR" || exit 1\n'
            'cp actual.png "$VISUAL_TEST_OUTPUT_DIR/project_panel.png" || exit 1\n'
            f"cmp actual.png {verify_ui.BASELINE_DIR}/project_panel.png || exit 1\n"
            "echo 'Passed: 5'\necho 'Failed: 0'\n"
        )
        cargo.chmod(0o755)
        for name in verify_ui.BASELINE_NAMES:
            (self.baselines / (name + ".png")).write_bytes(b"reviewed")
        previous = self.root / "target/visual_tests/project_panel.png"
        previous.parent.mkdir(parents=True)
        previous.hardlink_to(self.baselines / previous.name)
        with patch.dict(os.environ, PATH=str(self.root) + os.pathsep + os.environ["PATH"]):
            actual = self.root / "actual.png"
            actual.write_bytes(b"reviewed")
            self.assertEqual(verify_ui.native(self.root), "PASS")
            actual.write_bytes(b"different")
            self.assertEqual(verify_ui.native(self.root), "FAIL")

        self.assertEqual(previous.read_bytes(), b"reviewed")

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

    def test_swatches_match_css(self):
        item = dict(name="Wu Dark", appearance="dark", style={"background": "#181a21"})
        for swatches in ([["text", "#181a21"]], [["background", "#ffffff"]]):
            page = MagicMock()
            page.evaluate.side_effect = [{"themes": [item]}, item]
            page.locator.return_value.evaluate_all.return_value = swatches
            with self.assertRaisesRegex(AssertionError, "swatch"):
                verify_ui.check_tokens(page, "Bản lưu từ Wu")

    def test_token_failure_then_reload(self):
        page = MagicMock()
        with patch.object(verify_ui, "check_tokens") as check:
            verify_ui.preview_tokens(page, "http://localhost/docs/storybook.html")
        page.route.assert_called_once()
        page.reload.assert_called_once()
        self.assertEqual([call.args[1] for call in check.call_args_list],
                         ["Không đọc được source. Đang hiển thị bản lưu.", "Đang dùng source"])

    def test_missing_gallery_level(self):
        page = MagicMock()
        tokens = patch.object(verify_ui, "check_tokens")
        tokens.start()
        self.addCleanup(tokens.stop)
        page.locator.return_value.all_text_contents.return_value = []
        with self.assertRaisesRegex(AssertionError, "Atoms"):
            verify_ui.preview(page, "file:///storybook.html")

    @patch.object(verify_ui, "check_tokens")
    def test_broken_gallery(self, check_tokens):
        page = MagicMock()
        callbacks = {}
        page.on.side_effect = callbacks.__setitem__
        page.goto.side_effect = lambda url: callbacks["pageerror"]("broken script")
        with self.assertRaisesRegex(AssertionError, "broken script"):
            verify_ui.preview(page, "file:///storybook.html")
