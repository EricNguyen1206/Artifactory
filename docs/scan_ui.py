"""Refresh the embedded catalog with tree-sitter, tree-sitter-rust and tree-sitter-typescript."""

import argparse
import json
import re
import subprocess
import sys
from collections import Counter
from html.parser import HTMLParser
from pathlib import Path

try:
    import tree_sitter_rust
    import tree_sitter_typescript
    from tree_sitter import Language, Parser, Query, QueryCursor
except ImportError as error:
    print(f"{error}. Install the tree-sitter dependencies in docs/DESIGN.md", file=sys.stderr)
    sys.exit(2)

ROOT = Path(__file__).absolute().parents[1]
SHARED_COMPONENT_PREFIXES = (
    "components/atoms/",
    "components/molecules/",
    "components/organisms/",
    "components/templates/",
)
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


def checked_path(relative):
    if Path(relative).is_absolute() or ".." in Path(relative).parts:
        raise ValueError(f"Invalid relative path: {relative}")
    path = ROOT
    for part in Path(relative).parts:
        path /= part
        if path.is_symlink():
            raise ValueError(f"Refusing symlink: {path}")
    return path


def entries(path):
    source = checked_path(path)
    if not source.is_file():
        return
    web = path.endswith(".tsx")
    parser, query = tsx if web else rust
    tree = parser.parse(source.read_bytes())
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
        elif path.startswith(SHARED_COMPONENT_PREFIXES) and name.startswith(("h_group", "v_group", "h_flex", "v_flex")):
            kind = "Layout"
        elif name.startswith("render_") and re.search(r"\b(AnyElement|IntoElement|Div|Stateful|Element)\b", field(node, "return_type")):
            kind = "Helper"
        else:
            continue
        if excluded(node) or not re.fullmatch(r"[a-zA-Z_]\w*", name):
            continue
        yield [name, path, node.start_point.row + 1, kind]


def inventory():
    paths = subprocess.check_output(
        ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard", "--",
         "crates", "components", "extensions", "tooling", "website/src"], cwd=ROOT
    ).decode().split("\0")
    catalog = []
    for path in sorted(set(paths)):
        if not path.endswith((".rs", ".tsx")):
            continue
        if path.startswith("tooling/lints/") or path.endswith("/visual_test_runner.rs"):
            continue
        if re.search(r"/(tests?|fixtures|benches|examples|test_support|target|node_modules)/|(_tests?|_bench)\.rs$", path):
            continue
        catalog.extend(entries(path))
    catalog.sort(key=lambda item: (item[1], item[2]))
    if not catalog:
        raise ValueError("Empty UI catalog")
    return catalog


def review_exports(catalog):
    missing = set()
    for prefix in SHARED_COMPONENT_PREFIXES:
        exports = checked_path(prefix.removesuffix("/") + ".rs")
        if not exports.is_file():
            continue
        modules = set(re.findall(r"^pub use (\w+)::", exports.read_text(), re.MULTILINE))
        covered = {
            path.removeprefix(prefix).split("/", 1)[0].removesuffix(".rs")
            for _, path, _, _ in catalog if path.startswith(prefix)
        }
        missing.update(modules - covered)
    if missing:
        print("Review unclassified shared exports:", ", ".join(sorted(missing)), file=sys.stderr)


LEVELS = ("Atoms", "Molecules", "Organisms", "Templates", "Pages")


def policy_table(design, name, columns):
    start, end = (f"<!-- ui-{name}:{marker} -->" for marker in ("start", "end"))
    if design.count(start) != 1 or design.count(end) != 1 or design.index(start) >= design.index(end):
        raise ValueError(f"Expected one bounded ui-{name} table")
    lines = design.split(start)[1].split(end)[0].strip().splitlines()
    rows = []
    for line in lines:
        cells = [cell.strip() for cell in line.strip().strip("|").split("|")]
        if len(cells) != len(columns) or not all(cells):
            raise ValueError(f"Invalid ui-{name} row: {line}")
        rows.append(cells)
    if len(rows) < 2 or rows[0] != columns or not all(re.fullmatch("-+", cell) for cell in rows[1]):
        raise ValueError(f"Invalid ui-{name} header")
    return rows[2:]


def normal_local_edges(metadata: dict) -> set[tuple[str, str]]:
    return {(package["name"], dependency["name"])
            for package in metadata["packages"] for dependency in package.get("dependencies", [])
            if dependency["kind"] is None and dependency.get("path")}


def forbidden_edges(edges: set[tuple[str, str]], allowed: set[tuple[str, str]],
                    pages: set[str]) -> set[tuple[str, str]]:
    return {(source, target) for source, target in edges if target in pages and
            (source == "ui" or (source in pages and (source, target) not in allowed))}


def build_contract(rows: list[list], design: str, metadata: dict, helper_owners=None) -> list[dict]:
    owners = {}
    for package, domain, scope in policy_table(design, "owners", ["package", "domain", "scope"]):
        if package in owners or scope not in ("shared", "page", "framework"):
            raise ValueError(f"Invalid or duplicate owner: {package}")
        owners[package] = domain, scope

    pages = {name for name, (_, scope) in owners.items() if scope == "page"}
    allowed = set()
    for page, dependencies in policy_table(design, "page-edges", ["page", "dependencies"]):
        for dependency in dependencies.split(","):
            target = dependency.strip()
            if page not in pages or target not in pages or (page, target) in allowed:
                raise ValueError(f"Invalid or duplicate page dependency: {page} -> {target}")
            allowed.add((page, target))
    forbidden = forbidden_edges(normal_local_edges(metadata), allowed, pages)
    if forbidden:
        details = ", ".join(f"{source} -> {target}" for source, target in sorted(forbidden))
        raise ValueError(f"Forbidden domain dependencies: {details}")

    packages = {}
    for package in metadata["packages"]:
        directory = (ROOT / package["manifest_path"]).relative_to(ROOT).parent
        if directory in packages:
            raise ValueError(f"Ambiguous package: {directory}")
        packages[directory] = package["name"]

    unknown = owners.keys() - set(packages.values()) - {"web"}
    if unknown:
        raise ValueError(f"Unknown owner packages: {sorted(unknown)}")

    records = {}
    modules = {}
    for symbol, path, _, kind in rows:
        if kind == "Helper" and helper_owners is None:
            continue
        identity = path, symbol, kind
        if identity in records:
            raise ValueError(f"Duplicate source: {identity}")
        relative = checked_path(path).relative_to(ROOT)
        if kind == "React":
            owner, directory = "web", Path("website")
            module = relative.relative_to(directory) if relative.is_relative_to(directory) else relative
        else:
            directory = next((parent for parent in relative.parents
                              if checked_path(parent / "Cargo.toml").is_file()), None)
            if directory not in packages:
                raise ValueError(f"Missing Cargo owner: {path}")
            owner = packages[directory]
            module = relative.relative_to(directory)
        if owner not in owners:
            raise ValueError(f"Undeclared owner: {owner} for {path}")
        domain, scope = owners[owner]
        if kind == "Helper":
            helper_owners[path] = dict(path=path, owner=owner, domain=domain, scope=scope)
            continue
        level = "Unclassified"
        if scope == "shared" and path.startswith("components/"):
            level = next((item for item in LEVELS if module.parts[0] == item.lower()), level)
        modules[identity] = str(module)
        records[identity] = dict(path=path, symbol=symbol, kind=kind, owner=owner, domain=domain,
                                 scope=scope, level=level, role="Wu-specific", aliases=[], story="")

    matches = {}
    columns = "owner module symbol kind level role aliases story".split()
    for owner, module, symbol, kind, level, role, aliases, story in policy_table(design, "rules", columns):
        selector = owner, module, symbol, kind
        default = symbol == "*"
        if level not in LEVELS or (default and (module == "*" or level == "Pages")):
            raise ValueError(f"Invalid classification: {selector} {level}")
        targets = [key for key, record in records.items()
                   if record["owner"] == owner and module in ("*", modules[key])
                   and symbol in ("*", record["symbol"]) and kind in ("*", record["kind"])]
        if not targets or (not default and len(targets) != 1):
            raise ValueError(f"Expected a unique target or nonempty module: {selector}")
        for key in targets:
            if (key, default) in matches:
                raise ValueError(f"Duplicate classification: {selector}")
            matches[key, default] = dict(level=level, role=role,
                                         aliases=[] if aliases == "-" else [item.strip() for item in aliases.split(",")],
                                         story="" if story == "-" else story)

    for key, record in records.items():
        inferred = record["level"]
        record.update(matches.get((key, False), matches.get((key, True), {})))
        path = record["path"]
        if inferred != "Unclassified" and inferred != record["level"]:
            raise ValueError(f"Shared level conflicts with path: {key}")
        if record["level"] == "Unclassified":
            raise ValueError(f"Unclassified component: {key}")
        if record["scope"] != "framework" and not path.startswith("components/"):
            raise ValueError(f"Application view outside components/: {key}")
    return [records[identity] for identity in sorted(records)]


class StoryTemplates(HTMLParser):
    # With scripting enabled these elements consume apparent templates as text.
    CDATA_CONTENT_ELEMENTS = HTMLParser.CDATA_CONTENT_ELEMENTS + (
        "textarea", "title", "noscript", "iframe", "noembed", "noframes", "xmp", "plaintext",
    )

    def __init__(self):
        super().__init__()
        self.ids = set()
        self.current = None

    def handle_starttag(self, tag, attrs):
        ids = [value for name, value in attrs if name == "data-story"]
        if tag == "template" or ids:
            if (tag != "template" or self.current or len(ids) != 1 or not ids[0]
                    or ids[0] in self.ids):
                raise ValueError(f"Missing, invalid or duplicate story ID: {ids}")
            self.current = ids[0]
            self.has_content = False
        elif self.current:
            self.has_content = True

    def handle_data(self, data):
        if self.current and data.strip():
            self.has_content = True

    def handle_endtag(self, tag):
        if tag == "template":
            if not self.current or not self.has_content:
                raise ValueError(f"Empty or unmatched story: {self.current}")
            self.ids.add(self.current)
            self.current = None


def validate_stories(source, contract):
    templates = StoryTemplates()
    templates.feed(source)
    templates.close()
    if templates.current:
        raise ValueError(f"Unclosed story: {templates.current}")
    groups = {}
    uncovered = Counter()
    for record in contract:
        story, domain, level = record["story"], record["domain"], record["level"]
        web = record["kind"] == "React"
        if not story:
            if record["scope"] == "shared" or (not web and level == "Pages"):
                raise ValueError(f"Missing story for {record['owner']} {record['symbol']}")
            uncovered[domain] += 1
            continue
        if not web and re.fullmatch(r"native\([^()]*[^()\s][^()]*\) \S.*", story):
            continue
        if (not re.fullmatch(r"[a-z][a-z0-9_]*\.[a-z][a-z0-9_]*", story)
                or story.startswith("web.") != web or story not in templates.ids):
            raise ValueError(f"Missing or invalid story {story} for {record['symbol']}")
        if groups.setdefault(story, (domain, level)) != (domain, level):
            raise ValueError(f"Mixed domain or level in story {story}")
    unused = templates.ids - groups.keys()
    if unused:
        raise ValueError(f"Orphaned story templates: {sorted(unused)}")
    print(f"{len(groups)} stories. Without examples by domain:", dict(sorted(uncovered.items())))


def token_snapshot(theme: dict, spacing: str, typography: str) -> dict:
    keys = ("background", "surface.background", "element.background", "border", "text",
            "text.muted", "text.accent", "text.disabled", "success", "warning", "error",
            "element.selected", "element.hover", "element.active")
    themes = []
    for name in ("Wu Dark", "Wu Dark Translucent", "Wu Light"):
        try:
            item, = [item for item in theme["themes"] if item["name"] == name]
            style = {key: item["style"][key] for key in keys}
            if item["appearance"] not in ("dark", "light") or not all(
                re.fullmatch(r"#[a-fA-F0-9]{6}(?:[a-fA-F0-9]{2})?", color) for color in style.values()
            ):
                raise ValueError("invalid appearance or color")
        except (KeyError, TypeError, ValueError) as error:
            raise ValueError(f"wu.json: {name}: {error}") from error
        themes.append(dict(name=name, appearance=item["appearance"], style=style))

    macro = re.search(r"derive_dynamic_spacing!\[([^\]]+)\]", spacing)
    rows = [list(map(int, row)) for row in re.findall(
        r"^\s*\((\d+), (\d+), (\d+)\)", macro[1] if macro else "", re.M)]
    selected = []
    for base in (4, 6, 8, 12, 16, 20):
        matches = [row for row in rows if row[1] == base]
        if len(matches) != 1:
            raise ValueError(f"spacing.rs: expected one Base{base} row")
        selected.extend(matches)
    fonts = re.findall(r"^\s*Self::(Large|Default|Small|XSmall) => rems_from_px\((\d+)_f32\)",
                       typography, re.M)
    sizes = {name: int(value) for name, value in fonts}
    if len(fonts) != 4 or len(sizes) != 4:
        raise ValueError("typography.rs: expected Large, Default, Small and XSmall")
    return dict(themes=themes, spacing=selected, sizes=sizes)


def read_tokens(design):
    try:
        theme = json.loads(checked_path("assets/themes/wu/wu.json").read_text())
    except json.JSONDecodeError as error:
        raise ValueError(f"wu.json: {error}") from error
    styles = Path("components/styles")
    tokens = token_snapshot(theme, checked_path(styles / "spacing.rs").read_text(),
                            checked_path(styles / "typography.rs").read_text())
    compact, default, comfortable = tokens["spacing"][2]
    expected = f"Base8 maps to {compact}, {default} and {comfortable}"
    if re.findall(r"Base8 maps to \d+, \d+ and \d+\b", design) != [expected]:
        raise ValueError(f"docs/DESIGN.md: expected '{expected}' from spacing.rs")
    return tokens


def generated_block(source, name, data, check):
    marker = f'<script type="application/json" id="{name}">'
    if source.count(marker) != 1:
        raise ValueError(f"Expected one {name} in docs/storybook.html")
    start = source.index(marker) + len(marker)
    end = source.find("</script>", start)
    if end == -1 or "<" in source[start:end]:
        raise ValueError(f"Invalid {name} boundary in docs/storybook.html")
    if check:
        try:
            rows = json.loads(source[start:end])
        except json.JSONDecodeError as error:
            raise ValueError(f"Invalid {name} in docs/storybook.html: {error}") from error
        if not isinstance(rows, type(data)) or (name == "inventory" and any(
            not isinstance(row, list) or len(row) != 4
            or not all(isinstance(row[i], str) for i in (0, 1, 3))
            or type(row[2]) is not int for row in rows
        )):
            raise ValueError(f"Invalid {name} in docs/storybook.html")
        # Storybook uses insertion order for the displayed palette and type samples.
        stale = json.dumps(rows) != json.dumps(data) if name == "ui-tokens" else rows != data
        if stale:
            if name == "ui-tokens":
                for field, path in zip(data, ("wu.json", "spacing.rs", "typography.rs")):
                    if json.dumps(rows.get(field)) != json.dumps(data[field]):
                        print(f"ui-tokens differs from {path}", file=sys.stderr)
            print(f"Stale {name}. Run python3 docs/scan_ui.py to refresh.", file=sys.stderr)
        return source, stale
    if isinstance(data, dict):
        content = json.dumps(data, ensure_ascii=False, indent=2)
    else:
        content = "[" + ",\n".join(json.dumps(item, ensure_ascii=False) for item in data) + "]"
    return source[:start] + content.replace("<", r"\u003c") + source[end:], False


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="Compare without updating storybook.html")
    args = parser.parse_args()
    print("Scanning UI inventory and exports", flush=True)
    catalog = inventory()
    review_exports(catalog)
    page = checked_path("docs/storybook.html")
    source = page.read_bytes().decode()
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--offline", "--no-deps", "--format-version", "1"], cwd=ROOT
    ))
    helper_owners = {}
    design = checked_path("docs/DESIGN.md").read_text()
    print("Checking domain ownership and dependencies", flush=True)
    contract = build_contract(catalog, design, metadata, helper_owners)
    print("Checking Storybook coverage", flush=True)
    validate_stories(source, contract)
    source, stale_helpers = generated_block(source, "helper-owners", list(helper_owners.values()), args.check)
    remaining = sum(record["level"] == "Unclassified" for record in contract)
    print(f"{len(catalog)} entries in {len({item[1] for item in catalog})} files, {remaining} unclassified")
    source, stale_inventory = generated_block(source, "inventory", catalog, args.check)
    source, stale_contract = generated_block(source, "ui-contract", contract, args.check)
    print("Checking UI tokens", flush=True)
    source, stale_tokens = generated_block(source, "ui-tokens", read_tokens(design), args.check)
    if not args.check:
        page.write_text(source)
    return int(stale_inventory or stale_contract or stale_helpers or stale_tokens)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"UI catalog error: {error}", file=sys.stderr)
        sys.exit(2)
