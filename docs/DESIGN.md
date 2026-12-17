# Wu interface design

## Review before implementation

Before changing native UI, create an interactive prototype at `docs/specs/YYYY-MM-DD-<feature>.html` alongside the matching design. Demonstrate the changed interactions, including failure and cancellation where applicable. Obtain explicit user review and approval before editing native UI unless the user explicitly waives this step.

Open the [interactive Storybook](storybook.html) directly for an offline snapshot. For current values, run `python3 -m http.server 8000 --bind 127.0.0.1` from the repository root and open [the live preview](http://127.0.0.1:8000/docs/storybook.html). Check the data source label after reloading. Stop the server with Ctrl-C.

Compare the proposed UI at both density extremes and with enlarged text. Use the native `workspace::OpenComponentPreview` action for registered components after implementation. Browser rendering approximates GPUI.

## Workflow Builder

Install the [local package](../extensions/workflow-builder) from [Extensions](storybook.html#extensions_ui.extensions_page). Open AI Workflows with `ai_workflow::ToggleFocus`. The [panel](storybook.html#workflow.workflow_panel) offers Personal or Company assignment for an unbound local project. Use separate project roots to check both profiles. The original editor remains available when Builder is disabled.

With focus on the [canvas](storybook.html#workflow.workflow_view), press A to open the palette, use the arrow keys and Enter to add a node, or Escape to dismiss. Tab moves between nodes. Home fits the graph. Command or Control with Enter runs it. S stops the run. Check focus and cancellation in Wu. The gallery simulates choices and run state using [buttons](storybook.html#shared.button), [labels](storybook.html#shared.typography) and [list items](storybook.html#shared.list_items).

## Component library

Use the gallery in [storybook.html](storybook.html) for visual families. Expand a name to find the native or website implementation. Search **Source index** for original symbols, paths or [Material UI](https://mui.com/material-ui/all-components/) role names. These names are analogies. Wu retains its own styling and APIs.

[Atomic Design](https://atomicdesign.bradfrost.com/chapter-2/) describes composition independently of role and ownership.

- **Atoms** provide one primitive such as text, a badge or a toggle.
- **Molecules** combine controls for a single task, such as choosing a tab.
- **Organisms** own a feature region, including its interaction state.
- **Templates** arrange regions provided by callers.
- **Pages** are complete screens or feature entry points that coordinate commands, focus and subscriptions.

Keep private children with their page. Promote a control to the lowest suitable shared level when two independent features share its behavior or it already has a general-purpose public API. Follow the [domain vocabulary](DOMAIN.md). A role analogy never changes ownership or requires renaming a specialized API. For example, the Agent Chat model picker owns search and selection even though its role is Autocomplete.

Link every public shared family and domain entry screen to a Storybook example or document a native action or Preview ID and why native evidence is needed. Demonstrate applicable default, hover, focus, pressed, selected and disabled states. Check enlarged text and truncation, keyboard focus, empty results, loading, failure, retry and cancellation. Test Badge at 0, 99 and 100 (99+), AvatarGroup overlap with arbitrary children, pinned tabs and keyboard focus, Escape from model selection, AgentPanel retry and cancellation, and reopening split panes in Workspace.

The scanner resolves native owners from the nearest Cargo manifest. Scope describes the package boundary. Domain describes whose behavior changes, including domain-specific shared packages. GPUI and preview infrastructure stay with the framework. React examples use the synthetic web owner.

<!-- ui-owners:start -->
| package | domain | scope |
| --- | --- | --- |
| activity_indicator | workspace | shared |
| agent_chat | agent_chat | page |
| ai_workflow | workflow | page |
| auto_update_ui | auto_update_ui | page |
| breadcrumbs | workspace | shared |
| call_hierarchy | call_hierarchy | page |
| command_palette | command_palette | page |
| component | framework | framework |
| component_preview | component_preview | page |
| db_client | database | page |
| debugger_tools | debugger_tools | page |
| debugger_ui | debugger_ui | page |
| dev_container | dev_container | page |
| diagnostics | diagnostics | page |
| editor | editor | page |
| encoding_selector | encoding_selector | page |
| extensions_ui | extensions_ui | page |
| file_finder | file_finder | page |
| git_ui | git | page |
| git_ui_core | git | shared |
| go_to_line | go_to_line | page |
| gpui | framework | framework |
| image_viewer | image_viewer | page |
| inspector_ui | inspector_ui | page |
| keymap_editor | keymap_editor | page |
| language_onboarding | language_onboarding | page |
| language_selector | language_selector | page |
| language_tools | language_tools | page |
| line_ending_selector | line_ending_selector | page |
| lsp_command_selector | lsp_command_selector | page |
| lsp_locations | lsp_locations | page |
| markdown | shared | shared |
| markdown_preview | markdown_preview | page |
| notifications | shared | shared |
| onboarding | onboarding | page |
| open_path_prompt | open_path_prompt | page |
| outline | outline | page |
| outline_panel | outline_panel | page |
| panel | shared | shared |
| picker | shared | shared |
| picker_preview | picker_preview | page |
| platform_title_bar | workspace | shared |
| project_panel | project_panel | page |
| project_symbols | project_symbols | page |
| recent_projects | recent_projects | page |
| remote_connection | remote_connection | page |
| search | search | page |
| settings_profile_selector | settings_profile_selector | page |
| settings_ui | settings_ui | page |
| snippets_ui | snippets_ui | page |
| svg_preview | svg_preview | page |
| tab_switcher | tab_switcher | page |
| tabular_data_preview | tabular_data_preview | page |
| tasks_ui | tasks_ui | page |
| terminal_view | terminal_view | page |
| theme | shared | shared |
| theme_selector | theme_selector | page |
| title_bar | workspace | shared |
| toolchain_selector | toolchain_selector | page |
| ui | shared | shared |
| ui_input | shared | shared |
| ui_prompt | shared | shared |
| web | web | framework |
| workspace | workspace | page |
| wu | workspace | page |
| wu_shell | workspace | page |
<!-- ui-owners:end -->

Keep ui independent of pages. Pages may retain the existing normal local dependencies below. Use Cargo package names across both roots. Build and development dependencies are outside this boundary. The Wu binary remains here to constrain its startup dependencies. Its [application views](../components/pages/wu_shell/src/wu_shell.rs) inherit only the existing editor, preview, search and workspace dependencies they use.

<!-- ui-page-edges:start -->
| page | dependencies |
| --- | --- |
| agent_chat | editor, workspace |
| ai_workflow | agent_chat, db_client, editor, workspace |
| auto_update_ui | editor, markdown_preview, workspace |
| call_hierarchy | editor, workspace |
| command_palette | workspace |
| component_preview | workspace |
| db_client | editor, workspace |
| debugger_tools | editor, workspace |
| debugger_ui | debugger_tools, editor, search, tasks_ui, terminal_view, workspace |
| dev_container | workspace |
| diagnostics | editor, workspace |
| editor | workspace |
| encoding_selector | editor, workspace |
| extensions_ui | editor, workspace |
| file_finder | editor, open_path_prompt, picker_preview, workspace |
| git_ui | agent_chat, editor, remote_connection, workspace |
| go_to_line | editor, workspace |
| image_viewer | editor, workspace |
| inspector_ui | editor, workspace |
| keymap_editor | command_palette, editor, search, workspace |
| language_onboarding | editor, workspace |
| language_selector | editor, open_path_prompt, workspace |
| language_tools | editor, workspace |
| line_ending_selector | editor, workspace |
| lsp_command_selector | editor, workspace |
| lsp_locations | editor, picker_preview, workspace |
| markdown_preview | editor, workspace |
| onboarding | workspace |
| open_path_prompt | workspace |
| outline | editor, picker_preview, workspace |
| outline_panel | editor, outline, search, workspace |
| picker_preview | editor |
| project_panel | editor, markdown_preview, svg_preview, workspace |
| project_symbols | editor, picker_preview, workspace |
| recent_projects | dev_container, editor, open_path_prompt, remote_connection, workspace |
| remote_connection | workspace |
| search | editor, picker_preview, workspace |
| settings_profile_selector | workspace |
| settings_ui | editor, search, workspace |
| snippets_ui | open_path_prompt, workspace |
| svg_preview | workspace |
| tab_switcher | editor, workspace |
| tabular_data_preview | editor, workspace |
| tasks_ui | editor, workspace |
| terminal_view | editor, workspace |
| theme_selector | workspace |
| toolchain_selector | editor, open_path_prompt, workspace |
| wu | agent_chat, ai_workflow, auto_update_ui, call_hierarchy, command_palette, component_preview, db_client, debugger_tools, debugger_ui, dev_container, diagnostics, editor, encoding_selector, extensions_ui, file_finder, git_ui, go_to_line, image_viewer, inspector_ui, keymap_editor, language_onboarding, language_selector, language_tools, line_ending_selector, lsp_command_selector, lsp_locations, markdown_preview, onboarding, outline, outline_panel, project_panel, project_symbols, recent_projects, search, settings_profile_selector, settings_ui, snippets_ui, svg_preview, tab_switcher, tabular_data_preview, tasks_ui, terminal_view, theme_selector, toolchain_selector, workspace, wu_shell |
| wu_shell | editor, markdown_preview, search, svg_preview, tabular_data_preview, workspace |
<!-- ui-page-edges:end -->

Use manifest-relative modules (website-relative for web). A wildcard module allows a unique symbol to move within its owner. A wildcard symbol gives a uniform module default, overridden by exact symbols. A wildcard kind includes all render kinds. Shared atomic directories determine composition after migration. Every application view requires a level and a declared owner in components/. Helpers stay in the source index only. Separate former names with commas. A dash means no alias or story. Use a stable story ID such as `shared.badge` on a single `<template data-story="shared.badge">` in Storybook. Keep groups within one domain and level. Reserve `web.*` for React examples. For a native-only demonstration record `native(Preview ID or action) reason` instead. The scanner checks every shared record and native page, then reports remaining records without examples by domain.

<!-- ui-rules:start -->
| owner | module | symbol | kind | level | role | aliases | story |
| --- | --- | --- | --- | --- | --- | --- | --- |
| activity_indicator | * | ActivityIndicator | Render | Molecules | Wu-specific | - | workspace.activity_indicator |
| agent_chat | * | EdgeFaded | Element | Atoms | Wu-specific | - | - |
| agent_chat | * | HeaderButton | RenderOnce | Atoms | IconButton | - | - |
| agent_chat | * | AgentPanel | Render | Pages | Wu-specific | - | agent_chat.agent_panel |
| agent_chat | * | ChatPanel | Render | Organisms | Wu-specific | - | agent_chat.chat_view |
| agent_chat | * | Chip | RenderOnce | Atoms | Chip | - | - |
| agent_chat | * | ChatView | Render | Organisms | Wu-specific | - | agent_chat.chat_view |
| agent_chat | * | BackgroundTasksCard | Render | Organisms | Card | - | - |
| agent_chat | * | DraggedQueued | Render | Molecules | Wu-specific | - | - |
| agent_chat | * | ModelPicker | Render | Organisms | Autocomplete | - | agent_chat.model_picker |
| agent_chat | * | SavedChatPicker | Render | Organisms | Wu-specific | - | - |
| agent_chat | src/usage_rings.rs | * | Render | Molecules | Card | - | - |
| ai_workflow | * | Replay | Render | Organisms | Wu-specific | - | native(workflow_frames) The benchmark measures GPUI frame timing in a native window. |
| ai_workflow | * | WorkflowView | Render | Organisms | Wu-specific | - | workflow.workflow_view |
| ai_workflow | * | WorkflowShell | Render | Organisms | Wu-specific | - | workflow.workflow_shell |
| ai_workflow | * | CredentialForm | RenderOnce | Molecules | Wu-specific | - | workflow.credential_form |
| ai_workflow | * | WorkflowPanel | Render | Pages | Wu-specific | - | workflow.workflow_panel |
| auto_update_ui | * | AnnouncementToastNotification | Render | Molecules | Wu-specific | - | - |
| breadcrumbs | * | Breadcrumbs | Render | Molecules | Breadcrumbs | - | workspace.breadcrumbs |
| call_hierarchy | * | CallHierarchyView | Render | Pages | Wu-specific | - | call_hierarchy.call_hierarchy_view |
| call_hierarchy | * | CallSignatureTooltip | Render | Atoms | Tooltip | - | - |
| command_palette | * | CommandPalette | Render | Pages | Wu-specific | - | command_palette.command_palette |
| component | src/component_layout.rs | * | RenderOnce | Templates | Wu-specific | - | - |
| component_preview | * | ComponentPreview | Render | Organisms | Wu-specific | - | - |
| component_preview | * | ComponentPreviewPage | RenderOnce | Pages | Wu-specific | - | component_preview.component_preview_page |
| db_client | * | DbPanel | Render | Pages | Wu-specific | - | database.db_panel |
| db_client | * | QueryView | Render | Organisms | Wu-specific | - | - |
| debugger_tools | * | DapLogToolbarItemView | Render | Molecules | Wu-specific | - | - |
| debugger_tools | * | DapLogView | Render | Pages | Wu-specific | - | debugger_tools.dap_log_view |
| debugger_ui | * | AttachModal | Render | Organisms | Wu-specific | - | - |
| debugger_ui | * | DebugPanel | Render | Pages | Wu-specific | - | debugger_ui.debug_panel |
| debugger_ui | * | NewProcessModal | Render | Organisms | Wu-specific | - | - |
| debugger_ui | * | AttachMode | RenderOnce | Molecules | Wu-specific | - | - |
| debugger_ui | * | DebugSession | Render | Organisms | Wu-specific | - | - |
| debugger_ui | * | RunningState | Render | Organisms | Wu-specific | - | - |
| debugger_ui | * | SubView | Render | Organisms | Wu-specific | - | - |
| debugger_ui | * | DraggedTabPreview | Render | Molecules | Wu-specific | - | - |
| debugger_ui | * | DebugTerminal | Render | Organisms | Wu-specific | - | - |
| debugger_ui | * | BreakpointList | Render | Organisms | Wu-specific | - | - |
| debugger_ui | * | BreakpointOptionsStrip | RenderOnce | Molecules | Wu-specific | - | - |
| debugger_ui | * | Console | Render | Organisms | Wu-specific | - | - |
| debugger_ui | * | LoadedSourceList | Render | Organisms | Wu-specific | - | - |
| debugger_ui | * | MemoryView | Render | Organisms | Wu-specific | - | - |
| debugger_ui | * | ModuleList | Render | Organisms | Wu-specific | - | - |
| debugger_ui | * | StackFrameList | Render | Organisms | Wu-specific | - | - |
| debugger_ui | * | VariableList | Render | Organisms | Wu-specific | - | - |
| dev_container | * | DevContainerModal | Render | Pages | Wu-specific | - | dev_container.dev_container_modal |
| diagnostics | * | BufferDiagnosticsEditor | Render | Organisms | Wu-specific | - | - |
| diagnostics | * | ProjectDiagnosticsEditor | Render | Pages | Wu-specific | - | diagnostics.project_diagnostics_editor |
| diagnostics | * | DiagnosticIndicator | Render | Atoms | Wu-specific | - | - |
| diagnostics | * | ToolbarControls | Render | Molecules | Wu-specific | - | - |
| editor | * | GutterButtonTooltip | Render | Atoms | Wu-specific | - | - |
| editor | * | Editor | Render | Pages | Wu-specific | - | editor.editor |
| editor | * | PromptEditor | Render | Organisms | Wu-specific | - | - |
| editor | * | EditorElement | Element | Organisms | Wu-specific | - | - |
| editor | * | DiffStyleControls | RenderOnce | Molecules | Wu-specific | - | - |
| editor | * | SplittableEditor | Render | Templates | Wu-specific | - | editor.split_editor_view |
| editor | * | SplitEditorView | RenderOnce | Templates | Wu-specific | - | editor.split_editor_view |
| editor | * | SplitBufferHeadersElement | Element | Molecules | Wu-specific | - | - |
| encoding_selector | * | ActiveBufferEncoding | Render | Atoms | Wu-specific | - | - |
| encoding_selector | * | EncodingSelector | Render | Pages | Autocomplete | - | encoding_selector.encoding_selector |
| extensions_ui | * | ExtensionCard | RenderOnce | Molecules | Card | - | - |
| extensions_ui | * | ExtensionVersionSelector | Render | Organisms | Wu-specific | - | - |
| extensions_ui | * | ExtensionsPage | Render | Pages | Wu-specific | - | extensions_ui.extensions_page |
| file_finder | * | FileFinder | Render | Pages | Wu-specific | - | file_finder.file_finder |
| git_ui | * | GitBlameStatus | Render | Atoms | Wu-specific | - | - |
| git_ui | * | BranchDiff | Render | Organisms | Wu-specific | - | - |
| git_ui | * | BranchDiffToolbar | Render | Molecules | Wu-specific | - | - |
| git_ui | * | BranchList | Render | Organisms | Wu-specific | - | - |
| git_ui | * | DeleteBranchTooltip | Render | Atoms | Wu-specific | - | - |
| git_ui | * | CommitModal | Render | Organisms | Wu-specific | - | - |
| git_ui | * | CommitTooltip | Render | Atoms | Wu-specific | - | - |
| git_ui | * | CommitView | Render | Organisms | Wu-specific | - | - |
| git_ui | * | CommitViewToolbar | Render | Molecules | Wu-specific | - | - |
| git_ui | * | DiffMultibuffer | Render | Organisms | Wu-specific | - | - |
| git_ui | src/git_graph.rs | * | Render | Organisms | Wu-specific | - | - |
| git_ui | * | StashMessageModal | Render | Organisms | Wu-specific | - | - |
| git_ui | * | SquashCommitsModal | Render | Organisms | Wu-specific | - | - |
| git_ui | * | GitPanel | Render | Pages | Wu-specific | - | git.git_panel |
| git_ui | * | GitPanelMessageTooltip | Render | Atoms | Wu-specific | - | - |
| git_ui | * | PanelRepoFooter | RenderOnce | Molecules | Wu-specific | - | - |
| git_ui | * | GitPicker | Render | Organisms | Wu-specific | - | - |
| git_ui | * | RenameBranchModal | Render | Organisms | Wu-specific | - | - |
| git_ui | * | CreateTagModal | Render | Organisms | Wu-specific | - | - |
| git_ui | * | RefPickerModal | Render | Organisms | Wu-specific | - | - |
| git_ui | * | GitStatusIcon | RenderOnce | Atoms | Icon | - | - |
| git_ui | * | GitCloneModal | Render | Organisms | Wu-specific | - | - |
| git_ui | * | MultiDiffView | Render | Organisms | Wu-specific | - | - |
| git_ui | * | PickerPrompt | Render | Molecules | Wu-specific | - | - |
| git_ui | * | ProjectDiff | Render | Organisms | Wu-specific | - | - |
| git_ui | * | ProjectDiffToolbar | Render | Molecules | Wu-specific | - | - |
| git_ui | * | RepositorySelector | Render | Organisms | Autocomplete | - | - |
| git_ui | * | SoloDiffView | Render | Organisms | Wu-specific | - | - |
| git_ui | * | SoloDiffStyleToolbar | Render | Molecules | Wu-specific | - | - |
| git_ui | * | SoloDiffGitToolbar | Render | Molecules | Wu-specific | - | - |
| git_ui | * | StagedDiff | Render | Organisms | Wu-specific | - | - |
| git_ui | * | StagedDiffToolbar | Render | Molecules | Wu-specific | - | - |
| git_ui | * | StashList | Render | Organisms | Wu-specific | - | - |
| git_ui | * | TextDiffView | Render | Organisms | Wu-specific | - | - |
| git_ui | * | UnstagedDiff | Render | Organisms | Wu-specific | - | - |
| git_ui | * | UnstagedDiffToolbar | Render | Molecules | Wu-specific | - | - |
| git_ui_core | * | AskPassModal | Render | Organisms | Wu-specific | - | git.ask_pass_modal |
| git_ui_core | * | FileDiffView | Render | Organisms | Wu-specific | - | git.file_diff_view |
| git_ui_core | * | FileDiffStyleToolbar | Render | Molecules | Wu-specific | - | git.file_diff_style_toolbar |
| git_ui_core | * | GitPickerPopover | Render | Molecules | Popover | - | git.git_picker_popover |
| git_ui_core | * | WorktreePicker | Render | Organisms | Wu-specific | - | git.worktree_picker |
| git_ui_core | * | DeleteWorktreeTooltip | Render | Atoms | Wu-specific | - | git.delete_worktree_tooltip |
| git_ui_core | * | WorktreeFetchFailedToast | Render | Molecules | Snackbar | - | git.worktree_fetch_failed_toast |
| go_to_line | * | CursorPosition | Render | Atoms | Wu-specific | - | - |
| go_to_line | * | GoToLine | Render | Pages | Wu-specific | - | go_to_line.go_to_line |
| gpui | src/element.rs | * | * | Atoms | Wu-specific | - | - |
| gpui | * | Anchored | Element | Atoms | Wu-specific | - | - |
| gpui | src/elements/animation.rs | * | Element | Atoms | Wu-specific | - | - |
| gpui | * | Canvas | Element | Atoms | Wu-specific | - | - |
| gpui | * | ContainerQuery | Element | Atoms | Wu-specific | - | - |
| gpui | * | Deferred | Element | Atoms | Wu-specific | - | - |
| gpui | * | Div | Element | Atoms | Box | - | - |
| gpui | * | Stateful | Element | Atoms | Wu-specific | - | - |
| gpui | * | ImageCacheElement | Element | Atoms | Wu-specific | - | - |
| gpui | * | Img | Element | Atoms | Wu-specific | - | - |
| gpui | * | List | Element | Organisms | List | - | - |
| gpui | * | Surface | Element | Atoms | Box | - | - |
| gpui | * | Svg | Element | Atoms | SvgIcon | - | - |
| gpui | * | Text | Element | Atoms | Typography | - | - |
| gpui | * | SharedString | Element | Atoms | Typography | - | - |
| gpui | * | StyledText | Element | Atoms | Typography | - | - |
| gpui | * | InteractiveText | Element | Atoms | Wu-specific | - | - |
| gpui | * | UniformList | Element | Organisms | List | - | - |
| gpui | * | Inspector | Render | Organisms | Wu-specific | - | - |
| gpui | * | ExternalPaths | Render | Atoms | Wu-specific | - | - |
| gpui | src/view.rs | * | * | Atoms | Wu-specific | - | - |
| gpui | * | FallbackPromptRenderer | Render | Organisms | Wu-specific | - | - |
| image_viewer | * | ImageInfo | Render | Molecules | Wu-specific | - | - |
| image_viewer | * | ImageContentElement | Element | Organisms | Wu-specific | - | - |
| image_viewer | * | ImageView | Render | Pages | Wu-specific | - | image_viewer.image_view |
| image_viewer | * | ImageViewToolbarControls | Render | Molecules | Wu-specific | - | - |
| inspector_ui | * | DivInspector | Render | Pages | Wu-specific | - | inspector_ui.div_inspector |
| keymap_editor | * | KeybindContextString | RenderOnce | Atoms | Wu-specific | - | - |
| keymap_editor | * | KeymapEditor | Render | Pages | Wu-specific | - | keymap_editor.keymap_editor |
| keymap_editor | * | SyntaxHighlightedText | RenderOnce | Atoms | Wu-specific | - | - |
| keymap_editor | * | KeybindingEditorModal | Render | Organisms | Wu-specific | - | - |
| keymap_editor | * | ActionArgumentsEditor | Render | Organisms | Wu-specific | - | - |
| keymap_editor | * | KeystrokeInput | Render | Molecules | TextField | - | - |
| language_onboarding | * | BasedPyrightBanner | Render | Molecules | Alert | - | - |
| language_selector | * | ActiveBufferLanguage | Render | Atoms | Wu-specific | - | - |
| language_selector | * | LanguageSelector | Render | Pages | Autocomplete | - | language_selector.language_selector |
| language_tools | * | HighlightsTreeView | Render | Pages | Wu-specific | - | language_tools.highlights_tree_view |
| language_tools | * | HighlightsTreeToolbarItemView | Render | Molecules | Wu-specific | - | - |
| language_tools | * | KeyContextView | Render | Pages | Wu-specific | - | language_tools.key_context_view |
| language_tools | * | LspButton | Render | Atoms | Wu-specific | - | - |
| language_tools | * | LspLogView | Render | Pages | Wu-specific | - | language_tools.lsp_log_view |
| language_tools | * | LspLogToolbarItemView | Render | Molecules | Wu-specific | - | - |
| language_tools | * | SyntaxTreeView | Render | Pages | Wu-specific | - | language_tools.syntax_tree_view |
| language_tools | * | SyntaxTreeToolbarItemView | Render | Molecules | Wu-specific | - | - |
| line_ending_selector | * | LineEndingIndicator | Render | Atoms | Wu-specific | - | - |
| line_ending_selector | * | LineEndingSelector | Render | Pages | Wu-specific | - | line_ending_selector.line_ending_selector |
| lsp_command_selector | * | LspCommandSelector | Render | Pages | Wu-specific | - | lsp_command_selector.lsp_command_selector |
| lsp_locations | * | LspLocationsPicker | Render | Pages | Wu-specific | - | lsp_locations.lsp_locations_picker |
| markdown | * | MarkdownElement | Element | Organisms | Wu-specific | - | shared.markdown_element |
| markdown | * | HighlightedLine | Element | Atoms | Wu-specific | - | shared.highlighted_line |
| markdown_preview | * | MarkdownPreviewView | Render | Pages | Wu-specific | - | markdown_preview.markdown_preview_view |
| notifications | * | StatusToast | Render | Molecules | Snackbar | - | shared.status_toast |
| onboarding | * | BaseKeymapSelector | Render | Organisms | Wu-specific | - | - |
| onboarding | * | MultibufferHint | Render | Molecules | Wu-specific | - | - |
| onboarding | * | Onboarding | Render | Pages | Wu-specific | - | onboarding.onboarding |
| onboarding | * | ThemePreviewTile | RenderOnce | Molecules | Wu-specific | - | - |
| outline | * | OutlineView | Render | Pages | Wu-specific | - | outline.outline_view |
| outline_panel | * | OutlinePanel | Render | Pages | Wu-specific | - | outline_panel.outline_panel |
| panel | * | PanelTab | RenderOnce | Molecules | Tab | - | shared.panel_tab |
| picker | * | EmptyHead | Render | Atoms | Wu-specific | - | shared.empty_head |
| picker | * | HighlightedMatch | RenderOnce | Atoms | Wu-specific | - | shared.highlighted_match |
| picker | * | HighlightedMatchWithPaths | RenderOnce | Molecules | Wu-specific | - | shared.highlighted_match_with_paths |
| picker | * | PickerPopoverMenu | RenderOnce | Molecules | Wu-specific | - | shared.picker_popover_menu |
| picker | * | Picker | Render | Organisms | Wu-specific | - | shared.picker |
| picker | * | DragPreview | Render | Molecules | Wu-specific | - | shared.drag_preview |
| platform_title_bar | * | PlatformTitleBar | Render | Templates | AppBar | - | workspace.platform_title_bar |
| platform_title_bar | * | LinuxWindowControls | RenderOnce | Molecules | Wu-specific | - | workspace.linux_window_controls |
| platform_title_bar | * | WindowControl | RenderOnce | Atoms | Wu-specific | - | workspace.window_control |
| platform_title_bar | * | WindowsWindowControls | RenderOnce | Molecules | Wu-specific | - | workspace.windows_window_controls |
| platform_title_bar | * | WindowsCaptionButton | RenderOnce | Atoms | Wu-specific | - | workspace.windows_caption_button |
| platform_title_bar | * | SystemWindowTabs | Render | Molecules | Tabs | - | workspace.system_window_tabs |
| platform_title_bar | * | DraggedWindowTab | Render | Molecules | Wu-specific | - | workspace.dragged_window_tab |
| project_panel | * | FileInfoModal | Render | Organisms | Wu-specific | - | - |
| project_panel | * | ProjectPanel | Render | Pages | Wu-specific | - | project_panel.project_panel |
| project_panel | * | DraggedProjectEntryView | Render | Molecules | Wu-specific | - | - |
| recent_projects | * | DisconnectedOverlay | Render | Molecules | Backdrop | - | - |
| recent_projects | * | RecentProjects | Render | Pages | Wu-specific | - | recent_projects.recent_projects |
| recent_projects | src/remote_servers.rs | * | Render | Organisms | Wu-specific | - | - |
| recent_projects | * | SidebarRecentProjects | Render | Organisms | Wu-specific | - | - |
| recent_projects | * | WslOpenModal | Render | Organisms | Wu-specific | - | - |
| remote_connection | * | RemoteConnectionPrompt | Render | Organisms | Wu-specific | - | - |
| remote_connection | * | SshConnectionHeader | RenderOnce | Molecules | Wu-specific | - | - |
| remote_connection | * | RemoteConnectionModal | Render | Pages | Wu-specific | - | remote_connection.remote_connection_modal |
| search | * | BufferSearchBar | Render | Organisms | Wu-specific | - | - |
| search | * | ProjectSearchView | Render | Pages | Wu-specific | - | search.project_search_view |
| search | * | ProjectSearchBar | Render | Organisms | Wu-specific | - | - |
| search | * | SearchPanel | Render | Pages | Wu-specific | - | search.search_panel |
| search | * | TextFinder | Render | Organisms | Wu-specific | - | - |
| settings_profile_selector | * | SettingsProfileSelector | Render | Pages | Wu-specific | - | settings_profile_selector.settings_profile_selector |
| settings_ui | * | EnumVariantDropdown | RenderOnce | Molecules | Select | - | settings_ui.enum_variant_dropdown |
| settings_ui | * | SettingsInputField | RenderOnce | Molecules | TextField | - | settings_ui.settings_input_field |
| settings_ui | * | NumberField | RenderOnce | Molecules | NumberField | - | settings_ui.number_field |
| settings_ui | * | SettingsSectionHeader | RenderOnce | Atoms | Wu-specific | - | - |
| settings_ui | * | SettingsWindow | Render | Pages | Wu-specific | - | settings_ui.settings_window |
| snippets_ui | * | ScopeSelector | Render | Pages | Wu-specific | - | snippets_ui.scope_selector |
| svg_preview | * | SvgPreviewView | Render | Pages | Wu-specific | - | svg_preview.svg_preview_view |
| tab_switcher | * | TabSwitcher | Render | Pages | Wu-specific | - | tab_switcher.tab_switcher |
| tabular_data_preview | * | TabularDataPreviewPane | Render | Pages | Wu-specific | - | tabular_data_preview.tabular_data_preview_pane |
| tasks_ui | * | TasksModal | Render | Pages | Wu-specific | - | tasks_ui.tasks_modal |
| terminal_view | * | TerminalElement | Element | Organisms | Wu-specific | - | - |
| terminal_view | * | FailedToSpawnTerminal | Render | Molecules | Wu-specific | - | - |
| terminal_view | * | TerminalPanel | Render | Pages | Wu-specific | - | terminal_view.terminal_panel |
| terminal_view | * | TerminalView | Render | Organisms | Wu-specific | - | terminal_view.terminal_view |
| theme_selector | * | IconThemeSelector | Render | Pages | Autocomplete | - | theme_selector.icon_theme_selector |
| theme_selector | * | ThemeSelector | Render | Pages | Autocomplete | - | theme_selector.theme_selector |
| title_bar | * | ApplicationMenu | Render | Organisms | Menu | - | workspace.application_menu |
| title_bar | * | OnboardingBanner | Render | Molecules | Alert | - | workspace.onboarding_banner |
| title_bar | * | DraggedProjectTab | Render | Molecules | Wu-specific | - | workspace.dragged_project_tab |
| title_bar | * | TitleBar | Render | Templates | AppBar | - | workspace.title_bar |
| title_bar | * | UpdateVersion | Render | Molecules | Wu-specific | - | workspace.update_version |
| toolchain_selector | * | ActiveToolchain | Render | Atoms | Wu-specific | - | - |
| toolchain_selector | * | AddToolchainState | Render | Molecules | Wu-specific | - | - |
| toolchain_selector | * | State | RenderOnce | Molecules | Wu-specific | - | - |
| toolchain_selector | * | ToolchainSelector | Render | Pages | Wu-specific | - | toolchain_selector.toolchain_selector |
| ui | * | Avatar | RenderOnce | Atoms | Avatar | - | shared.avatar |
| ui | * | AvatarAudioStatusIndicator | RenderOnce | Atoms | Badge | - | shared.avatar |
| ui | * | AvatarAvailabilityIndicator | RenderOnce | Atoms | Badge | - | shared.avatar |
| ui | * | Banner | RenderOnce | Molecules | Alert | - | shared.banner |
| ui | * | Button | RenderOnce | Atoms | Button | - | shared.button |
| ui | * | ButtonLike | RenderOnce | Atoms | Button | - | shared.button |
| ui | * | ButtonLink | RenderOnce | Atoms | Link | - | shared.link |
| ui | * | CopyButton | RenderOnce | Atoms | IconButton | - | shared.icon_button |
| ui | * | IconButton | RenderOnce | Atoms | IconButton | - | shared.icon_button |
| ui | * | SplitButton | RenderOnce | Atoms | ButtonGroup | - | shared.split_button |
| ui | * | ToggleButtonGroup | RenderOnce | Atoms | ToggleButtonGroup | - | shared.toggle_button_group |
| ui | * | Callout | RenderOnce | Molecules | Alert | - | shared.callout |
| ui | * | Chip | RenderOnce | Atoms | Chip | - | shared.chip |
| ui | * | UpdateButton | RenderOnce | Organisms | Button | - | shared.collab |
| ui | * | ContextMenu | Render | Organisms | Menu | - | shared.context_menu |
| ui | * | Badge | RenderOnce | Atoms | Badge | CountBadge | shared.badge |
| ui | * | Table | RenderOnce | Organisms | Table | - | shared.data_table |
| ui | * | DiffStat | RenderOnce | Organisms | Wu-specific | - | shared.diff_stat |
| ui | * | Disclosure | RenderOnce | Molecules | Wu-specific | - | shared.disclosure |
| ui | * | Divider | RenderOnce | Atoms | Divider | - | shared.divider |
| ui | * | DropdownMenu | RenderOnce | Molecules | Menu | - | shared.dropdown_menu |
| ui | * | AvatarGroup | RenderOnce | Molecules | AvatarGroup | Facepile | shared.avatar_group |
| ui | * | GradientFade | RenderOnce | Atoms | Wu-specific | - | shared.gradient_fade |
| ui | molecules/group.rs | * | Layout | Molecules | Stack | - | shared.group |
| ui | * | AnyIcon | RenderOnce | Atoms | Icon | - | shared.icon |
| ui | * | Icon | RenderOnce | Atoms | Icon | - | shared.icon |
| ui | * | IconWithIndicator | RenderOnce | Atoms | Badge | - | shared.icon |
| ui | * | DecoratedIcon | RenderOnce | Atoms | Icon | - | shared.icon |
| ui | * | IconDecoration | RenderOnce | Atoms | Icon | - | shared.icon |
| ui | * | Vector | RenderOnce | Atoms | SvgIcon | - | shared.image |
| ui | * | IndentGuidesElement | Element | Organisms | Wu-specific | - | shared.indent_guides |
| ui | * | Indicator | RenderOnce | Atoms | Badge | - | shared.indicator |
| ui | * | KeyBinding | RenderOnce | Molecules | Wu-specific | - | shared.keybinding |
| ui | * | Key | RenderOnce | Molecules | Wu-specific | - | shared.key |
| ui | * | KeyIcon | RenderOnce | Molecules | Icon | - | shared.key |
| ui | * | KeybindingHint | RenderOnce | Molecules | Tooltip | - | shared.keybinding_hint |
| ui | * | HighlightedLabel | RenderOnce | Atoms | Typography | - | shared.typography |
| ui | * | Typography | RenderOnce | Atoms | Typography | Label | shared.typography |
| ui | * | LabelLike | RenderOnce | Atoms | Typography | - | shared.typography |
| ui | * | LoadingLabel | RenderOnce | Atoms | Wu-specific | - | shared.loading |
| ui | * | SpinnerLabel | RenderOnce | Atoms | Wu-specific | - | shared.loading |
| ui | * | List | RenderOnce | Organisms | List | - | shared.list |
| ui | * | ListBulletItem | RenderOnce | Molecules | ListItem | - | shared.list_items |
| ui | * | ListHeader | RenderOnce | Molecules | ListSubheader | - | shared.list_header |
| ui | * | ListItem | RenderOnce | Molecules | ListItem | - | shared.list_items |
| ui | * | ListSeparator | RenderOnce | Molecules | Divider | - | shared.divider_item |
| ui | * | ListSubHeader | RenderOnce | Molecules | ListSubheader | - | shared.list_header |
| ui | * | Modal | RenderOnce | Organisms | Dialog | - | shared.modal |
| ui | * | ModalHeader | RenderOnce | Organisms | DialogTitle | - | shared.modal_header |
| ui | * | ModalRow | RenderOnce | Organisms | DialogContent | - | shared.modal_row |
| ui | * | ModalFooter | RenderOnce | Organisms | DialogActions | - | shared.modal_footer |
| ui | * | Section | RenderOnce | Organisms | Box | - | shared.section |
| ui | * | SectionHeader | RenderOnce | Organisms | Wu-specific | - | shared.section |
| ui | * | Navigable | RenderOnce | Molecules | Wu-specific | - | shared.navigable |
| ui | * | AlertModal | RenderOnce | Organisms | Dialog | - | shared.alert_modal |
| ui | * | AnnouncementToast | RenderOnce | Organisms | Snackbar | - | shared.announcement_toast |
| ui | * | Popover | RenderOnce | Molecules | Popover | - | shared.popover |
| ui | * | PopoverMenu | Element | Organisms | Menu | - | shared.popover_menu |
| ui | * | CircularProgress | RenderOnce | Atoms | CircularProgress | - | shared.circular_progress |
| ui | * | ProgressBar | RenderOnce | Atoms | LinearProgress | - | shared.progress |
| ui | * | ProjectEmptyState | RenderOnce | Organisms | Wu-specific | - | shared.project_empty_state |
| ui | * | RightClickMenu | Element | Organisms | Menu | - | shared.right_click_menu |
| ui | organisms/scrollbar.rs | * | * | Organisms | Wu-specific | - | shared.scrollbar |
| ui | molecules/stack.rs | * | Layout | Molecules | Stack | - | shared.stack |
| ui | * | StickyItemsElement | Element | Organisms | Wu-specific | - | shared.sticky_items_element |
| ui | * | Tab | RenderOnce | Atoms | Tab | - | shared.tab |
| ui | * | Tabs | RenderOnce | Molecules | Tabs | TabBar | shared.tabs |
| ui | * | Checkbox | RenderOnce | Atoms | Checkbox | - | shared.checkbox |
| ui | * | Switch | RenderOnce | Atoms | Switch | - | shared.switch |
| ui | * | SwitchField | RenderOnce | Molecules | FormControlLabel | - | shared.switch_field |
| ui | * | Title | RenderOnce | Atoms | Typography | - | shared.typography |
| ui | * | Tooltip | Render | Atoms | Tooltip | - | shared.tooltip |
| ui | * | LinkPreview | Render | Atoms | Popover | - | shared.link_preview |
| ui | * | TreeViewItem | RenderOnce | Molecules | TreeItem | - | shared.tree_view_item |
| ui | * | Headline | RenderOnce | Atoms | Typography | - | shared.typography |
| ui | * | WithRemSize | Element | Molecules | Wu-specific | - | shared.with_rem_size |
| ui_input | * | InputField | Render | Molecules | TextField | - | shared.input_field |
| ui_prompt | * | ZedPromptRenderer | Render | Organisms | Wu-specific | - | shared.zed_prompt_renderer |
| web | * | WorkingSpinner | React | Atoms | CircularProgress | - | - |
| web | * | Chat | React | Organisms | Wu-specific | - | - |
| web | * | AgentWindow | React | Organisms | Wu-specific | - | - |
| web | * | Faq | React | Organisms | Accordion | - | web.faq |
| web | * | FluidBackground | React | Organisms | Wu-specific | - | - |
| web | * | Footer | React | Organisms | Wu-specific | - | - |
| web | * | LanguageSwitch | React | Molecules | Wu-specific | - | - |
| web | * | Header | React | Organisms | AppBar | - | - |
| web | * | HeroBackground | React | Organisms | Wu-specific | - | - |
| web | * | InkBackground | React | Organisms | Wu-specific | - | - |
| web | * | InstallCommand | React | Molecules | Wu-specific | - | - |
| web | * | MemoryChart | React | Organisms | Wu-specific | - | - |
| web | * | RichText | React | Organisms | Typography | - | - |
| web | src/components/Section.tsx | * | React | Templates | Wu-specific | - | - |
| web | * | Icon | React | Atoms | Icon | - | - |
| web | * | ModelChip | React | Molecules | Chip | - | - |
| web | * | ImageIcon | React | Atoms | SvgIcon | - | - |
| web | * | IconButton | React | Atoms | IconButton | - | - |
| web | * | Highlighted | React | Atoms | Wu-specific | - | - |
| web | * | InlineMarkdown | React | Molecules | Wu-specific | - | - |
| web | * | CodeBlock | React | Molecules | Wu-specific | - | - |
| web | * | AssistantText | React | Molecules | Wu-specific | - | - |
| web | * | Editor | React | Organisms | Wu-specific | - | - |
| web | * | TreeGutter | React | Molecules | Wu-specific | - | - |
| web | * | StepRow | React | Molecules | Wu-specific | - | - |
| web | * | HoverStrip | React | Molecules | Wu-specific | - | - |
| web | * | UsageRing | React | Atoms | CircularProgress | - | - |
| web | * | ChatView | React | Organisms | Wu-specific | - | web.chat_view |
| web | * | DiffStat | React | Molecules | Wu-specific | - | - |
| web | * | DiffCell | React | Molecules | Wu-specific | - | - |
| web | * | DiffView | React | Organisms | Wu-specific | - | - |
| web | * | WuWindow | React | Organisms | Wu-specific | - | - |
| web | * | WuWindowFrame | React | Templates | Wu-specific | - | web.wu_window_frame |
| web | src/components/icons.tsx | * | React | Atoms | SvgIcon | - | - |
| web | * | List | React | Organisms | List | - | - |
| web | * | Docs | React | Pages | Wu-specific | - | web.home |
| web | * | Home | React | Pages | Wu-specific | - | web.home |
| web | * | NotFound | React | Pages | Wu-specific | - | web.home |
| web | * | Support | React | Pages | Wu-specific | - | web.home |
| workspace | * | ActiveFileName | Render | Atoms | Wu-specific | - | - |
| workspace | * | DraggedActivityBarEntry | Render | Molecules | Wu-specific | - | - |
| workspace | * | ActivityBar | Render | Organisms | Wu-specific | - | - |
| workspace | * | Dock | Render | Templates | Drawer | - | workspace.dock |
| workspace | * | PanelButtons | Render | Molecules | ButtonGroup | - | - |
| workspace | * | InvalidItemView | Render | Molecules | Wu-specific | - | - |
| workspace | * | ModalLayer | Render | Templates | Wu-specific | - | - |
| workspace | * | MultiWorkspace | Render | Pages | Wu-specific | - | workspace.multi_workspace |
| workspace | * | LanguageServerPrompt | Render | Organisms | Wu-specific | - | - |
| workspace | * | MessageNotification | Render | Molecules | Snackbar | - | - |
| workspace | * | Pane | Render | Templates | Wu-specific | - | workspace.pane |
| workspace | * | DraggedTab | Render | Molecules | Wu-specific | - | - |
| workspace | * | PaneAxisElement | Element | Templates | Wu-specific | - | - |
| workspace | * | SecurityModal | Render | Organisms | Wu-specific | - | - |
| workspace | * | StatusBar | Render | Organisms | Wu-specific | - | - |
| workspace | * | ThemePreview | Render | Molecules | Wu-specific | - | - |
| workspace | * | ToastLayer | Render | Templates | Wu-specific | - | - |
| workspace | * | Toolbar | Render | Organisms | Toolbar | - | workspace.toolbar |
| workspace | * | SectionHeader | RenderOnce | Molecules | Wu-specific | - | - |
| workspace | * | SectionButton | RenderOnce | Atoms | Wu-specific | - | - |
| workspace | * | WelcomePage | Render | Pages | Wu-specific | - | workspace.welcome_page |
| workspace | * | DraggedDock | Render | Molecules | Wu-specific | - | - |
| workspace | * | Workspace | Render | Pages | Wu-specific | - | workspace.workspace |
| wu_shell | * | AboutWindow | Render | Pages | Wu-specific | - | workspace.about_window |
| wu_shell | * | InstallingZedModal | Render | Organisms | Wu-specific | - | - |
| wu_shell | * | OpenUrlModal | Render | Organisms | Wu-specific | - | - |
| wu_shell | * | QuickActionBar | Render | Organisms | Toolbar | - | - |
| wu_shell | * | QuickActionBarButton | RenderOnce | Atoms | IconButton | - | - |
<!-- ui-rules:end -->

Refresh the embedded index from the repository root after moving components. Use a disposable Python environment with `tree-sitter==0.27.0` (use `tree-sitter==0.25.2` on Python 3.10), `tree-sitter-rust==0.24.2` and `tree-sitter-typescript==0.23.2`, then run `python3 docs/scan_ui.py`. The scanner indexes explicit GPUI Render, RenderOnce and Element implementations, shared layout functions, typed render helpers and named TSX components. It excludes test and example paths. Macro-generated UI, inline compositions and runtime states may be absent. Review visual examples separately when implementations change.

### n8n workflows

The n8n-layout [shell](../components/pages/ai_workflow/src/panel/n8n.rs) follows the [approved prototype](specs/2026-12-16-n8n-workflow.html) with Wu `ui` and `theme` tokens and never n8n colors or fonts. Conventions that are not in the prototype or the [design](specs/2026-12-16-n8n-workflow-design.md):

- A blocked node and its downstream wires draw with the warning color and a dashed border. Output ports carry labels: IF true and false, Split in Batches done and loop, Switch by number. A disabled node carries a muted Disabled label. The import badge names the reason a Split in Batches loop is blocked.
- The node details view edits only values a single-line editor holds exactly: short single-line strings, numbers and booleans. Longer text, multi-line text, objects, arrays and null show read-only with a note so nothing truncated is written back. Settings are read-only on an unresolved node.
- The credential form is generated from the credential type and masks secret fields. The credential selector lists linked credentials beside stored ones ("Claude Code · API key", "Codex · API key", "opencode · provider"). One without an API key is disabled and says so. One the profile has not allowed yet shows an Allow Wu to read it button.
- The executions view shows an explicit empty state when step data is unavailable.

## Visual evidence

Install Python Playwright with `python3 -m pip install playwright` and install Google Chrome. Run `./script/verify ui --base "$BASE"` for targeted checks plus browser and native evidence. Chrome checks the offline gallery and live tokens over loopback HTTP at 375 and 1280 px.

On macOS with Metal, obtain the eight reviewed PNGs from the maintainer for the approved revision of the [native runner](../crates/wu/src/visual_test_runner.rs). Place them under the ignored `crates/wu/test_fixtures/visual_tests/` directory. Record the revision, reviewer, macOS version, display scale and fonts. Match that environment before comparing. Review screenshots and diffs in `target/visual_tests/` manually. Only replace a fixture after explicit human approval of that change. Missing fixtures and unsupported hosts block native evidence.

Record which changed states the runner covers and demonstrate uncovered states in Wu. Report keyboard navigation, failure handling and cancellation separately, including reasons for any omissions.

## Tokens

Storybook embeds the displayed colors from [Wu themes](../assets/themes/wu/wu.json), spacing and text sizes. Run `python3 docs/scan_ui.py` after changing these sources. Over HTTP, Storybook loads all three sources together and labels the saved values if any load fails.

| Need | Use |
| --- | --- |
| Foreground | [Color](../components/styles/color.rs) provides Default for content, Muted for supporting text and Accent for emphasis. Use semantic status colors for feedback. |
| Surface | Resolve backgrounds and borders through the active [theme](../components/theme). Check contrast in light and dark themes. |
| Spacing | [DynamicSpacing](../components/styles/spacing.rs) follows density. Base8 maps to 4, 8 and 10 px for compact, default and comfortable density respectively at 100% scale. |
| Depth | Match surrounding [elevation](../components/styles/elevation.rs) for panels and overlays. |

## Typography

Use [StyledTypography](../components/styles/typography.rs) with `font_ui(cx)` for controls and `font_buffer(cx)` for code. Prefer `text_ui(cx)` for body text, `text_ui_sm(cx)` for metadata and `text_ui_lg(cx)` for emphasis. Check truncation with enlarged UI text.

## Component patterns

Import controls from [ui](../components/ui.rs) or its [prelude](../components/prelude.rs). Use `Typography::new(title)` for a text label and `Badge::new(count)` for a count. Compose overlapping elements with `AvatarGroup::new(faces)` and navigation with `Tabs::new(id)`. Search Storybook by current or former name.

Browse the [atoms](../components/atoms.rs), [molecules](../components/molecules.rs) and [organisms](../components/organisms.rs). Compose existing controls and preserve their focus, keyboard and disabled behavior. Use stable element IDs for interactive rows. Follow the [icon guidelines](../crates/icons/README.md) for new glyphs.

See the [action row example](design.mdx) for a concrete composition and interaction checks.
