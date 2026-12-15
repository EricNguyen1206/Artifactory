import os
from pathlib import Path
import runpy
import subprocess
import tempfile
import textwrap
import unittest


ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ROOT / ".github/workflows/build-linux.yml"
LINUX_WORKFLOWS = (WORKFLOW, WORKFLOW.with_name("ci-pipeline-check.yml"))


class WorkflowTests(unittest.TestCase):
    def test_gpui_native_c_build(self):
        workflow = WORKFLOW.with_name("gpui-native-c.yml").read_text()
        self.assertIn("branches: [rewrite/gpui-native-c]", workflow)
        self.assertIn("permissions:\n  contents: read", workflow)
        for step in ("macos-15", "ubuntu-24.04", "bun-version: 1.4.5",
                     "bun install --frozen-lockfile --ignore-scripts", "bun run provision",
                     "src/smoke.ts", "cargo test --locked -p wu --bin wu gpui_c_",
                     "cargo test --locked -p workflow_runtime --lib gpui_c_recovery",
                     "--gpui-native-c-probe"):
            self.assertIn(step, workflow)
        self.assertLess(workflow.index("src/smoke.ts"), workflow.index("actions/upload-artifact"))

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

    def test_linux_dependencies(self):
        for path in LINUX_WORKFLOWS:
            with self.subTest(workflow=path.name):
                workflow = path.read_text()
                self.assertIn("runs-on: ubuntu-24.04", workflow)
                self.assertIn("run: ./script/ci-linux-deps", workflow)
        script = ROOT / "script/ci-linux-deps"
        self.assertTrue(os.access(script, os.X_OK), script)
        setup = script.read_text().replace("\\\n", " ")
        packages = next(line.split() for line in setup.splitlines() if "apt-get install" in line)
        for package in ("ffmpeg", "mesa-vulkan-drivers", "libvulkan1", "mold", "rsync"):
            with self.subTest(package=package):
                self.assertIn(package, packages)

    def test_mold_is_scoped_to_native_linux(self):
        native_flags = "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS: "
        for path in LINUX_WORKFLOWS:
            with self.subTest(workflow=path.name):
                workflow = path.read_text()
                self.assertNotRegex(workflow, r"(?m)^\s*(?:CARGO_ENCODED_)?RUSTFLAGS:")
                flags = [line.strip() for line in workflow.splitlines() if "-fuse-ld=mold" in line]
                self.assertTrue(flags)
                for line in flags:
                    self.assertTrue(line.startswith(native_flags), line)
                    self.assertIn("-C symbol-mangling-version=v0", line)
                    self.assertIn("--cfg tokio_unstable", line)
                    self.assertIn("-C link-arg=-fuse-ld=mold", line)

    def test_linux_reclaims_test_outputs_before_release(self):
        workflow = WORKFLOW.read_text()
        tests = workflow.index("run: cargo test -p db_client -p ai_workflow")
        cleanup = workflow.index('rm -rf -- "$GITHUB_WORKSPACE/target/debug"')
        build = workflow.index("run: cargo build --release -p wu")
        self.assertLess(tests, cleanup)
        self.assertLess(cleanup, build)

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
