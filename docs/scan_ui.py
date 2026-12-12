"""Refresh the embedded catalog with tree-sitter, tree-sitter-rust and tree-sitter-typescript."""

import json
import re
import subprocess
from pathlib import Path

import tree_sitter_rust
import tree_sitter_typescript
from tree_sitter import Language, Parser, Query, QueryCursor

ROOT = Path(__file__).resolve().parents[1]
RUST = Language(tree_sitter_rust.language())
TSX = Language(tree_sitter_typescript.language_tsx())


def scanner(language, query):
    return Parser(language), QueryCursor(Query(language, query))


rust = scanner(RUST, "(impl_item) @entry (function_item) @entry")
tsx = scanner(TSX, "(function_declaration) @entry (variable_declarator value: (arrow_function)) @entry")


def field(node, key):
    item = node.child_by_field_name(key)
    return item.text.decode() if item else ""


def excluded(node):
    while node:
        if node.type in ("function_item", "function_declaration", "block") and node.parent and node.parent.type == "block":
            return True
        if node.type == "mod_item" and re.fullmatch(r"(tests?|examples?|benches|test_support)", field(node, "name")):
            return True
        attr = node.prev_named_sibling
        while attr and attr.type == "attribute_item":
            if re.search(rb'cfg\s*\(\s*(test\b|feature\s*=\s*"test-support")', attr.text):
                return True
            attr = attr.prev_named_sibling
        node = node.parent
    return False


def entries(path):
    web = path.endswith(".tsx")
    parser, query = tsx if web else rust
    tree = parser.parse((ROOT / path).read_bytes())
    for node in query.captures(tree.root_node).get("entry", []):
        name = field(node, "name")
        if web:
            if not name[:1].isupper() or b"<" not in node.text:
                continue
            kind = "React"
        elif node.type == "impl_item":
            kind = field(node, "trait").split("::")[-1]
            if kind not in ("Render", "RenderOnce", "Element"):
                continue
            name = field(node, "type").split("<")[0].split("::")[-1]
        elif path.startswith("crates/ui/src/components/") and name.startswith(("h_group", "v_group", "h_flex", "v_flex")):
            kind = "Layout"
        elif name.startswith("render_") and re.search(r"\b(AnyElement|IntoElement|Div|Stateful|Element)\b", field(node, "return_type")):
            kind = "Helper"
        else:
            continue
        if excluded(node) or not re.fullmatch(r"[a-zA-Z_]\w*", name):
            continue
        yield [name, path, node.start_point.row + 1, kind]


def main():
    paths = subprocess.check_output(
        ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard", "--",
         "crates", "extensions", "tooling", "website/src"], cwd=ROOT
    ).decode().split("\0")
    catalog = []
    for path in sorted(set(paths)):
        if not path.endswith((".rs", ".tsx")) or not (ROOT / path).is_file():
            continue
        if path.startswith("tooling/lints/") or path.endswith("/visual_test_runner.rs"):
            continue
        if re.search(r"/(tests?|fixtures|benches|examples|test_support|target|node_modules)/|(_tests?|_bench)\.rs$", path):
            continue
        catalog.extend(entries(path))
    catalog.sort(key=lambda item: (item[1], item[2]))
    if not catalog:
        raise ValueError("Empty UI catalog")
    page = ROOT / "docs/storybook.html"
    source = page.read_text()
    start = source.index('id="inventory">') + len('id="inventory">')
    end = source.index("</script>", start)
    rows = [json.dumps(item, ensure_ascii=False).replace("<", r"\u003c") for item in catalog]
    page.write_text(source[:start] + "[" + ",\n".join(rows) + "]" + source[end:])
    print(f"{len(catalog)} entries in {len({item[1] for item in catalog})} files")


if __name__ == "__main__":
    main()
