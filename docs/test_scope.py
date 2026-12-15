import json
import os
from pathlib import Path
import runpy
import subprocess
import tempfile
import unittest
from unittest.mock import patch


VERIFY = Path(__file__).resolve().parents[1] / "script/verify"


class ScopeTests(unittest.TestCase):
    def setUp(self):
        self.verify = runpy.run_path(str(VERIFY))
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.addCleanup(os.chdir, Path.cwd())
        os.chdir(temporary.name)
        self.git("init", "-q")
        self.git("config", "user.email", "fixture@example.org")
        self.git("config", "user.name", "Fixture")
        for path in ["crates/a/source", "removed", "staged", "dirty", ".gitignore"]:
            self.write(path, "ignored\n")
        self.git("add", ".")
        self.git("commit", "-qm", "seed")

    def write(self, path, content="edited"):
        file = Path(path)
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(content)

    def git(self, *args):
        subprocess.run(["git", *args], check=True)

    def cli(self, *args):
        return subprocess.run([VERIFY, "--dry-run", *args], text=True, capture_output=True)

    def test_gpui_native_ui_uses_node_without_cargo(self):
        self.write("Cargo.toml", "invalid if read")
        self.git("add", "Cargo.toml")
        self.git("commit", "-qm", "baseline")
        self.write("ui/gpui-native/src/About.tsx")
        self.write("ui/gpui-native/src/dev.test.mjs")
        result = self.cli("targeted")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("node --test ui/gpui-native/src/dev.test.mjs", result.stdout)
        self.assertNotIn("cargo", result.stdout)
        self.assertNotIn("BLOCKED", result.stdout)
        self.assertNotIn("scan_ui.py", result.stdout)
        base = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
        plan = self.verify["ci_plan"](base)
        self.assertEqual(plan["phases"], ["diff", "harness", *self.verify["MANDATORY"]])
        self.assertEqual(self.verify["phase_commands"](plan, "harness"),
                         [["node", "--test", "ui/gpui-native/src/dev.test.mjs"]])
        self.assertFalse(self.verify["classify"]("", {"ui/gpui-native/about_registry.rs"},
                                                 {"packages": []}).unknown)
        self.assertTrue(self.verify["classify"]("", {"ui/other/source.ts"},
                                                {"packages": []}).unknown)

    def test_rename_and_untracked(self):
        Path("crates/b").mkdir()
        self.git("mv", "crates/a/source", "crates/b/source")
        Path("removed").unlink()
        self.write("staged")
        self.git("add", "staged")
        self.write("dirty")
        self.write("ignored")
        self.write("crates/new/a b\nc")
        self.assertEqual(self.verify["changed_paths"](None), {
            "crates/a/source", "crates/b/source", "removed", "staged", "dirty",
            "crates/new/a b\nc",
        })

    def test_base(self):
        self.assertIn("no pending edits", self.cli().stdout.lower())
        self.assertNotEqual(self.cli("--base", "nonexistent").returncode, 0)
        self.git("branch", "original")
        self.write("docs/change.md")
        self.git("add", ".")
        self.git("commit", "-qm", "change")
        self.git("checkout", "-qb", "other", "original")
        self.write("unrelated")
        self.git("add", ".")
        self.git("commit", "-qm", "unrelated")
        self.assertEqual(self.verify["changed_paths"]("HEAD~1"), {"unrelated"})
        self.git("checkout", "-q", "-")
        result = self.cli("--base", "other")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("docs/change.md", result.stdout)
        self.assertNotIn("unrelated", result.stdout)

    def test_ci_base(self):
        plan = self.verify["ci_plan"]
        base = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
        self.git("commit", "--allow-empty", "-qm", "old tip")
        old_tip = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
        self.git("checkout", "-q", "--detach", base)
        self.write("docs/change.md")
        self.git("add", ".")
        self.git("commit", "-qm", "mixed history")
        targeted = plan(base)
        self.assertEqual(targeted["mode"], "targeted")
        self.assertEqual(targeted["revision"], base)
        self.assertIn("harness", targeted["phases"])
        self.assertNotIn("check", targeted["phases"])
        for before in ("", "0" * 40, "f" * 40, "--help", old_tip):
            with self.subTest(before=before):
                fallback = plan(before)
                self.assertEqual(fallback["mode"], "full")
                self.assertTrue(fallback["reason"])

    def test_plan_integrity(self):
        load = self.verify["load_plan"]
        base = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
        self.write(".github/workflows/ui-contract.yml")
        plan = self.verify["ci_plan"](base)
        self.assertFalse(plan["unknown"])
        path = Path("plan.json")
        path.write_text(json.dumps(plan))
        self.assertEqual(load(path), plan)
        for content in ("{", json.dumps(dict(plan, sha="a" * 40)),
                        json.dumps(dict(plan, phases=["untrusted"]))):
            with self.subTest(content=content), self.assertRaises(ValueError):
                path.write_text(content)
                load(path)

    def test_domain_edges(self):
        from docs.scan_ui import forbidden_edges, normal_local_edges

        pages = {"agent_chat", "editor", "db_client"}
        allowed = {("agent_chat", "editor")}
        for directory in ("crates", "components/pages"):
            metadata = {"packages": [
                {"name": "agent_chat", "dependencies": [
                    {"name": "editor", "rename": "buffer_editor", "kind": None, "path": f"{directory}/editor"},
                    {"name": "db_client", "kind": "dev", "path": "crates/db_client"},
                ]},
                {"name": "ui", "dependencies": [
                    {"name": "editor", "kind": "build", "path": f"{directory}/editor"},
                    {"name": "agent_chat", "kind": None, "path": None},
                ]},
            ]}
            edges = normal_local_edges(metadata)
            self.assertEqual(edges, allowed)
            self.assertEqual(forbidden_edges(edges, allowed, pages), set())
            invalid = {("ui", "agent_chat"), ("db_client", "agent_chat")}
            self.assertEqual(forbidden_edges(edges | invalid, allowed, pages), invalid)

    def test_graph(self):
        graph = {"workspace_root": "/project", "packages": [
            {"name": name, "manifest_path": f"/project/crates/{directory}/Cargo.toml",
             "dependencies": [{"path": f"/project/crates/{dependency}", "rename": "alias",
                               "name": dependency}] if dependency else []}
            for name, directory, dependency in [
                ("a", "a", None), ("b", "b", "a"), ("c", "c", "b"), ("new", "a/new", None)
            ]
        ]}
        affected = self.verify["affected"]
        self.assertEqual(affected({"crates/a/src/a.rs"}, graph), ({"a"}, {"b"}))
        self.assertEqual(affected({"crates/a/new/file"}, graph), ({"new"}, set()))
        self.assertEqual(affected({"docs/change.md"}, graph), (set(), set()))
        for path in ["Cargo.toml", "Cargo.lock", "rust-toolchain.toml",
                     ".cargo/config.toml", "crates/deleted/Cargo.toml"]:
            with self.subTest(path=path):
                self.assertEqual(affected({path}, graph), ({"a", "b", "c", "new"}, set()))

    def test_doctest_only_and_unit_targets_required_in_both_modes(self):
        graph = {"packages": [
            {"name": name, "manifest_path": f"crates/{name}/Cargo.toml",
             "targets": [{"test": unit, "doctest": doc}]}
            for name, unit, doc in (("a", True, False), ("settings_macros", False, True),
                                    ("disabled", False, False))
        ]}
        self.write("Cargo.toml")
        self.write("cargo", f"#!/bin/sh\necho '{json.dumps(graph)}'\n")
        Path("cargo").chmod(0o755)
        self.git("add", ".")
        self.git("commit", "-qm", "stub")
        base = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
        with patch.dict(os.environ, PATH=f"{Path.cwd()}:{os.environ['PATH']}"):
            for package in graph["packages"]:
                self.write(f"crates/{package['name']}/src/lib.rs")
            for workspace in (False, True):
                if workspace:
                    self.write("Cargo.lock")
                with self.subTest(workspace=workspace):
                    cli = self.cli("targeted")
                    self.assertEqual(cli.returncode, 0, cli.stderr)
                    plan = self.verify["ci_plan"](base)
                    expected = [["cargo", "test", "--locked", "-p", name]
                                for name in ("a", "settings_macros")]
                    self.assertEqual(self.verify["phase_commands"](plan, "affected"), expected)
                    for command in expected:
                        self.assertIn("$ " + " ".join(command), cli.stdout)
                    self.assertIn("N/A disabled has no test targets", cli.stdout)

    def test_untracked_workspace_member(self):
        self.write("Cargo.toml", '[workspace]\nmembers = ["crates/*"]')
        self.git("add", "Cargo.toml")
        self.git("commit", "-qm", "workspace")
        self.write("crates/new/Cargo.toml", '[package]\nname = "added"')
        self.write("crates/new/src/lib.rs")
        self.write("cargo", """#!/bin/sh
test "$*" = "metadata --locked --no-deps --format-version 1" || exit 1
echo '{"packages":[{"name":"added","manifest_path":"crates/new/Cargo.toml"}]}'
""")
        Path("cargo").chmod(0o755)
        self.git("add", "cargo")
        self.git("commit", "-qm", "stub")
        with patch.dict(os.environ, PATH=f"{Path.cwd()}:{os.environ['PATH']}"):
            result = self.cli()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Owners ['added']", result.stdout)
        self.assertNotIn("Workspace required", result.stdout)

    def test_nested_page_owner(self):
        metadata = {"workspace_root": "/project", "packages": [
            {"name": "ui", "manifest_path": "/project/components/Cargo.toml"},
            {"name": "agent_chat", "manifest_path": "/project/components/pages/agent_chat/Cargo.toml"},
            {"name": "wu", "manifest_path": "/project/crates/wu/Cargo.toml",
             "dependencies": [{"name": "agent_chat", "path": "/project/components/pages/agent_chat"}]},
        ]}
        self.assertEqual(
            self.verify["affected"]({"components/pages/agent_chat/src/chat_view.rs"}, metadata),
            ({"agent_chat"}, {"wu"}),
        )

    def test_extension_readme_ownership(self):
        self.write("Cargo.toml", '[workspace]\nmembers = ["extensions/*"]')
        self.write("extensions/test-extension/Cargo.toml", '[package]\nname = "test-extension"')
        self.write("cargo", """#!/bin/sh
echo '{"packages":[{"name":"test-extension","manifest_path":"extensions/test-extension/Cargo.toml"}]}'
""")
        Path("cargo").chmod(0o755)
        self.git("add", ".")
        self.git("commit", "-qm", "extension")
        self.write("extensions/test-extension/README.md")
        with patch.dict(os.environ, PATH=f"{Path.cwd()}:{os.environ['PATH']}"):
            alone = self.cli()
            self.write("extensions/test-extension/src/lib.rs")
            mixed = self.cli()
        for result in (alone, mixed):
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("Owners ['test-extension']", result.stdout)

    def test_unclassified(self):
        self.write("unclassified")
        result = self.cli()
        self.assertIn("scope decision", result.stdout.lower())
