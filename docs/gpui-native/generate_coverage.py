"""Generate the Wu GPUI Native source inventory from the pinned dev tree.

Run from the repository root with Python 3.11+. This prints the source baseline
to stdout so it can be compared with the coverage table after adding runtime
evidence.
"""

from collections import Counter
import csv
import re
import subprocess
import sys
import tarfile
import tomllib

base = '15de3701'
archive_command = ['git', 'archive', base, 'crates', 'components', 'extensions']
with subprocess.Popen(archive_command, stdout=subprocess.PIPE) as process:
    with tarfile.open(fileobj=process.stdout, mode='r|') as archive:
        files = {}
        for member in archive:
            language_config = re.fullmatch(r'extensions/[^/]+/languages/[^/]+/config\.toml', member.name)
            if member.isfile() and (language_config or member.name.endswith(('.rs', '/Cargo.toml', '/extension.toml'))):
                with archive.extractfile(member) as stream:
                    files[member.name] = stream.read().decode()
    if process.wait():
        raise SystemExit('Failed to read the pinned dev source tree')
tracked = sorted(files)

rows = {}
header = ('id', 'kind', 'owner', 'target', 'fixture', 'baseline_steps', 'expected_baseline_outcome', 'required_capabilities', 'contract_version', 'rust_entry', 'rollback', 'evidence')
pending = 'dev 15de3701 source; runtime pending; migration blocked.'
desktop = 'Desktop applicability pending per target (Linux, macOS, Windows)'
generic_fixture = 'Disposable profile and synthetic workspace with owning context focused'
baseline_interfaces = {
    'action': 'GPUI action inventory',
    'action-alias': 'GPUI legacy action name resolution',
    'action-type': 'GPUI typed action dispatch',
    'dynamic-family': 'Rust runtime discovery',
    'dynamic-registration': 'Rust runtime provider registration',
    'extension': 'Rust extension manifest loader',
    'extension-contribution': 'Rust extension contribution loader',
    'extension-registration': 'Rust extension host proxy',
    'extension-language': 'Rust language configuration loader',
    'extension-wasm': 'Rust WASM extension host ABI',
    'handler': 'GPUI context action listener',
    'menu': 'GPUI application menu dispatch',
    'page': 'Rust page entry',
    'window': 'GPUI desktop window creation',
}

def add(identifier, kind, owner, scenario, outcome, entry, *, target=desktop, fixture=generic_fixture, capabilities=None, contract=None, rollback=None, evidence=pending):
    assert identifier not in rows, identifier
    if capabilities is None:
        capabilities = f'Rust-only baseline: {baseline_interfaces[kind]}'
    if contract is None:
        contract = f'dev {base}: {baseline_interfaces[kind]}'
    if rollback is None:
        rollback = f'Disable experimental routing for {identifier}, restore the disposable fixture in {owner} ({entry}), and repeat the baseline steps in Rust.'
    rows[identifier] = (identifier, kind, owner, target, fixture, scenario, outcome, capabilities, contract, entry, rollback, evidence)

pages = {
    'agent_chat': ('Open agent chat, stream from a stub harness, cancel, reopen and restore an unsent draft', 'Chat panel and tab use Rust-owned session state. Reopening does not send another turn.'),
    'ai_workflow': ('Open legacy and Builder workflows. Rename, preview a legacy upgrade, switch profile and exercise false and exhausted loop branches.', 'Workflow UUID remains stable, preview precedes copy, and drafts stay scoped to the profile.'),
    'auto_update_ui': ('Invoke the update check with a fake update service. Exercise notification and updater error states.', 'Update UI reflects availability, fetch failure and its Rust updater state.'),
    'call_hierarchy': ('Open incoming and outgoing calls from an LSP-backed symbol and select a result.', 'Results correspond to the chosen direction and jump to the selected location.'),
    'command_palette': ('Open the palette in editor and panel contexts, search a command, confirm it and reopen.', 'The active context supplies commands, and selection dispatches the matching action.'),
    'component_preview': ('Open the developer component preview and select a component.', 'The requested preview renders in the developer view.'),
    'db_client': ('Open a synthetic database connection and query tab. Cancel one sandbox transaction.', 'Rust owns the connection and query state and cancellation does not duplicate writes.'),
    'debugger_tools': ('Open the debug adapter log for a fake debug session and select its adapter.', 'The log view shows events for the selected debug adapter.'),
    'debugger_ui': ('Start a fake debug session, hit a breakpoint, inspect data and resume.', 'Debugger panel reflects the session and resume reaches the Rust adapter once.'),
    'dev_container': ('Open a fixture project with a synthetic dev-container configuration and cancel connection.', 'Rust opens the dev-container flow and cancellation keeps the existing workspace usable.'),
    'diagnostics': ('Open project diagnostics for a fixture with one known warning and navigate to it.', 'The selected diagnostic navigates to its source range.'),
    'editor': ('Open a synthetic file, type with IME, select and copy text, undo and reopen.', 'Document state, composition, selection and clipboard follow Rust editor behavior.'),
    'encoding_selector': ('Open the encoding selector for a fixture file and choose a supported alternative.', 'The selected encoding is applied by the editor.'),
    'extensions_ui': ('Open extensions, filter to a fixture extension, and invoke its local developer action.', 'Extension status and action outcomes come from the Rust extension host.'),
    'file_finder': ('Open the file finder in a two-root workspace and select a known file.', 'The selected result opens the matching path in the correct root.'),
    'git_ui': ('Open a disposable repository, inspect its diff and stage one hunk.', 'Only the chosen hunk changes the Git index.'),
    'go_to_line': ('Open Go to Line for a known buffer, enter a line and confirm.', 'The editor caret moves to the requested line.'),
    'image_viewer': ('Open a fixture PNG and change its zoom.', 'The image preview displays the file and responds to zoom.'),
    'inspector_ui': ('In a developer build, toggle the inspector and select an element.', 'The inspector reflects the selected GPUI element.'),
    'keymap_editor': ('Find an action, assign a shortcut in a disposable profile and reopen the editor.', 'The shortcut appears on the action and persists through reopen.'),
    'language_onboarding': ('Open a fixture that produces a language onboarding prompt and dismiss it.', 'The language-specific prompt and dismissal are handled by Rust.'),
    'language_selector': ('Open the language selector for an existing buffer and select another language.', 'The buffer switches to the chosen language.'),
    'language_tools': ('Open syntax, highlights, key context and language server log views on a fixture.', 'Each developer view reflects the active source or server context.'),
    'line_ending_selector': ('Open the line ending selector, choose an alternative and save.', 'Saving uses the selected line ending in the fixture file.'),
    'lsp_command_selector': ('With a fake language server providing one command, open the selector and invoke it.', 'The selected LSP command and arguments are dispatched to the supplying server.'),
    'lsp_locations': ('Request locations for a fixture symbol with multiple results and choose one.', 'The selected result opens the correct file and range.'),
    'markdown_preview': ('Open a fixture Markdown preview, edit its source and select a local link.', 'The preview refreshes and resolves the local link against its source.'),
    'onboarding': ('Open a fresh disposable profile and exercise the first-open view and keymap picker.', 'The onboarding view and keymap selection use the Rust startup path.'),
    'open_path_prompt': ('Invoke the path prompt and choose one known synthetic path.', 'The selected path reaches the caller and cancellation returns focus.'),
    'outline': ('Open the symbol outline for a fixture document and select a symbol.', 'Selection moves the editor to the symbol range.'),
    'outline_panel': ('Focus the outline panel, change active source, and select a symbol.', 'The outline follows the active buffer and jumps to the selected range.'),
    'picker_preview': ('Move between two fixture results in a picker that uses preview.', 'The preview follows the currently selected row.'),
    'project_panel': ('Open two fixture roots, reveal a nested file and select it.', 'Selection and reveal stay attached to the correct root and path.'),
    'project_symbols': ('Search project symbols with a fake LSP and choose a result.', 'Selection navigates to the requested project symbol.'),
    'recent_projects': ('Open a recent synthetic project and exercise a mock remote reconnect.', 'Rust restores the matching project and owns remote connection state.'),
    'remote_connection': ('Open the Rust remote connection flow with a stub host and cancel it.', 'The remote connection status and cancellation come from Rust.'),
    'search': ('Run buffer and project search across two fixture roots and open a match.', 'Each result opens its correct file and range without mixing roots.'),
    'settings_profile_selector': ('Switch between two configured settings profiles and reopen the selector.', 'The selector shows the selected profile and settings update through the Rust store.'),
    'settings_ui': ('Open Settings, switch theme and restart the disposable profile.', 'The theme persists and the settings editor retains normal focus behavior.'),
    'snippets_ui': ('Open or create a synthetic snippet and expand it in a matching buffer.', 'The registered snippet expands in the matching language context.'),
    'svg_preview': ('Open a fixture SVG, edit the source and refresh.', 'The preview reflects the modified SVG.'),
    'tab_switcher': ('Open two tabs, invoke the tab switcher and choose the previous tab.', 'The chosen tab becomes active and focus returns to its item.'),
    'tabular_data_preview': ('Open a small CSV fixture as a preview and navigate a row.', 'The preview displays the fixture columns and records.'),
    'tasks_ui': ('Open a synthetic local task, choose it and cancel or finish it.', 'Task picker and execution represent the Rust task state.'),
    'terminal_view': ('Open a local terminal, send input to a stub process, switch panes and refocus.', 'The same terminal session retains output and input focus.'),
    'theme_selector': ('Preview a fixture theme, cancel it, then confirm another theme.', 'Cancellation restores the original theme and confirmation applies the selected theme.'),
    'toolchain_selector': ('Choose from two synthetic project toolchains in a supported language.', 'Rust applies the toolchain to its owning worktree and language.'),
    'workspace': ('Open two projects in separate windows, switch panes, close and restore a session.', 'Window, pane focus and restored project state remain scoped to their Rust workspace.'),
    'wu_shell': ('Open Wu from a disposable profile and invoke the About action.', 'The Rust shell creates the baseline About window with version and copy controls.'),
}
page_dirs = {path.split('/')[2] for path in tracked if path.startswith('components/pages/')}
assert page_dirs == pages.keys(), page_dirs ^ pages.keys()
for page, (scenario, outcome) in pages.items():
    manifest = f'components/pages/{page}/Cargo.toml'
    config = tomllib.loads(files[manifest])
    entry = f'components/pages/{page}/' + config.get('lib', {}).get('path', 'src/lib.rs')
    assert entry in tracked, entry
    add(page, 'page', page, scenario, outcome, entry)

add('about', 'pilot', 'wu_shell', 'Open Wu > About, copy system information, use Tab and Escape, reopen and check focus return.', 'About shows the release channel, debug suffix, icon, version and optional commit. The Rust copy control writes the baseline text.',
    'components/pages/wu_shell/src/about_window.rs', fixture='Disposable profile with known release and commit metadata',
    capabilities='Validated renderer; compatible embedded Rust control; focus and clipboard delegated to Rust',
    contract='Pending About contract', evidence='Source at dev 15de3701. Explicit experimental candidate. UI wiring and runtime parity pending.')

def owner_of(path):
    parts = path.split('/')
    if parts[0] == 'components' and len(parts) > 2:
        return parts[2].removesuffix('.rs')
    return parts[1]

def with_position(path, source, index):
    return f'{path}:{source.count(chr(10), 0, index) + 1}'

def normalized(value):
    return re.sub(r'[^a-z0-9_]+', '.', value.lower()).strip('.')

def clean(value):
    return ' '.join(value.split())

def segment(text, pos, opening='(', closing=')'):
    level = 1
    start = pos
    while level and pos < len(text):
        char = text[pos]
        if char == opening:
            level += 1
        elif char == closing:
            level -= 1
        pos += 1
    return text[start:pos - 1]

def parse_action_names(body):
    body = re.sub(r'#\[[^\]]*\]', '', body, flags=re.S)
    return re.findall(r'\b([A-Z]\w*)\s*(?:,|$)', body.strip())

def stem(path):
    parts = path.removesuffix('.rs').split('/')
    return '.'.join(part for part in parts if part != 'src')

def is_test_file(path):
    return any(part in {'bench', 'benches', 'test', 'tests', 'test_support', 'test_fixtures', 'examples'} for part in path.split('/')) or re.search(r'(?:/tests|/test_support|_tests?|_test_support|/visual_tests?|/visual_test_runner|/bench_context|/test_context|/test_app|/visual_test_context)\.rs$', path)

comment_rx = re.compile(r'/\*.*?\*/|//[^\n]*|r(?P<hash>\#{1,})".*?"(?P=hash)|(?:b)?r?".*?(?<!\\)"', re.S)
def remove_comments(text):
    def blank(match):
        if match.group().startswith(('/*', '//')):
            return ''.join('\n' if ch == '\n' else ' ' for ch in match.group())
        return match.group()
    return comment_rx.sub(blank, text)

platform_names = {'linux': 'Linux', 'macos': 'macOS', 'windows': 'Windows'}

def cfg_platforms(expression):
    target = re.fullmatch(r'target_os\s*=\s*"(\w+)"', expression.strip())
    if target:
        return set(platform_names) & {target[1]}
    negative_target = re.fullmatch(r'not\(\s*target_os\s*=\s*"(\w+)"\s*\)', expression.strip())
    if negative_target:
        return set(platform_names) - {negative_target[1]}
    targets = re.fullmatch(r'any\(((?:\s*target_os\s*=\s*"\w+"\s*,?)+)\)', expression.strip())
    if targets:
        return set(platform_names) & set(re.findall(r'"(\w+)"', targets[1]))
    return None

def platform_ranges(source, masked):
    for attribute in re.finditer(r'#!?\[cfg\(', masked):
        expression = segment(source, attribute.end())
        platforms = cfg_platforms(expression)
        if platforms is None:
            continue
        if attribute[0].startswith('#!'):
            yield (0, len(source), platforms)
            continue
        start = attribute.end() + len(expression) + 2
        cursor = start
        while cursor < len(masked):
            character = masked[cursor]
            if character in '([{':
                closing = {'(': ')', '[': ']', '{': '}'}[character]
                cursor += len(segment(masked, cursor + 1, character, closing)) + 2
                if character == '{':
                    break
                continue
            if character in ',;':
                break
            cursor += 1
        yield (start, cursor, platforms)

counters = Counter()
source_files = []
for path in tracked:
    if not path.endswith('.rs') or is_test_file(path):
        continue
    source_files.append(path)
    raw = files[path]
    source = remove_comments(raw)
    masked = comment_rx.sub(lambda match: ' ' * len(match.group()), source)
    test_spans = []
    for item in re.finditer(r'#\[(?:cfg\(test\)|test|gpui::test(?:\([^]]*\))?)\]\s*(?:#\[[^]]*\]\s*)*(?:pub\s+)?(?:(?:async\s+)?fn|mod)\s+\w+[^;{]*\{', masked):
        end = item.end() + len(segment(masked, item.end(), '{', '}')) + 1
        test_spans.append((item.start(), end))
    owner = owner_of(path)
    applicable_ranges = list(platform_ranges(source, masked))

    def located(kind, label, position, scenario, outcome, **kwargs):
        if any(start <= position < end for start, end in test_spans):
            return
        key = f'{kind}.{stem(path)}.{normalized(label)}'
        counters[key] += 1
        identifier = key if counters[key] == 1 else f'{key}.{counters[key]}'
        entry = with_position(path, source, position)
        matching_platforms = [platforms for start, end, platforms in applicable_ranges if start <= position < end]
        if matching_platforms and kwargs.get('target', desktop) == desktop:
            platforms = set.intersection(*matching_platforms)
            target_names = '/'.join(name for platform, name in platform_names.items() if platform in platforms)
            kwargs['target'] = f'{target_names} (source cfg, runtime pending)' if target_names else 'Other target gated by source cfg (runtime pending)'
        add(identifier, kind, owner, scenario, outcome, entry, **kwargs)

    for match in re.finditer(r'\bactions!\s*[({[]\s*(?:(\w+(?:::\w+)*)\s*,\s*)?\[', source):
        namespace = match[1] or owner
        body = segment(source, match.end(), '[', ']')
        for label in parse_action_names(body):
            action = f'{namespace}::{label}' if match[1] else label
            located('action', action, match.start(), f'Invoke {action} from its Rust key binding or focused action context.',
                    f'Rust constructs and dispatches {action} when a relevant handler is active.')

    for match in re.finditer(r'#\[derive\(([^]]*?)(?:\)\])\s*((?:#\[[^\]]*(?:\[[^\]]*\][^\]]*)?\]\s*)*)(?:(?:pub(?:\([^)]*\))?)\s+)?(?:struct|enum)\s+(\w+)', source, re.S):
        if not re.search(r'\bAction\b', match[1]):
            continue
        attributes = match[2]
        namespace = re.search(r'namespace\s*=\s*([\w:]+)', attributes)
        name = re.search(r'\bname\s*=\s*"([^"]+)"', attributes)
        action = name[1] if name else match[3]
        if namespace:
            action = f'{namespace[1]}::{action}'
        action_kind = 'action-type' if 'no_register' in attributes else 'action'
        scenario = f'Dispatch the typed {action} from its active Rust context.' if action_kind == 'action-type' else f'Invoke {action} with fixture arguments appropriate to its declared type.'
        located(action_kind, action, match.start(), scenario, f'Rust resolves the {action} type and applies its active context handler.')
        if aliases := re.search(r'deprecated_aliases\s*=\s*\[([^\]]*)\]', attributes):
            for alias in re.findall(r'"([^"]+)"', aliases[1]):
                located('action-alias', alias, match.start(), f'Invoke legacy keymap action {alias}.', f'Rust resolves the alias to {action}.')

    for match in re.finditer(r'\bregister_action!\s*\(\s*([\w:]+)', source):
        located('action', match[1], match.start(), f'Invoke manually registered action {match[1]}.', f'Rust resolves {match[1]} through its Action implementation.')

    if path.startswith('extensions/'):
        for match in re.finditer(r'\bzed::register_extension!\s*\(\s*([\w:]+)', source):
            extension_type = match[1]
            located('extension-wasm', extension_type, match.start(),
                    f'Load the {owner} WASM fixture and open a file for its supplied language.',
                    f'The Rust host loads the WASM entry exported for {extension_type}.',
                    fixture=f'Disposable profile with the repository {owner} extension fixture',
                    rollback='Disable experimental routing and reopen the file through the Rust extension host')

    for match in re.finditer(r'(?:\.\s*(register_action(?:_renderer)?|on_action(?:_when)?|listen_for_action)\s*(?:::<([^>]+)>)?\s*\(|\b(register_action(?:_renderer)?)\s*\()', source):
        label = match[2]
        name = match[1] or match[3]
        if match[3] and (source[max(0, match.start() - 20):match.start()].rstrip().endswith(('fn', '$', '::')) or owner.startswith('gpui')):
            continue
        payload = segment(source, match.end())
        typed = re.search(r'(?:\b\w+\s*:\s*&\s*(?:mut\s+)?|\|\s*&)\s*((?:\w+::)*[A-Z]\w*)', payload[:500])
        method = re.match(r'\s*([\w:]+)\s*(?:[,)]|$)', payload)
        editor_method = re.match(r'\s*editor\s*,\s*window\s*,\s*(Editor::\w+)', payload)
        if not label:
            label = (editor_method[1] if editor_method else None) or (typed[1] if typed else None) or (method[1] if method else None)
        snippet = clean(payload[:500])
        if label in {'Workspace', 'App', 'Window', 'Self', 'Editor', 'Pane', 'Project'} or not label:
            label = name + '.context'
        entry = with_position(path, source, match.start())
        action_type = match[2]
        closure = re.search(r'\|([^|{}()]*)\|', payload[:500])
        if action_type is None and closure:
            candidates = re.findall(r'(?:\b\w+\s*:\s*|(?:^|,)\s*)&\s*(?!mut\b)((?:\w+::)*[A-Z]\w*)', closure[1])
            action_type = next((candidate for candidate in candidates if candidate not in {'App', 'Context', 'Editor', 'Pane', 'Project', 'Self', 'Window', 'Workspace'}), None)
        if action_type is None and (type_id := re.search(r'\bTypeId::of::<([\w:]+)>', payload[:500])):
            action_type = type_id[1]
        callback_match = re.match(r'\s*(?:[\w.]+\.)?(?:listener|listener_for)\(\s*([\w:]+)\b', payload)
        # A bare first argument in a multiargument call can be a receiver or type ID.
        direct_callback = re.fullmatch(r'\s*([A-Za-z_]\w*(?:::[A-Za-z_]\w*)*)\s*,?\s*', payload)
        callback = editor_method or callback_match or direct_callback
        callback = callback[1] if callback else None
        setup = f'Open the {owner} surface that installs {name} at {entry}'
        fixture = generic_fixture
        if owner == 'etw_tracing':
            fixture = 'Disposable Windows profile with ETW available and a temporary trace output path'
            setup = f'Launch Wu on Windows so startup at crates/wu/src/main.rs:643 installs the ETW handler at {entry}'
            if action_type in {'SaveEtwTrace', 'CancelEtwTrace'}:
                setup += ' and start a disposable ETW recording first'
        if action_type:
            dispatch = f'dispatch {action_type} in that focus context through its Rust key binding or a typed GPUI dispatch fixture'
            outcome = f'The Rust listener for {action_type} at {entry} receives the dispatch.'
        elif callback:
            dispatch = f'resolve the action parameter of {callback} and dispatch it with the {owner} surface focused'
            outcome = f'Rust dispatch invokes {callback} through {name} at {entry}.'
        else:
            dispatch = f'trace {name} at runtime to record its registered action type and focus context and dispatch the captured type'
            outcome = f'The Rust dispatch reaches the traced {name} callback at {entry}. Type resolution pending. Registration starts with {snippet[:100]}.'
        located('handler', label, match.start(), f'{setup}, then {dispatch}.', outcome,
                fixture=fixture,
                rollback=f'Disable experimental routing for this listener. Recreate the baseline fixture and {owner} focus context at {entry}, then {dispatch}.')

    for match in re.finditer(r'\.\s*(?:open_window|open_window_async)\s*(?:::<[^>]+>)?\s*\(', source):
        scope = list(re.finditer(r'\bfn\s+(\w+)\s*(?:<|\()', source[:match.start()]))
        label = scope[-1][1] if scope else 'open_window'
        if path.endswith('/about_window.rs'):
            label = 'about'
        if owner in {'gpui', 'editor_benchmarks'} or owner.startswith('gpui_') or path.endswith('/ai_workflow/src/performance.rs'):
            continue
        rollback = 'Disable this ID, then close and reopen the window from its Rust action'
        fixture = generic_fixture
        if label == 'files_not_created_on_launch':
            fixture = 'Disposable profile with a startup file or directory creation failure'
            rollback = 'Start from the baseline Rust executable and trigger the same startup failure'
        elif label in {'open_remote_worktree', 'open_remote_project'} or path.endswith('/remote_servers.rs'):
            fixture = 'Disposable profile connected to a stub remote project'
            rollback = 'Disable this ID and reopen the target from the Rust remote session'
        located('window', label, match.start(), f'Exercise the {label} entry with a disposable profile, then close the opened window.',
                f'Rust constructs and owns the {label} window using the linked window creation path.',
                fixture=fixture, rollback=rollback)

    for match in re.finditer(r'\bMenuItem::(action|os_submenu)\s*\(', source):
        payload = segment(source, match.end())
        label_match = re.search(r'"([^"]+)"', payload)
        label = label_match[1] if label_match else clean(payload)[:80]
        dock_registration = source.rfind('.set_dock_menu(', 0, match.start())
        is_dock_menu = dock_registration >= 0 and match.start() < (
            dock_registration + len('.set_dock_menu(') + len(segment(masked, dock_registration + len('.set_dock_menu(')))
        )
        if is_dock_menu and path == 'crates/wu/src/wu.rs':
            located('menu', label, match.start(), 'Open the Wu icon context menu in the macOS Dock and select New Window.',
                    'GPUI dispatches workspace::NewWindow from the macOS Dock.',
                    target='macOS Dock (runtime pending)',
                    rollback='Disable experimental routing for workspace::NewWindow and choose New Window again from the macOS Dock to reopen through Rust.')
        else:
            located('menu', label, match.start(), f'Select {label} from the {owner} application menu where available.',
                    'Rust forwards the selection to its declared action or operating system submenu.',
                    target='macOS (system submenu, runtime pending)' if match[1] == 'os_submenu' else desktop)

    if owner in {'extension_host', 'extension', 'language_extension', 'debug_adapter_extension', 'theme_extension', 'extensions_ui'}:
        for match in re.finditer(r'\.\s*((?:register|load)_(?:extension_language|language|language_server|debug_adapter|debug_locator|snippet|user_theme|icon_theme))\s*\(', source):
            label = match[1]
            located('extension-registration', label, match.start(),
                    f'Load a disposable extension with a matching manifest contribution and exercise {label}.',
                    f'The Rust extension host forwards the matching contribution through {label}.')

    for match in re.finditer(r'\bGlobalCommandPaletteInterceptor::set\s*\(', source):
        located('dynamic-registration', 'command-palette-interceptor', match.start(),
                'Register a fixture palette interceptor, then enter a query in the matching workspace.',
                'The palette obtains interceptor-provided actions and applies exclusion or merge behavior.')

def source_entry(path, needle):
    source = files[path]
    return with_position(path, source, source.index(needle))

dynamic = [
    ('command-palette.focused', 'command_palette', 'components/pages/command_palette/src/command_palette.rs',
     '.available_actions(cx)', 'Focus the editor, a dock panel and an open modal in turn. Compare the actions shown for each context.',
     'The visible commands follow current focus and the active command palette filter.'),
    ('command-palette.interceptors', 'command_palette', 'crates/command_palette_hooks/src/command_palette_hooks.rs',
     'pub struct GlobalCommandPaletteInterceptor', 'Use a controlled interceptor to return a synthetic action, with and without exclusive results.',
     'The generated action is selectable in the owning workspace. The exclusive result hides the default matches.'),
    ('language-server.execute-command', 'lsp_command_selector', 'components/pages/lsp_command_selector/src/lsp_command_selector.rs',
     'fn available_commands', 'Advertise a mock command with the attached server, invoke it through the selector, then remove the advertised capability.',
     'The active buffer supplies only attached-server commands and the selected ID and arguments go to that server.'),
    ('extension.installed.dev.versions', 'extension_host', 'crates/extension_host/src/extension_host.rs',
     'fn rebuild_extension_index', 'Compare a disposable fixture installed extension, a developer checkout and a version change. Reload the index.',
     'Entries are discovered from the current extension manifests. Missing or rejected contributions report their Rust host state.'),
    ('extension.workflow.contributions', 'extension_host', 'crates/extension_host/src/extension_host.rs',
     'fn deserialize_workflow_commands', 'Load a fixture workflow manifest, enumerate contributed nodes and commands, then disable the extension.',
     'The extension host validates the selected contribution and withdraws it when disabled.'),
    ('extension.wasm.capabilities', 'extension_host', 'crates/extension_host/src/extension_host.rs',
     'for (manifest, wasm_extension) in &wasm_extensions', 'Use a controlled WASM fixture with language server, debug adapter and debug locator definitions.',
     'The loaded manifest supplies registrations to the existing extension host proxies.'),
    ('extension.remote.capabilities', 'extension_host', 'crates/extension_host/src/headless_host.rs',
     'async fn load_extension', 'Attach a test remote host, synchronize its fixture extension, reconnect and compare enabled contributions.',
     'The headless Rust host loads contributions for the remote project and reconciles them on reconnect.'),
    ('workspace.tasks', 'tasks_ui', 'components/pages/tasks_ui/src/tasks_ui.rs',
     'pub fn init', 'Load fixture user and worktree task configurations, choose a task and compare after changing the active worktree.',
     'The task picker resolves entries from the active project context and launches the selected Rust task.'),
    ('user.keymap', 'gpui', 'crates/gpui/src/action.rs',
     'pub fn build_action', 'Bind a Rust command with JSON fixture arguments in a disposable profile and compare reload with an invalid ID.',
     'The action registry builds known actions and rejects unrecognized names.'),
]
for identifier, owner, path, needle, scenario, outcome in dynamic:
    runtime_interface = {
        'command-palette.focused': 'GPUI focused action enumeration',
        'command-palette.interceptors': 'Rust palette interceptor',
        'language-server.execute-command': 'LSP executeCommandProvider and Rust LSP dispatch',
        'extension.installed.dev.versions': 'Rust installed extension index',
        'extension.workflow.contributions': 'Rust workflow contribution manifest loader',
        'extension.wasm.capabilities': 'Rust WASM extension host proxy',
        'extension.remote.capabilities': 'Rust remote extension synchronization',
        'workspace.tasks': 'Rust task inventory for the active workspace',
        'user.keymap': 'GPUI action lookup for user keymap bindings',
    }[identifier]
    entry = source_entry(path, needle)
    scenario = f'{scenario} At {entry}, record the resolved runtime ID, owning context and dispatch or registration result.'
    rollback = f'Disable experimental routing for the recorded runtime ID, reload the original {owner} fixture, and repeat the Rust trace at {entry}.'
    add(f'dynamic.{identifier}', 'dynamic-family', owner, scenario, outcome, entry, rollback=rollback,
        capabilities=f'Rust-only baseline: {runtime_interface}', contract=f'dev {base}: {runtime_interface}',
        evidence='Source at dev 15de3701. Runtime expansion and evidence pending. All instances blocked.')

for manifest in (path for path in tracked if path.startswith('extensions/') and path.endswith('/extension.toml')):
    extension = tomllib.loads(files[manifest])
    extension_id = extension['id']
    fixture = f'Disposable profile with the repository {extension_id} extension fixture'
    manifest_contract = f"dev {base}: extension {extension['version']} manifest schema {extension['schema_version']}"
    add(f'extension.{extension_id}', 'extension', 'extension_host', f'Load the {extension_id} fixture and inspect the registered capabilities.',
        f'The Rust host loads the contributions declared by {extension_id}.', manifest, fixture=fixture,
        contract=manifest_contract, rollback='Disable experimental routing and reopen in the Rust extension UI')
    extension_directory = manifest.rsplit('/', 1)[0]
    for config in (path for path in tracked if path.startswith(f'{extension_directory}/languages/') and path.endswith('/config.toml')):
        language = tomllib.loads(files[config])
        name = language['name']
        grammar = language['grammar']
        add(f'extension.{extension_id}.language.{normalized(name)}', 'extension-language', 'language_extension',
            f'Load {extension_id} and open a fixture with a {name} suffix from the linked language configuration.',
            f'The Rust language registry resolves {name} with the {grammar} grammar.', config, fixture=fixture,
            capabilities=f'Rust-only baseline: language configuration and {grammar} grammar',
            contract=f'dev {base}: LanguageConfig and extension manifest schema {extension["schema_version"]}',
            rollback='Disable experimental routing and reopen the file in the Rust editor')
    for kind in ('language_servers', 'grammars', 'debug_adapters', 'debug_locators', 'workflow', 'capabilities'):
        contribution = extension.get(kind, {})
        if kind == 'workflow' and contribution:
            entries = [contribution['entry']]
        elif kind == 'capabilities':
            entries = [f"{item['kind']}.{item.get('command', index)}" for index, item in enumerate(contribution, start=1)]
        else:
            entries = contribution.keys()
        for item in entries:
            target = desktop
            if kind == 'capabilities' and extension_id == 'test-extension':
                executable = item.rsplit('.', 1)[-1]
                target = {'cmd': 'Windows', 'echo': 'Linux/macOS'}.get(executable, desktop)
            contract = f'{manifest_contract}: {kind}'
            if kind == 'workflow':
                contract = f'{contract}, workflow API {contribution["api_version"]}'
            add(f'extension.{extension_id}.{kind}.{normalized(item)}', 'extension-contribution', 'extension_host',
                f'Load {extension_id} and request the declared {kind} contribution {item}.',
                f'The Rust extension host exposes or validates {item} according to the manifest.', manifest, fixture=fixture,
                target=target, capabilities=f'Rust-only baseline: {kind} manifest contribution {item}', contract=contract,
                rollback='Disable experimental routing and re-enter through the Rust extension host')

writer = csv.writer(sys.stdout, delimiter='\t', lineterminator='\n')
writer.writerow(header)
writer.writerows(sorted(rows.values(), key=lambda row: (row[1], row[0])))
print(f'{len(source_files)} Rust sources, {len(rows)} rows', file=sys.stderr)
for kind, count in sorted(Counter(row[1] for row in rows.values()).items()):
    print(f'{kind} {count}', file=sys.stderr)
