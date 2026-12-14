import importlib.util
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import tempfile
import time
import unittest
from unittest.mock import patch


VERIFY = Path(__file__).resolve().parents[1] / "script/verify"


class ReportTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        for directory in ("script", "crates/a"):
            (self.root / directory).mkdir(parents=True)
        (self.root / "Cargo.toml").touch()
        self.executable("script/clippy", "touch .git/side-effect")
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
        env.setdefault("GITHUB_OUTPUT", os.devnull)
        result = subprocess.run(
            [VERIFY, *args], cwd=self.root, text=True, capture_output=True,
            env=dict(os.environ, PATH=f"{self.root}:{os.environ['PATH']}", **env),
        )
        self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
        return result.stdout

    def test_forced_full(self):
        self.change.unlink()
        self.addCleanup(os.chdir, Path.cwd())
        os.chdir(self.root)
        head = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
        packages = [
            {"name": name, "manifest_path": f"components/pages/{name}/Cargo.toml"}
            for name in ("wu_shell", "db_client", "ai_workflow")
        ]
        verifier = runpy.run_path(str(VERIFY))
        with patch.dict(os.environ, PATH=f"{self.root}:{os.environ['PATH']}",
                        GRAPH=json.dumps({"packages": packages})):
            plan = verifier["ci_plan"](head, full=True)
        self.assertEqual(plan["mode"], "full")
        self.assertTrue(plan["reason"])
        self.assertEqual(plan["sha"], head)
        self.assertFalse(plan["paths"])
        required = {"fmt", "check", "clippy", "scanner", "catalog", "workflow"}
        self.assertTrue(required.issubset(plan["phases"]))
        commands = verifier["phase_commands"]
        self.assertEqual(commands(plan, "check"), [["cargo", "check", "--locked", "--workspace"]])
        tests = [command for phase in plan["phases"] for command in commands(plan, phase)
                 if command[:2] == ["cargo", "test"]]
        self.assertCountEqual(tests, [["cargo", "test", "--locked", "-p", package["name"]]
                                      for package in packages])

    def test_partition(self):
        verifier = runpy.run_path(str(VERIFY))
        (self.root / "docs").mkdir()
        (self.root / "docs/scan_ui.py").touch()
        subprocess.run(["git", "add", "docs/scan_ui.py"], cwd=self.root, check=True)
        subprocess.run(["git", "-c", "user.name=Test", "-c", "user.email=test@example.org",
                        "commit", "-qm", "scanner"], cwd=self.root, check=True)
        base = subprocess.check_output(
            ["git", "rev-parse", "HEAD"], cwd=self.root, text=True
        ).strip()
        packages = [
            {"name": name, "manifest_path": f"{directory}/{name}/Cargo.toml",
             "dependencies": [{"path": "crates/a"}] if name != "a" else [],
             "targets": [{"test": name != "no_tests", "doctest": False}]}
            for directory, name in (("crates", "a"), ("crates", "no_tests"),
                                    ("components/pages", "wu_shell"),
                                    ("components/pages", "db_client"),
                                    ("components/pages", "ai_workflow"))
        ]
        self.addCleanup(os.chdir, Path.cwd())
        os.chdir(self.root)
        with patch.dict(os.environ, PATH=f"{self.root}:{os.environ['PATH']}",
                        GRAPH=json.dumps({"packages": packages})):
            for workspace in (False, True):
                if workspace:
                    Path("Cargo.lock").touch()
                plan = verifier["ci_plan"](base)
                commands = verifier["phase_commands"]
                for phase, name in (("affected", "a"), ("components", "wu_shell"),
                                    ("db_client", "db_client"), ("ai_workflow", "ai_workflow")):
                    self.assertEqual(commands(plan, phase), [["cargo", "test", "--locked", "-p", name]])
                self.assertEqual("--workspace" in commands(plan, "check")[0], workspace)
                if not workspace:
                    self.assertIn("wu_shell", plan["consumers"])
                    self.assertNotIn("harness", plan["phases"])
                    self.assertIn("scanner", plan["phases"])

    def test_precedence(self):
        summarize = runpy.run_path(str(VERIFY))["summarize"]
        self.assertEqual(summarize(["PASS", "N/A"]), ("PASS", 0))
        self.assertEqual(summarize(["PASS", "SKIP"]), ("PARTIAL", 2))
        self.assertEqual(summarize(["BLOCKED"]), ("PARTIAL", 2))
        self.assertEqual(summarize(["SKIP", "FAIL"]), ("FAIL", 1))
        self.assertEqual(summarize([]), ("PARTIAL", 2))

    def test_ci_stops_after_first_package_failure(self):
        with tempfile.TemporaryDirectory() as runner:
            base = subprocess.check_output(
                ["git", "rev-parse", "HEAD"], cwd=self.root, text=True
            ).strip()
            packages = [
                {"name": name, "manifest_path": f"crates/{name}/Cargo.toml"}
                for name in ("a", "b")
            ]
            Path(self.root, "crates/b").mkdir()
            Path(self.root, "crates/b/lib.rs").touch()
            env = dict(RUNNER_TEMP=runner, BEFORE=base, GRAPH=json.dumps({"packages": packages}),
                       GITHUB_OUTPUT=str(Path(runner, "outputs")))
            self.verify(0, "ci-plan", **env)
            self.executable("script/clippy", 'echo "$@" >> attempts\nexit 17')
            output = self.verify(1, "ci-phase", "clippy", **env)
            self.assertEqual((self.root / "attempts").read_text().splitlines(), ["-p a"])
            self.assertIn("::error", output)
            self.assertIn("17", output)
            self.assertEqual(output.count("::group::"), output.count("::endgroup::"))
            records = Path(runner, "wu-results.jsonl").read_text().splitlines()
            result = json.loads(records[-1])
            self.assertEqual(result["package"], "a")
            self.assertEqual(result["status"], "FAIL")

    @unittest.skipUnless(os.name == "posix", "CI process groups require POSIX")
    def test_timeout_stops_child(self):
        run_check = runpy.run_path(str(VERIFY))["run_check"]
        marker = self.root / "child-survived"
        script = self.root / "stall"
        self.executable("stall", '(sleep 2; touch "$1") &\nwait')

        started = time.monotonic()
        status = run_check([str(script), str(marker)], False, timeout_seconds=0.5)
        self.assertEqual(status, "FAIL")
        self.assertLess(time.monotonic() - started, 2)
        time.sleep(2)
        self.assertFalse(marker.exists())

    def test_incomplete_evidence(self):
        with tempfile.TemporaryDirectory() as runner:
            summary = Path(runner, "summary")
            env = dict(RUNNER_TEMP=runner, GITHUB_STEP_SUMMARY=str(summary),
                       BEFORE=subprocess.check_output(
                           ["git", "rev-parse", "HEAD"], cwd=self.root, text=True
                       ).strip())
            self.verify(0, "ci-plan", **env)
            self.verify(0, "ci-phase", "diff", **env)
            self.verify(2, "ci-summary", **env)
            self.assertIn("PARTIAL", summary.read_text())
            output = "running 1 test\ntest result: ok. 1 passed; 0 failed; 0 ignored\nrunning 5 tests"
            self.verify(2, "ci-phase", "affected", OUTPUT=output, **env)
            self.executable("script/clippy", "exit 17")
            self.verify(1, "ci-phase", "clippy", **env)
            self.verify(1, "ci-summary", **env)
            self.assertIn("FAIL", summary.read_text())
            with Path(runner, "wu-results.jsonl").open("a") as stream:
                stream.write('{"phase":')
            self.verify(1, "ci-summary", **env)

    def test_ci_success_and_tampered_results(self):
        with tempfile.TemporaryDirectory() as runner:
            summary = Path(runner, "summary")
            env = dict(RUNNER_TEMP=runner, GITHUB_STEP_SUMMARY=str(summary),
                       BEFORE=subprocess.check_output(
                           ["git", "rev-parse", "HEAD"], cwd=self.root, text=True
                       ).strip(), OUTPUT="test result: ok. 2 passed; 0 failed; 1 ignored")
            self.verify(0, "ci-plan", **env)
            plan = json.loads(Path(runner, "wu-plan.json").read_text())
            for phase in plan["phases"]:
                self.verify(0, "ci-phase", phase, **env)
            self.verify(0, "ci-summary", **env)
            self.assertIn("2 passed, 0 failed, 1 ignored", summary.read_text())
            results = Path(runner, "wu-results.jsonl")
            rows = [json.loads(line) for line in results.read_text().splitlines()]
            for counts, code in (
                ({"passed": None}, 2),
                ({"passed": 0}, 2),
                ({"failed": 1}, 1),
                ({"passed": None, "failed": 1}, 1),
            ):
                with self.subTest(counts=counts):
                    modified = [*rows[:-1], dict(rows[-1], **counts)]
                    results.write_text("".join(json.dumps(row) + "\n" for row in modified))
                    self.verify(code, "ci-summary", **env)
            rows[-1]["package"] = "unrelated"
            results.write_text("".join(json.dumps(row) + "\n" for row in rows))
            self.verify(2, "ci-summary", **env)

    def test_checkout_failure_without_plan(self):
        with tempfile.TemporaryDirectory() as runner:
            summary = Path(runner, "summary")
            self.verify(1, "ci-summary", RUNNER_TEMP=runner, GITHUB_STEP_SUMMARY=str(summary),
                        CI_STEPS=json.dumps({"checkout": {"outcome": "failure"}}))
            self.assertIn("checkout | FAIL", summary.read_text())

    def test_summary_escaping(self):
        with tempfile.TemporaryDirectory() as runner:
            summary = Path(runner, "summary")
            jobs = {"linux": {"result": "success", "outputs": {"status": "PASS"}},
                    "mac|<bad>\n": {"result": "failure", "outputs": {}}}
            self.verify(1, "ci-final", GITHUB_STEP_SUMMARY=str(summary),
                        CI_JOBS=json.dumps(jobs))
            text = summary.read_text()
            self.assertIn("Stage | Status | Duration | Details", text)
            self.assertNotIn("<bad>", text)
            self.assertNotIn("mac|", text)
            self.assertIn("FAIL", text)

    def test_final_keeps_partial_and_skipped_distinct(self):
        with tempfile.TemporaryDirectory() as runner:
            summary = Path(runner, "summary")
            jobs = {"validate": {"result": "failure", "outputs": {"status": "PARTIAL"}},
                    "linux": {"result": "skipped"}, "macos": {"result": "skipped"}}
            self.verify(2, "ci-final", GITHUB_STEP_SUMMARY=str(summary),
                        CI_JOBS=json.dumps(jobs))
            self.assertIn("validate | PARTIAL", summary.read_text())
            self.assertIn("macos | SKIPPED", summary.read_text())
            jobs["validate"]["outputs"]["status"] = "PASS"
            self.verify(1, "ci-final", GITHUB_STEP_SUMMARY=str(summary),
                        CI_JOBS=json.dumps(jobs))

    def test_zero_matches(self):
        for output in ("", "test result: ok. 0 passed; 0 failed; 1 ignored; 0 measured"):
            self.assertIn("PARTIAL", self.verify(2, OUTPUT=output))

    def test_required_package_evidence_in_cli_and_phases(self):
        passed = "running 1 test\ntest result: ok. 1 passed; 0 failed; 0 ignored"
        empty = "running 0 tests\ntest result: ok. 0 passed; 0 failed; 0 ignored"
        failed = "running 1 test\ntest result: FAILED. 0 passed; 1 failed; 0 ignored"
        with tempfile.TemporaryDirectory() as runner:
            env = dict(RUNNER_TEMP=runner, GITHUB_STEP_SUMMARY=str(Path(runner, "summary")),
                       BEFORE=subprocess.check_output(
                           ["git", "rev-parse", "HEAD"], cwd=self.root, text=True
                       ).strip())
            self.verify(0, "ci-plan", **env)
            plan = json.loads(Path(runner, "wu-plan.json").read_text())
            for phase in plan["phases"]:
                if phase != "affected":
                    self.verify(0, "ci-phase", phase, OUTPUT=passed, **env)
            results = Path(runner, "wu-results.jsonl")
            other_phases = results.read_text()
            self.verify(2, "ci-summary", **env)
            for output, code in (
                ("", 2),
                (empty, 2),
                ("running 1 test\ntest result: ok. 0 passed; 0 failed; 1 ignored", 2),
                (empty + "; 0 measured; 1 filtered out", 2),
                ("running 2 tests\ntest result: ok. 1 passed; 0 failed; 0 ignored", 2),
                (passed + "; 0 measured; 3 filtered out", 0),
                (passed + "; 0 measured; 3 filtered out; finished in 0.01s", 0),
                (passed + "; 0 meas", 2),
                (passed + "; 0 measured; 3 filtered", 2),
                (passed + "; 0 measured; 3 filtered out; finished in 0.", 2),
                (passed.replace("ok.", "FAILED."), 1),
                (failed + "; 0 meas", 1),
                (failed.replace("FAILED.", "ok.") + "; 0 meas", 1),
                ("running 3 tests\ntest result: ok. 1 passed; 0 failed; 1 ignored; 1 measured", 0),
                (passed + "\nrunning 2 tests", 2),
                ("running 2 tests\n" + passed, 2),
                (passed + "\ntest result: ok. 1 passed;", 2),
                (failed + "\n" + empty, 1),
                (failed + "\nrunning 2 tests", 1),
                (empty + "\n" + passed, 0),
            ):
                with self.subTest(output=output):
                    self.verify(code, "targeted", OUTPUT=output)
                    results.write_text(other_phases)
                    self.verify(code, "ci-phase", "affected", OUTPUT=output, **env)
                    self.verify(code, "ci-summary", **env)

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
        self.assertFalse((self.root / ".git/side-effect").exists())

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
