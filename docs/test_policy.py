import os
import re
import shutil
import subprocess
import sys
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from docs import finish, test_catalog


class PolicyTests(unittest.TestCase):
    def test_fresh_checkout(self):
        root = finish.ROOT
        with tempfile.TemporaryDirectory() as home, patch.dict(
            os.environ, HOME=home, CODEX_HOME=f"{home}/.codex"
        ):
            skill = root / ".agents/skills/wu-dev/SKILL.md"
            index = root / "docs/README.md"
            self.assertIn("docs/README.md", (root / "AGENTS.md").read_text())
            guide = index.read_text()
            instructions = skill.read_text()
            self.assertIn("../../../docs/README.md#definition-of-done", instructions)
            self.assertEqual(guide.count("## Definition of Done"), 1)
            test_catalog.DocumentTests().check_documents(root)

            checkout = Path(home) / "checkout"
            proposed = {}
            for kind in ("specs", "plans"):
                template = re.search(rf"`(docs/{kind}/YYYY-MM-DD-<feature>[^`]+)`", guide)
                self.assertIsNotNone(template)
                path = template[1].replace("YYYY-MM-DD", "2026-01-02").replace(
                    "<feature>", "fresh-session"
                )
                proposed[kind] = checkout / path
                proposed[kind].parent.mkdir(parents=True)
                self.assertEqual(finish.active(path, kind)[2], "fresh-session")
            shutil.copy(root / "docs/finish.py", checkout / "docs")
            proposed["specs"].touch()
            plan = proposed["plans"]
            plan.write_text(
                f"**Spec:** {proposed['specs'].relative_to(checkout)}\n- [ ] Verify change\n"
            )
            attempt = subprocess.run(
                [sys.executable, "docs/finish.py", plan.relative_to(checkout)],
                cwd=checkout, capture_output=True, text=True,
            )
            self.assertNotEqual(attempt.returncode, 0)
            self.assertIn("open tasks", attempt.stderr)
            self.assertTrue(plan.is_file())

            result = subprocess.run(
                ["./script/verify", "--help"], cwd=root, capture_output=True, text=True
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("--base", result.stdout)
            policy = guide.split("## Definition of Done", 1)[1]
            self.assertIn("./script/verify targeted --base", policy)
            self.assertRegex(policy, r"PARTIAL.*leave the plan active")
