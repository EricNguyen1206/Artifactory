import os
from pathlib import Path
import runpy
import subprocess
import tempfile
import textwrap
import unittest


ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ROOT / ".github/workflows/build-linux.yml"


class WorkflowTests(unittest.TestCase):
    def test_ui_contract(self):
        workflow = WORKFLOW.with_name("ui-contract.yml").read_text()
        self.assertIn("on: pull_request\n", workflow)
        self.assertIn("permissions:\n  contents: read", workflow)
        self.assertNotIn("write", workflow)
        self.assertNotIn("paths", workflow)
        for step in ('python-version: "3.12"', "rustup show active-toolchain",
                     "python3 docs/scan_ui.py --check", "python3 -m unittest docs.test_catalog",
                     "tree-sitter==0.27.0", "tree-sitter-rust==0.24.2", "tree-sitter-typescript==0.23.2"):
            self.assertIn(step, workflow)

    def test_matrix(self):
        workflow = WORKFLOW.read_text()
        self.assertIn('branches:\n      - dev\n    paths-ignore:\n      - ".agents/**"\n'
                      '      - "docs/**"\n    tags:\n      - "v*"', workflow)
        self.assertIn("if: ${{ inputs.skip_tests != true }}\n"
                      "        run: cargo test -p db_client -p ai_workflow", workflow)
        self.assertIn("run: cargo build --release -p wu", workflow)
        self.assertIn("fetch-depth: 0", workflow)
        step = next(step for step in workflow.split("      - name: ")
                    if "./script/verify targeted" in step)
        self.assertIn("BEFORE: ${{ github.event.before }}", step)
        selection = textwrap.dedent(step.split("run: |\n", 1)[1])

        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        root = Path(temporary.name)

        def git(*args):
            return subprocess.check_output(["git", *args], cwd=root, text=True).strip()

        git("init", "-q")
        git("config", "user.name", "Fixture")
        git("config", "user.email", "fixture@example.org")
        (root / "script").mkdir()
        verifier = root / "script/verify"
        verifier.write_text('#!/bin/sh\nprintf "%s\\n" "$@"\nexit "$RESULT"\n')
        verifier.chmod(0o755)
        git("add", ".")
        git("commit", "-qm", "base")
        base = git("rev-parse", "HEAD")
        git("commit", "--allow-empty", "-qm", "old tip")
        old_tip = git("rev-parse", "HEAD")
        git("checkout", "-q", "--detach", base)

        def check(expected, before=base, event="push", ref="refs/heads/dev", result=0):
            process = subprocess.run(
                ["bash", "-e", "-c", selection], cwd=root, text=True, capture_output=True,
                env=dict(os.environ, BEFORE=before, GITHUB_EVENT_NAME=event,
                         GITHUB_REF=ref, RESULT=str(result)),
            )
            self.assertEqual(process.returncode, result, process.stderr)
            self.assertEqual(process.stdout.splitlines(), expected)

        (root / "crates/demo").mkdir(parents=True)
        (root / "crates/demo/lib.rs").touch()
        git("add", ".")
        git("commit", "-qm", "Rust only")
        check(["targeted", "--base", base])
        (root / "docs").mkdir()
        (root / "docs/demo.md").touch()
        git("add", ".")
        git("commit", "-qm", "mixed push")
        check(["targeted", "--base", base], result=2)
        verify = runpy.run_path(str(ROOT / "script/verify"))
        paths = set(git("diff", "--name-only", base).splitlines())
        selection_scope = verify["classify"](base, paths, {
            "workspace_root": str(root),
            "packages": [{"name": "demo", "manifest_path": "crates/demo/Cargo.toml"}],
        })
        self.assertEqual(selection_scope.owners, {"demo"})
        self.assertEqual(selection_scope.harness, {"docs/demo.md"})

        for before in ("", "0" * 40, "f" * 40, old_tip):
            with self.subTest(before=before):
                check(["full"], before)
        check([], ref="refs/tags/v1")
        check([], event="workflow_dispatch")
