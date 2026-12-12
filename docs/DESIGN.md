# Wu interface design

## Review before implementation

Before changing native UI, create an interactive prototype at `docs/specs/YYYY-MM-DD-<feature>.html` alongside the matching design. Demonstrate the changed interactions, including failure and cancellation where applicable. Obtain explicit user review and approval before editing native UI unless the user explicitly waives this step.

Open the [interactive Storybook](storybook.html) directly for an offline snapshot. For current values, run `python3 -m http.server 8000 --bind 127.0.0.1` from the repository root and open [the live preview](http://127.0.0.1:8000/docs/storybook.html). Check the data source label after reloading. Stop the server with Ctrl-C.

Compare the proposed UI at both density extremes and with enlarged text. Use the native `workspace::OpenComponentPreview` action for registered components after implementation. Browser rendering approximates GPUI.

## Component library

Use the gallery in [storybook.html](storybook.html) for visual families. Expand a name to find the native or website implementation. Search **Source index** for original symbols, paths or [Material UI](https://mui.com/material-ui/all-components/) role names. These names are analogies. Wu retains its own styling and APIs.

[Atomic Design](https://atomicdesign.bradfrost.com/chapter-2/) levels describe composition. Atoms are primitives, molecules combine controls, organisms own a feature region, templates arrange regions and pages are complete screens. Classification is heuristic. Render helpers have their own filter.

Refresh the embedded index from the repository root after moving components. Use a disposable Python environment with `tree-sitter==0.27.0` (use `tree-sitter==0.25.2` on Python 3.10), `tree-sitter-rust==0.24.2` and `tree-sitter-typescript==0.23.2`, then run `python3 docs/scan_ui.py`. The scanner indexes explicit GPUI Render, RenderOnce and Element implementations, shared layout functions, typed render helpers and named TSX components. It excludes test and example paths. Macro-generated UI, inline compositions and runtime states may be absent. Review visual examples separately when implementations change.

## Visual evidence

Install Python Playwright with `python3 -m pip install playwright` and install Google Chrome. Run `./script/verify ui --base "$BASE"` for targeted checks plus browser and native evidence. Chrome checks the offline gallery and live tokens over loopback HTTP at 375 and 1280 px.

On macOS with Metal, obtain the eight reviewed PNGs from the maintainer for the approved revision of the [native runner](../crates/wu/src/visual_test_runner.rs). Place them under the ignored `crates/wu/test_fixtures/visual_tests/` directory. Record the revision, reviewer, macOS version, display scale and fonts. Match that environment before comparing. Review screenshots and diffs in `target/visual_tests/` manually. Only replace a fixture after explicit human approval of that change. Missing fixtures and unsupported hosts block native evidence.

Record which changed states the runner covers and demonstrate uncovered states in Wu. Report keyboard navigation, failure handling and cancellation separately, including reasons for any omissions.

## Tokens

| Need | Use |
| --- | --- |
| Foreground | [Color](../crates/ui/src/styles/color.rs) provides Default for content, Muted for supporting text and Accent for emphasis. Use semantic status colors for feedback. |
| Surface | Resolve backgrounds and borders through the active [theme](../crates/theme). Check contrast in light and dark themes. |
| Spacing | [DynamicSpacing](../crates/ui/src/styles/spacing.rs) follows density. Base8 maps to 4, 8 and 10 at compact, default and comfortable density at the default scale. |
| Depth | Match surrounding [elevation](../crates/ui/src/styles/elevation.rs) for panels and overlays. |

## Typography

Use [StyledTypography](../crates/ui/src/styles/typography.rs) with `font_ui(cx)` for controls and `font_buffer(cx)` for code. Prefer `text_ui(cx)` for body text, `text_ui_sm(cx)` for metadata and `text_ui_lg(cx)` for emphasis. Check truncation with enlarged UI text.

## Component patterns

Start with the [component exports](../crates/ui/src/components.rs). Compose existing controls and preserve their focus, keyboard and disabled behavior. Use stable element IDs for interactive rows. Follow the [icon guidelines](../crates/icons/README.md) for new glyphs.

See the [action row example](design.mdx) for a concrete composition and interaction checks.
