import importlib.util
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import tempfile
import unittest


VERIFY = Path(__file__).resolve().parents[1] / "script/verify"


class ReportTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        for directory in ("script", "crates/a"):
            (self.root / directory).mkdir(parents=True)
        (self.root / "Cargo.toml").touch()
        self.executable("script/clippy", "touch side-effect")
        self.executable("cargo", """
case "$1" in
metadata) if test -n "$GRAPH"; then echo "$GRAPH"; exit 0; fi; echo '{"packages":[{"name":"a","manifest_path":"crates/a/Cargo.toml"}]}' ;;
test) if test "$4" = b; then exit 0; fi; printf '%s\n' "$OUTPUT" ;;
check) exit "${CHECK:-0}" ;;
esac
""")
        for args in (["init", "-q"], ["add", "."],
                     ["-c", "user.name=Test", "-c", "user.email=test@example.org",
                      "commit", "-qm", "seed"]):
            subprocess.run(["git", *args], cwd=self.root, check=True)
        self.change = self.root / "crates/a/lib.rs"
        self.change.touch()

    def executable(self, name, body):
        script = self.root / name
        script.write_text("#!/bin/sh\n" + body)
        script.chmod(0o755)

    def verify(self, expected, *args, **env):
        result = subprocess.run(
            [VERIFY, *args], cwd=self.root, text=True, capture_output=True,
            env=dict(os.environ, PATH=f"{self.root}:{os.environ['PATH']}", **env),
        )
        self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
        return result.stdout

    def test_precedence(self):
        summarize = runpy.run_path(str(VERIFY))["summarize"]
        self.assertEqual(summarize(["PASS", "N/A"]), ("PASS", 0))
        self.assertEqual(summarize(["PASS", "SKIP"]), ("PARTIAL", 2))
        self.assertEqual(summarize(["BLOCKED"]), ("PARTIAL", 2))
        self.assertEqual(summarize(["SKIP", "FAIL"]), ("FAIL", 1))
        self.assertEqual(summarize([]), ("PARTIAL", 2))

    def test_zero_matches(self):
        for output in ("", "test result: ok. 0 passed; 0 failed; 1 ignored; 0 measured"):
            self.assertIn("PARTIAL", self.verify(2, OUTPUT=output))

    def test_mixed_suites(self):
        output = "\n".join(
            f"test result: \033[32mok\033[0m. {count} passed; 0 failed; 1 ignored; 0 measured"
            for count in (0, 2, 1)
        )
        report = self.verify(0, OUTPUT=output, CARGO_TERM_COLOR="always")
        self.assertIn("3 passed", report)
        self.assertIn("3 ignored", report)

    def test_workspace_per_package(self):
        (self.root / "Cargo.toml").write_text("[workspace]\n")
        packages = [
            {"name": name, "manifest_path": f"crates/{name}/Cargo.toml",
             "targets": [{"test": True}]}
            for name in ("a", "b")
        ]
        output = "test result: ok. 1 passed; 0 failed; 0 ignored"
        report = self.verify(2, GRAPH=json.dumps({"packages": packages}), OUTPUT=output)
        self.assertIn("cargo test --locked -p a", report)
        self.assertIn("cargo test --locked -p b", report)
        self.assertIn("PARTIAL", report)
        packages[1]["targets"] = [{"test": False, "doctest": False}]
        report = self.verify(0, GRAPH=json.dumps({"packages": packages}), OUTPUT=output)
        self.assertIn("N/A b has no test targets", report)

    def test_failure(self):
        self.assertIn("exit 17", self.verify(1, CHECK="17"))

    def test_missing_tool(self):
        (self.root / "script/clippy").chmod(0o644)
        self.assertIn("BLOCKED", self.verify(2))

    def test_empty(self):
        self.change.unlink()
        self.assertIn("PARTIAL", self.verify(2))

    def test_dry_run(self):
        self.assertIn("Planned only", self.verify(0, "--dry-run", CHECK="1"))
        self.assertFalse((self.root / "side-effect").exists())

    def test_quick(self):
        report = self.verify(0, "quick")
        self.assertIn("cargo check --locked -p a", report)
        self.assertNotIn("cargo test", report)

    def test_untracked_whitespace(self):
        self.change.write_text("bad  \n")
        self.assertIn("trailing whitespace", self.verify(1, "quick"))
        self.change.write_bytes(b"binary\0  \n")
        target = self.root / ".git/sentinel"
        target.write_text("bad  \n")
        (self.change.parent / "link").symlink_to(target)
        self.verify(0, "quick")
        self.assertEqual(subprocess.check_output(["git", "diff", "--cached"], cwd=self.root), b"")

    def test_inventory_for_source_only_changes(self):
        if not all(importlib.util.find_spec(name) for name in (
            "tree_sitter", "tree_sitter_rust", "tree_sitter_typescript"
        )):
            self.skipTest("Install scanner dependencies per docs/DESIGN.md")
        (self.root / "docs").mkdir()
        scanner = self.root / "docs/scan_ui.py"
        shutil.copy(VERIFY.parents[1] / "docs/scan_ui.py", scanner)
        from docs.test_catalog import token_fixture
        token_fixture(self.root)
        (self.root / "docs/storybook.html").write_text(
            '<template data-story="shared.demo">Demo</template><script type="application/json" id="helper-owners">[]</script>'
            '<script type="application/json" id="ui-tokens">{}</script><script type="application/json" id="inventory">[]</script><script type="application/json" id="ui-contract">[]</script>')
        self.design = self.root / "docs/DESIGN.md"
        self.design.write_text("""Base8 maps to 4, 8 and 10
<!-- ui-owners:start -->
| package | domain | scope |
| --- | --- | --- |
| a | framework | framework |
| web | web | framework |
<!-- ui-owners:end -->
<!-- ui-page-edges:start -->
| page | dependencies |
| --- | --- |
<!-- ui-page-edges:end -->
<!-- ui-rules:start -->
| owner | module | symbol | kind | level | role | aliases | story |
| --- | --- | --- | --- | --- | --- | --- | --- |
| a | * | Demo | Render | Atoms | Badge | - | shared.demo |
| web | * | Demo | React | Atoms | Badge | - | - |
<!-- ui-rules:end -->
""")
        (self.root / "crates/a/Cargo.toml").touch()
        web = self.change.with_suffix(".tsx")
        web.write_text("function Demo() { return <div/> }")
        self.change.write_text("impl Render for Demo {}")
        subprocess.run(["python3", scanner], cwd=self.root, check=True, capture_output=True,
                       env=dict(os.environ, PATH=f"{self.root}:{os.environ['PATH']}"))
        subprocess.run(["git", "add", "."], cwd=self.root, check=True)
        subprocess.run(["git", "-c", "user.name=Test", "-c", "user.email=test@example.org",
                        "commit", "-qm", "catalog"], cwd=self.root, check=True)
        for source in (self.change, web):
            original = source.read_text()
            source.write_text("\n" + original)
            for mode in ("quick", "targeted"):
                self.assertIn("Stale inventory", self.verify(1, mode))
            source.write_text(original)

    def test_components_scan(self):
        self.change.unlink()
        change = self.root / "components/pages/agent_chat/src/chat_view.rs"
        change.parent.mkdir(parents=True)
        change.touch()
        (self.root / "docs").mkdir()
        (self.root / "docs/scan_ui.py").touch()
        subprocess.run(["git", "add", "docs/scan_ui.py"], cwd=self.root, check=True)
        subprocess.run(["git", "-c", "user.name=Test", "-c", "user.email=test@example.org",
                        "commit", "-qm", "scanner"], cwd=self.root, check=True)
        metadata = {"packages": [
            {"name": "ui", "manifest_path": "components/Cargo.toml"},
            {"name": "agent_chat", "manifest_path": "components/pages/agent_chat/Cargo.toml"},
        ]}
        for mode in ("quick", "targeted"):
            with self.subTest(mode=mode):
                report = self.verify(0, mode, "--dry-run", GRAPH=json.dumps(metadata))
                self.assertIn("$ python3 docs/scan_ui.py --check", report)
