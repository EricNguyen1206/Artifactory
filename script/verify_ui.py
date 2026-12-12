"""Browser and macOS evidence for script/verify ui."""

from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from threading import Thread


BASELINE_DIR = Path("crates/wu/test_fixtures/visual_tests")
BASELINE_NAMES = (
    "project_panel", "workspace_with_editor", "error_message_wrapping",
    "breakpoint_hover_none", "breakpoint_hover_circle", "breakpoint_hover_tooltip",
    "settings_ui_no_auto_open", "settings_ui_subpage_auto_open",
)
RUNNER = ["cargo", "run", "--locked", "-p", "wu", "--bin", "wu_visual_test_runner",
          "--features", "visual-tests"]
GALLERY = "docs/storybook.html"
ASSETS = (GALLERY, "website/public/app-icon.svg", "assets/themes/wu/wu.json", "components/styles/spacing.rs",
          "components/styles/typography.rs")


def native(root):
    if sys.platform != "darwin":
        print("BLOCKED native requires macOS Metal")
        return "BLOCKED"
    root = root.resolve()
    directory = root
    for part in BASELINE_DIR.parts:
        directory = directory / part
        if directory.is_symlink():
            print("BLOCKED native symlinked baseline directory", directory)
            return "BLOCKED"
    missing = []
    for name in BASELINE_NAMES:
        fixture = directory / (name + ".png")
        if fixture.is_symlink():
            print("BLOCKED native symlinked baseline", fixture)
            return "BLOCKED"
        if not fixture.is_file():
            missing.append(name)
    if missing:
        print("BLOCKED native missing reviewed baselines in", BASELINE_DIR, missing)
        return "BLOCKED"
    env = os.environ.copy()
    env.pop("UPDATE_BASELINE", None)
    outputs = root / "target/visual_tests"
    outputs.mkdir(parents=True, exist_ok=True)
    # Old screenshots may be hard links to the reviewed images.
    env["VISUAL_TEST_OUTPUT_DIR"] = tempfile.mkdtemp(prefix="run-", dir=outputs)
    print("Native screenshots and diffs", env["VISUAL_TEST_OUTPUT_DIR"])
    result = subprocess.run(RUNNER, cwd=root, env=env, text=True, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, errors="replace")
    print(result.stdout)
    if result.returncode:
        return "FAIL"
    if "Passed: 5" not in result.stdout.splitlines() or "Failed: 0" not in result.stdout.splitlines():
        print("BLOCKED native incomplete visual test summary")
        return "BLOCKED"
    return "PASS"


@contextmanager
def serve(root):
    assets = {}
    for name in ASSETS:
        path = root / name
        if path.resolve() != path:
            raise OSError(f"Unexpected symlink in {name}")
        assets["/" + name] = path.read_bytes()

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            if self.path == "/favicon.ico":
                self.send_response(204)
                self.end_headers()
                return
            if self.path not in assets:
                self.send_error(404)
                return
            kind = "text/html" if self.path == "/" + GALLERY else "text/plain"
            if self.path.endswith(".svg"):
                kind = "image/svg+xml"
            self.send_response(200)
            self.send_header("Content-Type", kind + "; charset=utf-8")
            self.end_headers()
            self.wfile.write(assets[self.path])

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = Thread(target=server.serve_forever)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}/{GALLERY}"
        finally:
            server.shutdown()
            thread.join()


def require(condition, message):
    if not condition:
        raise AssertionError(message)


def check_tokens(page, source):
    page.locator('[data-view="tokens"]').click()
    page.locator("#source").filter(has_text=source).wait_for(state="visible")
    saved = page.evaluate("JSON.parse(document.getElementById('ui-tokens').textContent)")
    for index, item in enumerate(saved["themes"]):
        page.select_option("#theme", index=index)
        rendered = page.evaluate("""() => {
            const style = document.documentElement.style
            return {name: theme.value, appearance: style.colorScheme,
                    style: Object.fromEntries(keys.map(key =>
                        [key, style.getPropertyValue('--'+key.replaceAll('.', '-'))]))}
        }""")
        require(rendered == item, f"{source}: palette mismatch for {item['name']}")
        swatches = page.locator("#colors .swatch:visible .between").evaluate_all("""
            rows => rows.map(row => [row.firstChild.textContent, row.querySelector('code').innerText])
        """)
        expected = [[key, color] for key, color in list(item["style"].items())[:12]]
        require(swatches == expected, f"{source}: swatch mismatch for {item['name']}")
    for density in (0, 1, 2):
        page.select_option("#density", index=density)
        expected = [f"{row[density]}px" for row in saved["spacing"]]
        require(page.locator("#space i").evaluate_all("items => items.map(i => i.style.width)") == expected,
                f"{source}: spacing mismatch at density {density}")
    for scale, factor in ((0, 1), (2, 1.5)):
        page.select_option("#scale", index=scale)
        expected = [f"{name} · {size * factor:g}px" for name, size in saved["sizes"].items()]
        require(page.locator("#type code").all_text_contents() == expected, f"{source}: text size mismatch")


def preview_tokens(page, url):
    live = url.startswith("http")
    if live:
        page.route("**/wu.json", lambda route: route.fulfill(status=503), times=1)
    page.goto(url)
    if live:
        check_tokens(page, "Không đọc được source. Đang hiển thị bản lưu.")
        page.reload()
    check_tokens(page, "Đang dùng source" if live else "Bản lưu từ Wu")


def preview(page, url):
    errors = []

    def console(message):
        if message.type == "error":
            if message.location["url"].endswith("/wu.json") and "503" in message.text:
                return
            errors.append(message.text)

    page.on("pageerror", lambda error: errors.append(str(error)))
    page.on("console", console)
    page.set_default_timeout(4000)
    preview_tokens(page, url)
    require(not errors, errors)
    page.locator('[data-view="samples"]').click()
    for level in ("Atoms", "Molecules", "Organisms", "Templates", "Pages"):
        page.locator("#levels button").filter(has_text=level).click()
        labels = page.locator("#gallery summary small").all_text_contents()
        require(labels and all(label.startswith(level) for label in labels), level)
        require(page.evaluate("document.documentElement.scrollWidth <= innerWidth"),
                f"horizontal overflow in {level}")
    page.click("#reset")
    total = page.locator("#gallery article").count()
    page.select_option("#scope", "ui")
    page.fill("#query", "Breadcrumbs")
    require(page.locator('[data-example="workspace.breadcrumbs"]').count(), "shared breadcrumbs")
    page.click("#reset")
    page.fill("#query", "Button")
    matches = page.locator("#gallery summary b").all_text_contents()
    require("Button" in matches and len(matches) < total, "component search")
    sources = page.eval_on_selector("#inventory", "node => JSON.parse(node.textContent)")
    for alias, symbol in (("Label", "Typography"), ("CountBadge", "Badge"),
                          ("Facepile", "AvatarGroup"), ("TabBar", "Tabs")):
        expected = [f"../{path}#L{line}" for name, path, line, kind in sources
                    if name == symbol and kind == "RenderOnce"]
        require(len(expected) == 1, f"Missing or duplicate {symbol} source")
        for query in (alias, symbol):
            page.fill("#query", query)
            links = page.locator("#gallery details a").filter(has_text=f"{symbol} · {symbol} · ui · ")
            require(links.count() == 1 and links.first.get_attribute("href") == expected[0],
                    f"Wrong {query} source")
    page.fill("#query", "ChatView")
    for scope in ("native", "web"):
        page.select_option("#scope", scope)
        links = page.locator("#gallery details a")
        require(links.count() == 1, f"{scope} ChatView")
        expected = [f"../{path}#L{line}" for symbol, path, line, kind in sources
                    if symbol == "ChatView" and (kind == "React") == (scope == "web")]
        require([links.first.get_attribute("href")] == expected, f"Wrong {scope} ChatView source")
    page.select_option("#scope", "native")
    page.fill("#query", "Autocomplete")
    page.select_option("#domain", "workspace")
    require(page.locator("#gallery article").count() == 0, "unrelated domain matched Autocomplete")
    page.select_option("#domain", "agent_chat")
    require(page.locator("#gallery article").count() == 1, "exact domain filter")
    page.locator("#levels button").filter(has_text="Organisms").click()
    require(page.locator("#gallery article").count() == 1 and
            "ModelPicker" in page.locator("#gallery summary").inner_text(), "model picker filters")
    picker = page.locator("#gallery [data-picker]")
    picker.fill("not-a-model")
    page.locator("[data-options] span").wait_for()
    require(page.locator("[data-options] button:visible").count() == 0, "empty model results")
    picker.press("Escape")
    require(page.locator("[data-options]").is_hidden(), "Escape did not close picker")
    picker.fill("cod")
    match = page.locator("[data-options] button:visible")
    require(match.inner_text() == "Codex" and page.locator("[data-options] span").is_hidden(),
            "model filter did not recover")
    match.press("Escape")
    require(page.locator("[data-options]").is_hidden() and picker.evaluate("el => el === document.activeElement"),
            "Escape from an option did not return focus")
    page.click("#reset")
    require(page.locator("#gallery article").count() == total and
            all(not page.input_value(selector) for selector in ("#scope", "#domain", "#query")), "clear filters")
    for number, display in (("0", "0"), ("99", "99"), ("100", "99+")):
        page.fill("[data-count]", number)
        require(page.locator('[data-example="shared.badge"] output').inner_text() == display, "badge cap")
    page.check("[data-large]")
    require(page.locator(".truncate").evaluate("node => node.scrollWidth > node.clientWidth"), "truncation")
    page.click("[data-order]")
    require(page.locator(".pile > button:first-child").count(), "avatar order")
    page.locator("[data-tabs] button").first.press("ArrowRight")
    require(page.locator('[data-tabs] button:last-child:focus[aria-pressed=true]').count(), "tab focus")
    for expected in ("true", "false"):
        page.click("[data-retry]")
        require(page.get_attribute("[data-retry]", "aria-busy") == expected, "retry and cancel")
    for visible in (False, True):
        page.click("[data-split]")
        require(page.locator("[data-pane]").is_visible() == visible, "reopen pane")
    page.click('[data-view="index"]')
    page.locator("#levels button").filter(has_text="Helpers").click()
    helpers = page.locator("#list summary small").all_text_contents()
    require(helpers and all(label.startswith("Helpers") for label in helpers), "helper filter")
    page.select_option("#scope", "ui")
    page.select_option("#domain", "shared")
    page.fill("#query", "picker")
    require(any(" · picker · " in label for label in page.locator("#list summary small").all_text_contents()),
            "shared picker helpers")
    require(page.evaluate("document.documentElement.scrollWidth <= innerWidth"), "index overflow")
    require(not errors, errors)


def browser(root):
    try:
        from playwright.sync_api import Error, sync_playwright
    except ImportError as error:
        print("BLOCKED browser requires Playwright and Chrome", error)
        return "BLOCKED"
    try:
        with serve(root) as live, sync_playwright() as playwright:
            chrome = playwright.chromium.launch(channel="chrome")
            try:
                for url in ((root / GALLERY).as_uri(), live):
                    for width in (375, 1280):
                        print("Browser", url, width)
                        page = chrome.new_page(viewport={"width": width, "height": 900})
                        preview(page, url)
                        page.close()
            except (Error, AssertionError) as error:
                print("FAIL browser", error)
                return "FAIL"
            finally:
                chrome.close()
    except (Error, OSError) as error:
        print("BLOCKED browser", error)
        return "BLOCKED"
    return "PASS"


def checks(dry_run):
    print("Playwright Chrome file and HTTP at 375 and 1280 px")
    print("$", *RUNNER)
    print("Manual review required separately for feature coverage, keyboard, failure and cancellation")
    if dry_run:
        return ["PLANNED", "PLANNED"]
    results = []
    for check in (browser, native):
        result = check(Path.cwd())
        print(result, check.__name__)
        results.append(result)
    return results
