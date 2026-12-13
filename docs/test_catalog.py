import datetime
import importlib.util
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch
from urllib.parse import unquote, urlsplit

from docs import finish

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
        paths = [docs / "README.md", docs / "ARCHITECTURE.md"]
        if (root / SKILL).exists() or (root / SKILL).is_symlink():
            paths.append(root / SKILL)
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

            body = "".join(line for _, line in finish.prose(source))
            if path.parent in (docs / "plans", docs / "specs"):
                is_plan = path.parent == docs / "plans"
                header = "Spec" if is_plan else "Supersedes"
                date = r"\d{4}-\d{2}-\d{2}"
                suffix = "" if is_plan else "-design"
                name = re.fullmatch(date + r"-([a-z0-9]+(?:-[a-z0-9]+)*)" + suffix, path.stem)
                self.assertIsNotNone(name, owner)
                try:
                    datetime.date.fromisoformat(path.name[:10])
                    reference = finish.field(source, header, optional=not is_plan)
                except ValueError as error:
                    self.fail(f"{owner}: {error}")
                if reference:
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

    def test_checkout_without_local_skill(self):
        (self.root / SKILL).unlink()
        self.check_documents(self.root)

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

    def test_empty_duplicate_spec(self):
        plan = self.root / "docs/plans/2026-01-01-demo.md"
        plan.write_text(plan.read_text() + "**Spec:**\n")
        with self.assertRaisesRegex(AssertionError, re.escape(plan.name)):
            self.check_documents(self.root)

    def test_invalid_dates(self):
        for owner in ("docs/plans/2026-02-29-demo.md", "docs/specs/2026-13-01-demo-design.md"):
            with self.subTest(owner=owner):
                path = self.root / owner
                path.write_text("**Spec:** docs/specs/2026-01-01-demo-design.md\n" if "plans" in owner else "")
                with self.assertRaisesRegex(AssertionError, re.escape(owner)):
                    self.check_documents(self.root)
                path.unlink()

    def test_architecture_limit(self):
        path = self.root / "docs/ARCHITECTURE.md"
        path.write_text("line\n" * 199)
        self.check_documents(self.root)
        path.write_text("line\n" * 200)
        with self.assertRaisesRegex(AssertionError, "ARCHITECTURE.md"):
            self.check_documents(self.root)

    def test_repository(self):
        self.check_documents(ROOT)


def token_fixture(root):
    theme = Path("assets/themes/wu/wu.json")
    (root / theme).parent.mkdir(parents=True)
    shutil.copy(ROOT / theme, root / theme)
    styles = Path("components/styles")
    (root / styles).mkdir(parents=True)
    shutil.copy(ROOT / styles / "spacing.rs", root / styles)
    typography = (ROOT / styles / "typography.rs").read_text()
    (root / styles / "typography.rs").write_text("\n".join(
        line for line in typography.splitlines() if "=> rems_from_px(" in line))


class CatalogTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        subprocess.run(["git", "init", "-q"], cwd=self.root, check=True)
        (self.root / "docs").mkdir()
        self.script = self.root / "docs/scan_ui.py"
        shutil.copy(ROOT / "docs/scan_ui.py", self.script)
        components = self.root / "components/atoms"
        components.mkdir(parents=True)
        components.with_suffix(".rs").write_text("pub use demo::*;\npub use unknown::*;")
        (components / "demo.rs").write_text("impl Render for Demo {}")
        self.page = self.root / "docs/storybook.html"
        token_fixture(self.root)
        self.template = '<template data-story="shared.demo">Demo</template>'
        self.page.write_text(self.template + '<script type="application/json" id="helper-owners">[]</script><script type="application/json" id="inventory">[]</script><script type="application/json" id="ui-contract">[]</script><script type="application/json" id="ui-tokens">{}</script>')

        self.design = self.root / "docs/DESIGN.md"
        self.design.write_text("""Base8 maps to 4, 8 and 10
<!-- ui-owners:start -->
| package | domain | scope |
| --- | --- | --- |
| ui | shared | shared |
| agent_chat | agent_chat | page |
| web | web | framework |
<!-- ui-owners:end -->
<!-- ui-page-edges:start -->
| page | dependencies |
| --- | --- |
<!-- ui-page-edges:end -->
<!-- ui-rules:start -->
| owner | module | symbol | kind | level | role | aliases | story |
| --- | --- | --- | --- | --- | --- | --- | --- |
| ui | * | Demo | Render | Atoms | Badge | - | shared.demo |
<!-- ui-rules:end -->
""")
        self.metadata = {"packages": []}
        for package, directory in (("ui", "components"), ("agent_chat", "components/pages/agent_chat")):
            manifest = self.root / directory / "Cargo.toml"
            manifest.parent.mkdir(exist_ok=True, parents=True)
            manifest.touch()
            self.metadata["packages"].append({"name": package, "manifest_path": str(manifest)})
        cargo = self.root / "cargo"
        cargo.write_text(f"#!/bin/sh\necho '{json.dumps(self.metadata)}'\n")
        cargo.chmod(0o755)
        environment = patch.dict(os.environ, PATH=str(self.root) + os.pathsep + os.environ["PATH"])
        environment.start()
        self.addCleanup(environment.stop)

    def test_application_views_live_in_components(self):
        self.require_parser()
        from docs.scan_ui import inventory
        rows = inventory()
        self.assertEqual([name for name, path, _, _ in rows if path.startswith("crates/wu/src/")], [])
        self.assertTrue({
            ("AboutWindow", "Render"), ("InstallingZedModal", "Render"),
            ("OpenUrlModal", "Render"), ("QuickActionBar", "Render"),
            ("QuickActionBarButton", "RenderOnce"), ("render_preview_button", "Helper"),
        }.issubset({(name, kind) for name, path, _, kind in rows
                    if path.startswith("components/pages/wu_shell/src/")}))

    def test_rejects_incomplete_ownership_and_coverage(self):
        self.require_parser()
        command = [sys.executable, self.script]
        subprocess.run(command, check=True, capture_output=True)
        original = self.design.read_text()
        for old, new, message in (
            ("| ui | shared | shared |\n", "", "Undeclared owner"),
            ("shared.demo", "-", "Missing story"),
            ("shared.demo", "native(Demo)", "invalid story"),
            ("| web | web | framework |", "| vanished | shared | shared |", "Unknown owner"),
        ):
            with self.subTest(message=message):
                self.design.write_text(original.replace(old, new))
                result = subprocess.run([*command, "--check"], capture_output=True, text=True)
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertIn(message, result.stderr)
        self.design.write_text(original)
        package = self.root / "crates" / "unclassified"
        package.mkdir(parents=True)
        manifest = package / "Cargo.toml"
        manifest.touch()
        (package / "view.rs").write_text("impl Render for UnknownView {}")
        self.metadata["packages"].append({"name": "unclassified", "manifest_path": str(manifest)})
        (self.root / "cargo").write_text(f"#!/bin/sh\necho '{json.dumps(self.metadata)}'\n")
        self.design.write_text(original.replace("<!-- ui-owners:end -->",
                                               "| unclassified | workspace | page |\n<!-- ui-owners:end -->"))
        result = subprocess.run([*command, "--check"], capture_output=True, text=True)
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertIn("Unclassified", result.stderr)

    def contract_fixture(self):
        self.require_parser()
        from docs import scan_ui
        root = patch.object(scan_ui, "ROOT", self.root)
        root.start()
        self.addCleanup(root.stop)
        rows = [
            ["ChatView", "components/pages/agent_chat/src/chat_view.rs", 4163, "Render"],
            ["ChatView", "website/src/components/WuWindow.tsx", 460, "React"],
            ["ModelPicker", "components/pages/agent_chat/src/model_picker.rs", 1600, "Render"],
            ["Badge", "components/atoms/badge.rs", 19, "RenderOnce"],
            ["render_header", "components/pages/agent_chat/src/chat_view.rs", 1, "Helper"],
        ]
        policy = self.design.read_text().replace(
            "| ui | * | Demo | Render | Atoms | Badge | - | shared.demo |",
            """| web | * | ChatView | React | Pages | Wu-specific | - | web.chat_view |
| agent_chat | * | ChatView | Render | Pages | Wu-specific | - | agent_chat.chat_view |
| ui | * | Badge | RenderOnce | Atoms | Badge | CountBadge, Counter | shared.badge |
| agent_chat | src/model_picker.rs | * | Render | Organisms | Wu-specific | - | - |
| agent_chat | * | ModelPicker | Render | Organisms | Autocomplete | - | agent_chat.model_picker |""")
        return scan_ui.build_contract, rows, policy

    def test_contract_identity(self):
        build, rows, policy = self.contract_fixture()
        records = build(rows, policy, self.metadata)
        self.assertEqual(len(records), 4)
        chat_views = [record for record in records if record["symbol"] == "ChatView"]
        self.assertEqual(len(chat_views), 2)
        self.assertEqual({record["domain"] for record in chat_views}, {"agent_chat", "web"})
        picker = next(record for record in records if record["symbol"] == "ModelPicker")
        badge = next(record for record in records if record["symbol"] == "Badge")
        self.assertEqual((picker["owner"], picker["level"], picker["role"]),
                         ("agent_chat", "Organisms", "Autocomplete"))
        self.assertEqual(badge["aliases"], ["CountBadge", "Counter"])
        rows[0][2] += 1
        self.assertEqual(build(rows, policy, self.metadata), records)

    def test_contract_declaration_order(self):
        build, rows, policy = self.contract_fixture()
        rows.append(["PickerHeader", rows[2][1], 1610, "Render"])
        before = build(rows, policy, self.metadata)
        rows[2][2], rows[-1][2] = rows[-1][2], rows[2][2]
        rows[2], rows[-1] = rows[-1], rows[2]
        self.assertEqual(build(rows, policy, self.metadata), before)

    def test_nested_shared_package(self):
        build, rows, policy = self.contract_fixture()
        package = Path("components/organisms/git_ui_core")
        manifest = self.root / package / "Cargo.toml"
        manifest.parent.mkdir(parents=True)
        manifest.touch()
        self.metadata["packages"].append({"name": "git_ui_core", "manifest_path": str(manifest)})
        rows.append(["DeleteWorktreeTooltip", str(package / "src/worktree_picker.rs"), 10, "Render"])
        policy = policy.replace("<!-- ui-owners:end -->", "| git_ui_core | git | shared |\n<!-- ui-owners:end -->")
        with self.assertRaises(ValueError):
            build(rows, policy, self.metadata)
        policy = policy.replace("<!-- ui-rules:end -->",
                                "| git_ui_core | * | DeleteWorktreeTooltip | Render | Atoms | Tooltip | - | - |\n"
                                "<!-- ui-rules:end -->")
        records = build(rows, policy, self.metadata)
        tooltip = next(record for record in records if record["symbol"] == "DeleteWorktreeTooltip")
        self.assertEqual((tooltip["owner"], tooltip["domain"], tooltip["level"]), ("git_ui_core", "git", "Atoms"))

    def test_contract_rejects_invalid_policy(self):
        build, rows, policy = self.contract_fixture()
        for invalid in (policy.replace("ModelPicker", "Missing"),
                        policy.replace("Atoms", "Small"), policy.replace("Atoms", "Pages"),
                        policy.replace("ui | *", "agent_chat | *"),
                        policy.replace("<!-- ui-rules:end -->", policy.splitlines()[-2] + "\n<!-- ui-rules:end -->")):
            with self.assertRaises(ValueError):
                build(rows, invalid, self.metadata)
        with self.assertRaises(ValueError):
            build(rows + [["ModelPicker", "components/pages/agent_chat/src/other.rs", 1, "Render"]],
                  policy, self.metadata)
        with self.assertRaises(ValueError):
            build(rows + [rows[0]], policy, self.metadata)

    def test_story_bindings(self):
        self.require_parser()
        command = [sys.executable, self.script]
        subprocess.run(command, check=True, capture_output=True)
        valid = self.page.read_text()
        for replacement in ("", self.template * 2, self.template + self.template.replace("demo", "unused"),
                            f"<textarea>{self.template}</textarea>", f"<noscript>{self.template}</noscript>",
                            self.template.replace("Demo", ""), self.template.replace("data-story", "id")):
            with self.subTest(replacement=replacement):
                self.page.write_text(valid.replace(self.template, replacement))
                result = subprocess.run([*command, "--check"], capture_output=True)
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertIn(b"story", result.stderr)
        self.page.write_text(valid)
        policy = self.design.read_text()
        web = self.root / "website/src/demo.tsx"
        web.parent.mkdir(parents=True, exist_ok=True)
        web.write_text("function ChatView() { return <div/> }")
        self.design.write_text(policy.replace("shared.demo", "native(Demo) needs GPUI").replace(
            "<!-- ui-rules:end -->", "| web | * | ChatView | React | Organisms | Chat | - | shared.demo |\n<!-- ui-rules:end -->"))
        result = subprocess.run([*command, "--check"], capture_output=True)
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertIn(b"story", result.stderr)

    def test_story_coverage(self):
        self.require_parser()
        from docs.scan_ui import validate_stories
        record = dict(owner="ui", domain="shared", scope="shared", symbol="Demo", kind="Render",
                      level="Atoms", story="shared.demo")
        for change in (dict(domain="agent_chat"), dict(level="Molecules")):
            with self.assertRaisesRegex(ValueError, "Mixed domain or level"):
                validate_stories(self.template, [record, record | change])
        for change in (dict(story=""), dict(story="", scope="page", level="Pages"),
                       dict(story="native() reason"), dict(story="native(Demo)")):
            with self.assertRaisesRegex(ValueError, "story"):
                validate_stories("", [record | change])

    def test_token_snapshot(self):
        self.require_parser()
        from docs.scan_ui import token_snapshot
        theme = json.loads((ROOT / "assets/themes/wu/wu.json").read_text())
        styles = ROOT / "components/styles"
        tokens = token_snapshot(theme, (styles / "spacing.rs").read_text(),
                                (styles / "typography.rs").read_text())
        self.assertEqual(tokens["spacing"][2], [4, 8, 10])
        self.assertEqual(tokens["sizes"], {"Large": 16, "Default": 14, "Small": 12, "XSmall": 10})
        self.assertEqual([item["name"] for item in tokens["themes"]],
                         ["Wu Dark", "Wu Dark Translucent", "Wu Light"])
        for item in tokens["themes"]:
            original = next(t for t in theme["themes"] if t["name"] == item["name"])
            self.assertEqual(len(item["style"]), 14)
            for key, color in item["style"].items():
                self.assertEqual(color, original["style"][key])

    def test_forbidden_dependency_with_fresh_inventory(self):
        self.require_parser()
        command = [sys.executable, self.script]
        subprocess.run(command, check=True, capture_output=True)
        self.metadata["packages"][0]["dependencies"] = [
            {"name": "agent_chat", "path": "components/pages/agent_chat", "kind": None},
        ]
        (self.root / "cargo").write_text(f"#!/bin/sh\necho '{json.dumps(self.metadata)}'\n")
        result = subprocess.run([*command, "--check"], capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("ui -> agent_chat", result.stderr)

    def test_stale_contract(self):
        self.require_parser()
        command = [sys.executable, self.script]
        subprocess.run(command, check=True, capture_output=True)
        for path, old, new, code, message in (
            (self.root / "assets/themes/wu/wu.json", "#181a21", "#abcdef", 1, "wu.json"),
            (self.root / "components/styles/typography.rs", "Self::Large", "Self::Other", 2, "typography.rs"),
            (self.page, "#181a21", "#ffffff", 1, "ui-tokens"),
            (self.design, "4, 8 and 10", "5, 8 and 10", 2, "DESIGN.md"),
        ):
            with self.subTest(path=path):
                original = path.read_text()
                path.write_text(original.replace(old, new))
                result = subprocess.run([*command, "--check"], capture_output=True, text=True)
                path.write_text(original)
                self.assertEqual(result.returncode, code, result.stderr)
                self.assertIn(message, result.stderr)

    def test_false_markers_and_reordered_palette(self):
        self.require_parser()
        command = [sys.executable, self.script]
        subprocess.run(command, check=True, capture_output=True)
        original = self.page.read_text()
        for name in ("helper-owners", "inventory", "ui-contract", "ui-tokens"):
            with self.subTest(name=name):
                self.page.write_text(original.replace(f' id="{name}"', f' data-id="{name}"'))
                result = subprocess.run([*command, "--check"], capture_output=True, text=True)
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertIn(name, result.stderr)
        prefix, block = original.split('id="ui-tokens">')
        content, suffix = block.split("</script>", 1)
        tokens = json.loads(content)
        style = tokens["themes"][0]["style"]
        style["background"] = style.pop("background")
        self.page.write_text(prefix + 'id="ui-tokens">' + json.dumps(tokens) + "</script>" + suffix)
        result = subprocess.run([*command, "--check"], capture_output=True, text=True)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("Stale ui-tokens", result.stderr)

    def test_token_markers(self):
        self.require_parser()
        from docs.scan_ui import generated_block
        marker = '<script type="application/json" id="ui-tokens">'
        for source in (marker * 2, marker + '{}<script>keep()</script>', marker + '{}'):
            with self.assertRaisesRegex(ValueError, "ui-tokens"):
                generated_block(source, "ui-tokens", {}, False)
        with self.assertRaisesRegex(ValueError, "ui-tokens"):
            generated_block(marker + "broken</script>", "ui-tokens", {}, True)

    def test_contract_freshness(self):
        self.require_parser()
        command = [sys.executable, self.script]
        subprocess.run(command, check=True, capture_output=True)
        before = self.page.read_bytes()
        subprocess.run(command, check=True, capture_output=True)
        self.assertEqual(self.page.read_bytes(), before)
        self.design.write_text(self.design.read_text().replace("Badge", "Button"))
        result = subprocess.run([*command, "--check"], capture_output=True)
        self.assertEqual(result.returncode, 1)
        self.assertIn(b"Stale ui-contract", result.stderr)
        self.assertEqual(self.page.read_bytes(), before)

    def test_missing_dependencies(self):
        result = subprocess.run([sys.executable, "-I", "-S", self.script, "--check"], capture_output=True)
        self.assertEqual(result.returncode, 2)
        self.assertIn(b"tree-sitter", result.stderr)

    def require_parser(self):
        if not all(importlib.util.find_spec(name) for name in (
            "tree_sitter", "tree_sitter_rust", "tree_sitter_typescript"
        )):
            self.skipTest("Install scanner dependencies per docs/DESIGN.md")

    def test_rejects_symlinks(self):
        self.require_parser()
        subprocess.run(["git", "add", "."], cwd=self.root, check=True)
        for name in ("components/atoms/demo.rs", "components/atoms.rs",
                     "website/src/demo.tsx", "docs/storybook.html", "components/atoms"):
            with self.subTest(name=name):
                path = self.root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                if not path.exists():
                    path.touch()
                target = self.root / "sentinel"
                path.rename(target)
                path.symlink_to(target)
                before = target.read_bytes() if target.is_file() else None
                result = subprocess.run([sys.executable, self.script], capture_output=True)
                path.unlink()
                target.rename(path)
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertIn(b"symlink", result.stderr)
                if before is not None:
                    self.assertEqual(path.read_bytes(), before)

    def test_check_preserves_bytes(self):
        self.require_parser()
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
        self.page.write_text(self.template + '<script type="application/json" id="helper-owners">[]</script><script type="application/json" id="inventory">invalid</script>')
        result = subprocess.run([*command, "--check"], capture_output=True)
        self.assertEqual(result.returncode, 2)

    def test_atomic_inventory(self):
        self.require_parser()
        command = [sys.executable, self.script]
        policy = self.design.read_text()
        for group in ("atoms", "molecules", "organisms", "templates"):
            with self.subTest(group=group):
                directory = self.root / "components" / group
                directory.mkdir(parents=True, exist_ok=True)
                exports = directory.with_suffix(".rs")
                exports.write_text(f"pub use example::*;\npub use missing_{group}::*;\n")
                source = directory / "example.rs"
                source.write_text("impl Render for NewDemo {}\npub fn h_flex() {}\n")

                level = group.title()
                self.design.write_text(policy.replace(
                    "<!-- ui-rules:end -->",
                    f"| ui | {group}/example.rs | * | * | {level} | Layout | - | native(Demo) needs GPUI |\n<!-- ui-rules:end -->"))
                result = subprocess.run(command, check=True, capture_output=True, text=True)
                rows = json.loads(self.page.read_text().split('id="inventory">')[1].split("</script>")[0])
                self.assertCountEqual([row[0] for row in rows], ["Demo", "NewDemo", "h_flex"])
                self.assertIn(["h_flex", f"components/{group}/example.rs", 2, "Layout"], rows)
                self.assertIn(f"missing_{group}", result.stderr)
                self.assertNotRegex(result.stderr, r"\bexample\b")
                subprocess.run([*command, "--check"], check=True, capture_output=True)

                sentinel = self.root / "sentinel"
                for path in (source, exports):
                    path.rename(sentinel)
                    path.symlink_to(sentinel)
                    result = subprocess.run(command, capture_output=True)
                    path.unlink()
                    sentinel.rename(path)
                    self.assertEqual(result.returncode, 2, result.stderr)
                    self.assertIn(b"symlink", result.stderr)
            source.unlink()
            exports.unlink()
