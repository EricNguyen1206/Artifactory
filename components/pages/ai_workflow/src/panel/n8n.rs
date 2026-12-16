use std::collections::{BTreeMap, HashMap};

use editor::{Editor, EditorEvent};
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, IntoElement,
    KeyBinding, KeyContext, ParentElement, Render, SharedString, Styled, Subscription, Window,
    actions, div, prelude::*, px,
};
use ui::{Button, ButtonStyle, LabelSize, Typography, prelude::*};
use uuid::Uuid;
use workflow_core::validation::CredentialType;
use workflow_core::{Catalog, Item, Node};

use crate::{RunWorkflow, TogglePalette};

actions!(
    ai_workflow_shell,
    [
        /// Move the palette highlight up.
        MoveUp,
        /// Move the palette highlight down.
        MoveDown,
        /// Add the highlighted palette node.
        Confirm,
        /// Close the palette, or clear the node selection.
        Dismiss,
        /// Select the next node on the canvas.
        CycleNode,
        /// Fit the graph in the canvas.
        FitView,
        /// Stop the active run.
        StopRun,
        /// Open the canvas workspace item.
        OpenCanvas,
        /// Show or hide the list of workflows in this workspace.
        ToggleSwitcher,
    ]
);

mod ndv;
mod transfer;
pub use ndv::*;
use ndv::{
    CELL_LIMIT, ITEM_WINDOW, NodeEditors, credential_form_rows, item_json_blocks, item_table,
    item_window,
};
pub use transfer::{TransferMode, TransferOutcome};

const SHELL_CONTEXT: &str = "AiWorkflowShell";

pub fn bind_keys(cx: &mut App) {
    let run_key = if cfg!(target_os = "macos") {
        "cmd-enter"
    } else {
        "ctrl-enter"
    };
    let idle = Some("AiWorkflowShell && !palette_open && !Editor");
    let palette = Some("AiWorkflowShell && palette_open");
    let switcher = Some("AiWorkflowShell && switcher_open");
    cx.bind_keys([
        KeyBinding::new("a", TogglePalette, idle),
        KeyBinding::new("w", ToggleSwitcher, idle),
        KeyBinding::new("s", StopRun, idle),
        KeyBinding::new("home", FitView, idle),
        KeyBinding::new("tab", CycleNode, idle),
        KeyBinding::new("escape", Dismiss, Some("AiWorkflowShell && !Editor")),
        KeyBinding::new("escape", Dismiss, palette),
        KeyBinding::new(run_key, RunWorkflow, Some("AiWorkflowShell")),
        KeyBinding::new("up", MoveUp, palette),
        KeyBinding::new("down", MoveDown, palette),
        KeyBinding::new("enter", Confirm, palette),
        KeyBinding::new("escape", Dismiss, switcher),
        KeyBinding::new("up", MoveUp, switcher),
        KeyBinding::new("down", MoveDown, switcher),
        KeyBinding::new("enter", Confirm, switcher),
    ]);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Editor,
    Executions,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NdvTab {
    Parameters,
    Input,
    Output,
    Settings,
}

impl NdvTab {
    const ALL: [(Self, &'static str); 4] = [
        (Self::Parameters, "Parameters"),
        (Self::Input, "Input"),
        (Self::Output, "Output"),
        (Self::Settings, "Settings"),
    ];
}

#[derive(Clone, Debug, PartialEq)]
pub enum ShellEvent {
    AddNode(String),
    FitView,
    /// A node was edited in the detail panel. The panel owns persistence.
    NodeChanged(Box<Node>),
    /// The detail panel was closed; the owner flushes pending edits.
    Deselected,
    /// The user picked a workflow in the switcher. The owner flushes edits before opening it.
    OpenWorkflow(Uuid),
    ImportConfirmed(Vec<u8>),
    UpgradePreviewRequested,
    UpgradeConfirmed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Category {
    Triggers,
    Core,
    WuNodes,
    Community,
    AiMedia,
}

impl Category {
    fn label(self) -> &'static str {
        match self {
            Self::Triggers => "Triggers",
            Self::Core => "Core",
            Self::WuNodes => "Wu nodes",
            Self::Community => "Community",
            Self::AiMedia => "AI / Media",
        }
    }

    fn of(node_type: &str) -> Self {
        match node_type.strip_prefix("n8n-nodes-base.") {
            Some(base) if base.ends_with("Trigger") || base == "webhook" => Self::Triggers,
            Some(_) => Self::Core,
            None if node_type.contains('.') || node_type.starts_with('@') => Self::Community,
            None if matches!(node_type, "comfyui" | "render" | "voiceover" | "music") => {
                Self::AiMedia
            }
            None => Self::WuNodes,
        }
    }
}

#[derive(Clone, Debug)]
struct PaletteEntry {
    node_type: String,
    display_name: String,
    category: Category,
}

impl PaletteEntry {
    fn new(node_type: &str) -> Self {
        let base = node_type.rsplit('.').next().unwrap_or(node_type);
        let mut display_name = String::new();
        let mut word_start = true;
        for character in base.chars() {
            if character == '_' || character == '-' {
                display_name.push(' ');
                word_start = true;
            } else if word_start {
                display_name.extend(character.to_uppercase());
                word_start = false;
            } else {
                if character.is_uppercase() {
                    display_name.push(' ');
                }
                display_name.push(character);
            }
        }
        Self {
            node_type: node_type.into(),
            display_name,
            category: Category::of(node_type),
        }
    }
}

pub struct WorkflowShell {
    pub tab: Tab,
    pub palette_open: bool,
    pub palette_query: String,
    pub selected: Option<String>,
    pub ndv_tab: NdvTab,
    pub item_view: ItemView,
    pub expanded_run: Option<Uuid>,
    palette_highlight: usize,
    switcher_open: bool,
    switcher_highlight: usize,
    workflow_list: Vec<(Uuid, String)>,
    entries: Vec<PaletteEntry>,
    nodes: Vec<String>,
    catalog: Catalog,
    supplied_models: Vec<Node>,
    models: BTreeMap<String, Node>,
    runs: Vec<RunRecord>,
    node_outputs: HashMap<String, Vec<Item>>,
    credentials: Vec<CredentialChoice>,
    credential_types: Vec<CredentialType>,
    edit_error: Option<SharedString>,
    transfer: Option<transfer::Transfer>,
    sync_transfer_text: bool,
    current: Option<(std::path::PathBuf, workflow_core::GraphV2)>,
    report: Option<crate::graph::ImportReport>,
    palette_editor: Option<Entity<Editor>>,
    focus_palette: bool,
    node_editors: Option<NodeEditors>,
    _subscriptions: Vec<Subscription>,
    focus_handle: FocusHandle,
}

impl EventEmitter<ShellEvent> for WorkflowShell {}

impl Focusable for WorkflowShell {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl WorkflowShell {
    pub fn new(catalog: &Catalog, cx: &mut Context<Self>) -> Self {
        Self {
            tab: Tab::Editor,
            palette_open: false,
            palette_query: String::new(),
            selected: None,
            ndv_tab: NdvTab::Parameters,
            item_view: ItemView::Json,
            expanded_run: None,
            palette_highlight: 0,
            switcher_open: false,
            switcher_highlight: 0,
            workflow_list: Vec::new(),
            entries: Self::palette_entries(catalog),
            nodes: Vec::new(),
            catalog: catalog.clone(),
            supplied_models: Vec::new(),
            models: BTreeMap::new(),
            runs: Vec::new(),
            node_outputs: HashMap::new(),
            credentials: Vec::new(),
            credential_types: Vec::new(),
            edit_error: None,
            transfer: None,
            sync_transfer_text: false,
            current: None,
            report: None,
            palette_editor: None,
            focus_palette: false,
            node_editors: None,
            _subscriptions: Vec::new(),
            focus_handle: cx.focus_handle(),
        }
    }

    fn palette_entries(catalog: &Catalog) -> Vec<PaletteEntry> {
        let mut entries: Vec<PaletteEntry> = catalog
            .node_schemas()
            .map(|schema| PaletteEntry::new(&schema.node_type))
            .collect();
        entries.sort_by(|left, right| {
            (left.category, &left.node_type).cmp(&(right.category, &right.node_type))
        });
        entries
    }

    /// Replaces the catalog behind the palette and the detail panel, for example once the
    /// profile's installed community nodes are known.
    pub fn set_catalog(&mut self, catalog: &Catalog, cx: &mut Context<Self>) {
        self.entries = Self::palette_entries(catalog);
        self.catalog = catalog.clone();
        self.palette_highlight = 0;
        cx.notify();
    }

    pub fn set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.tab = tab;
        cx.notify();
    }

    pub fn toggle_executions(&mut self, cx: &mut Context<Self>) {
        let tab = match self.tab {
            Tab::Editor => Tab::Executions,
            Tab::Executions => Tab::Editor,
        };
        self.set_tab(tab, cx);
    }

    pub fn open_palette(&mut self, cx: &mut Context<Self>) {
        self.palette_open = true;
        self.focus_palette = true;
        self.palette_query.clear();
        self.palette_highlight = 0;
        cx.notify();
    }

    pub fn close_palette(&mut self, cx: &mut Context<Self>) {
        self.palette_open = false;
        self.palette_query.clear();
        cx.notify();
    }

    pub fn toggle_palette(&mut self, cx: &mut Context<Self>) {
        if self.palette_open {
            self.close_palette(cx);
        } else {
            self.open_palette(cx);
        }
    }

    pub fn set_palette_query(&mut self, query: &str, cx: &mut Context<Self>) {
        self.palette_query = query.into();
        self.palette_highlight = 0;
        cx.notify();
    }

    pub fn palette_matches(&self) -> Vec<String> {
        self.matching_entries()
            .map(|entry| entry.node_type.clone())
            .collect()
    }

    fn matching_entries(&self) -> impl Iterator<Item = &PaletteEntry> {
        let query = self.palette_query.trim().to_lowercase();
        self.entries.iter().filter(move |entry| {
            entry.node_type.to_lowercase().contains(&query)
                || entry.display_name.to_lowercase().contains(&query)
        })
    }

    pub fn palette_highlight(&self) -> usize {
        self.palette_highlight
    }

    pub fn set_workflow_list(&mut self, list: Vec<(Uuid, String)>, cx: &mut Context<Self>) {
        self.workflow_list = list;
        self.switcher_highlight = 0;
        cx.notify();
    }

    pub fn workflow_list(&self) -> &[(Uuid, String)] {
        &self.workflow_list
    }

    pub fn toggle_switcher(&mut self, cx: &mut Context<Self>) {
        self.switcher_open = !self.switcher_open;
        self.switcher_highlight = 0;
        cx.notify();
    }

    pub fn switcher_is_open(&self) -> bool {
        self.switcher_open
    }

    pub fn confirm_switcher(&mut self, cx: &mut Context<Self>) {
        let Some((id, _)) = self.workflow_list.get(self.switcher_highlight) else {
            return;
        };
        let id = *id;
        self.pick_workflow(id, cx);
    }

    pub fn pick_workflow(&mut self, id: Uuid, cx: &mut Context<Self>) {
        self.switcher_open = false;
        cx.emit(ShellEvent::OpenWorkflow(id));
        cx.notify();
    }

    fn move_highlight(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.switcher_open {
            let count = self.workflow_list.len();
            if count > 0 {
                self.switcher_highlight = if forward {
                    (self.switcher_highlight + 1) % count
                } else {
                    (self.switcher_highlight + count - 1) % count
                };
                cx.notify();
            }
            return;
        }
        let count = self.matching_entries().count();
        if count == 0 {
            return;
        }
        self.palette_highlight = if forward {
            (self.palette_highlight + 1) % count
        } else {
            (self.palette_highlight + count - 1) % count
        };
        cx.notify();
    }

    fn confirm_palette(&mut self, cx: &mut Context<Self>) {
        if self.switcher_open {
            self.confirm_switcher(cx);
            return;
        }
        let Some(entry) = self.matching_entries().nth(self.palette_highlight) else {
            return;
        };
        let node_type = entry.node_type.clone();
        self.close_palette(cx);
        cx.emit(ShellEvent::AddNode(node_type));
    }

    pub fn select(&mut self, node_id: String, cx: &mut Context<Self>) {
        self.selected = Some(node_id);
        self.ndv_tab = NdvTab::Parameters;
        self.node_editors = None;
        self.edit_error = None;
        cx.notify();
    }

    pub fn deselect(&mut self, cx: &mut Context<Self>) {
        self.selected = None;
        self.node_editors = None;
        self.edit_error = None;
        cx.emit(ShellEvent::Deselected);
        cx.notify();
    }

    pub fn set_ndv_tab(&mut self, ndv_tab: NdvTab, cx: &mut Context<Self>) {
        self.ndv_tab = ndv_tab;
        cx.notify();
    }

    pub fn set_nodes(&mut self, nodes: Vec<String>, cx: &mut Context<Self>) {
        if self.nodes != nodes {
            if self
                .selected
                .as_ref()
                .is_some_and(|selected| !nodes.contains(selected))
            {
                self.selected = None;
            }
            self.nodes = nodes;
            cx.notify();
        }
    }

    pub fn cycle_node(&mut self, cx: &mut Context<Self>) {
        let next = match self
            .selected
            .as_ref()
            .and_then(|selected| self.nodes.iter().position(|node| node == selected))
        {
            Some(index) => self.nodes.get((index + 1) % self.nodes.len()),
            None => self.nodes.first(),
        };
        if let Some(next) = next.cloned() {
            self.select(next, cx);
        }
    }

    /// Escape closes the palette first, then clears the selection.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        if self.switcher_open {
            self.toggle_switcher(cx);
        } else if self.palette_open {
            self.close_palette(cx);
        } else {
            self.deselect(cx);
        }
    }

    fn single_line_editor(
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<Editor> {
        cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_text(text.to_string(), window, cx);
            editor
        })
    }

    /// Editors need a window, so they are created from render rather than in `new`.
    fn ensure_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette_open {
            let editor = match self.palette_editor.clone() {
                Some(editor) => editor,
                None => {
                    let editor = Self::single_line_editor("", window, cx);
                    editor.update(cx, |editor, cx| {
                        editor.set_placeholder_text("Search nodes", window, cx)
                    });
                    let subscription =
                        cx.subscribe(&editor, |shell, editor, event: &EditorEvent, cx| {
                            if matches!(event, EditorEvent::BufferEdited) {
                                let text = editor.read(cx).text(cx);
                                if text != shell.palette_query {
                                    shell.palette_query = text;
                                    shell.palette_highlight = 0;
                                    cx.notify();
                                }
                            }
                        });
                    self._subscriptions.push(subscription);
                    self.palette_editor = Some(editor.clone());
                    editor
                }
            };
            if editor.read(cx).text(cx) != self.palette_query {
                let query = self.palette_query.clone();
                editor.update(cx, |editor, cx| editor.set_text(query, window, cx));
            }
            if std::mem::take(&mut self.focus_palette) {
                window.focus(&editor.focus_handle(cx), cx);
            }
        }

        self.ensure_node_editors(window, cx);
        self.ensure_transfer_editor(window, cx);
    }

    fn key_context(&self) -> KeyContext {
        let mut context = KeyContext::new_with_defaults();
        context.add(SHELL_CONTEXT);
        if self.palette_open {
            context.add("palette_open");
        }
        if self.switcher_open {
            context.add("switcher_open");
        }
        context
    }
}

impl Render for WorkflowShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_editors(window, cx);
        render_shell(self, window, cx)
    }
}

pub fn render_shell(
    shell: &WorkflowShell,
    window: &mut Window,
    cx: &mut Context<WorkflowShell>,
) -> impl IntoElement {
    let colors = cx.theme().colors();
    let focused = shell.focus_handle.contains_focused(window, cx);
    v_flex()
        .key_context(shell.key_context())
        .track_focus(&shell.focus_handle)
        .size_full()
        .bg(colors.panel_background)
        .border_1()
        .border_color(if focused {
            colors.border_focused
        } else {
            colors.border
        })
        .on_action(cx.listener(|shell, _: &TogglePalette, window, cx| {
            window.focus(&shell.focus_handle, cx);
            shell.toggle_palette(cx);
        }))
        .on_action(cx.listener(|shell, _: &ToggleSwitcher, window, cx| {
            window.focus(&shell.focus_handle, cx);
            shell.toggle_switcher(cx);
        }))
        .on_action(cx.listener(|shell, _: &MoveUp, _, cx| shell.move_highlight(false, cx)))
        .on_action(cx.listener(|shell, _: &MoveDown, _, cx| shell.move_highlight(true, cx)))
        .on_action(cx.listener(|shell, _: &Confirm, _, cx| shell.confirm_palette(cx)))
        .on_action(cx.listener(|shell, _: &Dismiss, _, cx| shell.dismiss(cx)))
        .on_action(cx.listener(|shell, _: &CycleNode, _, cx| shell.cycle_node(cx)))
        .on_action(cx.listener(|_, _: &FitView, _, cx| cx.emit(ShellEvent::FitView)))
        .child(render_top_bar(shell, cx))
        .child(
            h_flex()
                .flex_1()
                .min_h_0()
                .when(shell.palette_open, |this| {
                    this.child(render_palette(shell, cx))
                })
                .when(shell.switcher_open, |this| {
                    this.child(render_switcher(shell, cx))
                })
                .child(match shell.tab {
                    Tab::Editor => render_canvas_slot(shell, cx),
                    Tab::Executions => render_executions(shell, cx),
                })
                .when(shell.selected.is_some(), |this| {
                    this.child(render_ndv(shell, cx))
                })
                .children(transfer::render_transfer(shell, cx)),
        )
}

fn render_top_bar(shell: &WorkflowShell, cx: &mut Context<WorkflowShell>) -> impl IntoElement {
    let border = cx.theme().colors().border;
    let tab_button = |id: &'static str, label: &'static str, tab: Tab| {
        Button::new(id, label)
            .style(if shell.tab == tab {
                ButtonStyle::Filled
            } else {
                ButtonStyle::Subtle
            })
            .on_click(cx.listener(move |shell, _, _, cx| shell.set_tab(tab, cx)))
    };
    h_flex()
        .w_full()
        .px_2()
        .py_1p5()
        .gap_2()
        .items_center()
        .border_b_1()
        .border_color(border)
        .child(
            Button::new(
                "shell-switcher",
                shell
                    .current
                    .as_ref()
                    .map_or_else(|| "Workflow".to_owned(), |(_, graph)| graph.name.clone()),
            )
            .on_click(cx.listener(|shell, _, _, cx| shell.toggle_switcher(cx))),
        )
        .child(
            Button::new("shell-run", "Test workflow")
                .style(ButtonStyle::Filled)
                .on_click(|_, window, cx| window.dispatch_action(Box::new(RunWorkflow), cx)),
        )
        .child(
            Button::new("shell-stop", "Stop")
                .on_click(|_, window, cx| window.dispatch_action(Box::new(StopRun), cx)),
        )
        .child(
            Button::new("shell-import", "Import").on_click(
                cx.listener(|shell, _, _, cx| shell.open_transfer(TransferMode::Import, cx)),
            ),
        )
        .child(
            Button::new("shell-export", "Export").on_click(
                cx.listener(|shell, _, _, cx| shell.open_transfer(TransferMode::Export, cx)),
            ),
        )
        .child(Button::new("shell-upgrade", "Upgrade").on_click(
            cx.listener(|shell, _, _, cx| shell.open_transfer(TransferMode::Upgrade, cx)),
        ))
        .child(tab_button("shell-tab-editor", "Editor", Tab::Editor))
        .child(tab_button(
            "shell-tab-executions",
            "Executions",
            Tab::Executions,
        ))
        .children(
            shell
                .report
                .as_ref()
                .and_then(transfer::report_badge)
                .map(|badge| {
                    Typography::new(badge)
                        .size(LabelSize::XSmall)
                        .color(Color::Warning)
                }),
        )
        .child(
            Typography::new("Run is manual: payload supplied at launch")
                .size(LabelSize::XSmall)
                .color(Color::Muted),
        )
}

fn render_switcher(shell: &WorkflowShell, cx: &mut Context<WorkflowShell>) -> impl IntoElement {
    let colors = cx.theme().colors();
    v_flex()
        .w(px(220.0))
        .h_full()
        .p_2()
        .gap_1()
        .border_r_1()
        .border_color(colors.border)
        .child(Typography::new("Workflows").size(LabelSize::Small))
        .children(
            shell
                .workflow_list
                .iter()
                .enumerate()
                .map(|(index, (id, name))| {
                    let id = *id;
                    div()
                        .id(("switcher-entry", index))
                        .px_2()
                        .py_1()
                        .cursor_pointer()
                        .when(index == shell.switcher_highlight, |this| {
                            this.bg(colors.element_selected)
                        })
                        .hover(|style| style.bg(colors.element_hover))
                        .on_click(cx.listener(move |shell, _, _, cx| shell.pick_workflow(id, cx)))
                        .child(Typography::new(name.clone()).size(LabelSize::Small))
                }),
        )
        .when(shell.workflow_list.is_empty(), |this| {
            this.child(
                Typography::new("No workflows in this workspace.")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
        })
}

fn render_palette(shell: &WorkflowShell, cx: &mut Context<WorkflowShell>) -> impl IntoElement {
    let colors = cx.theme().colors();
    let matches: Vec<&PaletteEntry> = shell.matching_entries().collect();
    v_flex()
        .w(px(220.0))
        .h_full()
        .p_2()
        .gap_1()
        .border_r_1()
        .border_color(colors.border)
        .child(Typography::new("Add node").size(LabelSize::Small))
        .when_some(shell.palette_editor.clone(), |this, editor| {
            this.child(
                div()
                    .h(px(30.0))
                    .px_2()
                    .border_1()
                    .border_color(colors.border_focused)
                    .child(editor),
            )
        })
        .children(matches.iter().enumerate().map(|(index, entry)| {
            let node_type = entry.node_type.clone();
            let starts_group = index == 0 || matches[index - 1].category != entry.category;
            v_flex()
                .when(starts_group, |this| {
                    this.child(
                        Typography::new(entry.category.label())
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                })
                .child(
                    div()
                        .id(("palette-entry", index))
                        .px_2()
                        .py_1()
                        .cursor_pointer()
                        .when(index == shell.palette_highlight, |this| {
                            this.bg(colors.element_selected)
                        })
                        .hover(|style| style.bg(colors.element_hover))
                        .on_click(cx.listener(move |shell, _, _, cx| {
                            shell.close_palette(cx);
                            cx.emit(ShellEvent::AddNode(node_type.clone()));
                        }))
                        .child(Typography::new(entry.display_name.clone()).size(LabelSize::Small)),
                )
        }))
        .when(matches.is_empty(), |this| {
            this.child(
                Typography::new("No nodes match.")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
        })
}

fn render_canvas_slot(shell: &WorkflowShell, cx: &mut Context<WorkflowShell>) -> AnyElement {
    v_flex()
        .flex_1()
        .h_full()
        .p_2()
        .gap_2()
        .child(Typography::new("Canvas").size(LabelSize::Small))
        .child(
            Typography::new("The graph canvas opens as a workspace item.")
                .size(LabelSize::XSmall)
                .color(Color::Muted),
        )
        .child(
            Button::new("shell-open-canvas", "Open canvas")
                .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenCanvas), cx)),
        )
        .children(shell.nodes.iter().enumerate().map(|(index, node_id)| {
            let node = node_id.clone();
            Button::new(("shell-node", index), node_id.clone())
                .style(if shell.selected.as_ref() == Some(node_id) {
                    ButtonStyle::Filled
                } else {
                    ButtonStyle::Subtle
                })
                .on_click(cx.listener(move |shell, _, _, cx| shell.select(node.clone(), cx)))
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeMap;
    use std::sync::Arc;

    fn package(api_version: u32) -> extension_host::WorkflowContribution {
        extension_host::WorkflowContribution {
            api_version,
            version: "1.0.0".into(),
            digest: "0".repeat(64),
            entry: "workflow.json".into(),
            capabilities: Vec::new(),
            configuration: Arc::new(extension_host::WorkflowConfiguration {
                panel: String::new(),
                commands: BTreeMap::new(),
                palette: Vec::new(),
                templates: Vec::new(),
            }),
        }
    }

    pub(crate) fn init_shell(cx: &mut gpui::TestAppContext) -> gpui::Entity<WorkflowShell> {
        cx.update(|cx| {
            let settings = settings::SettingsStore::test(cx);
            cx.set_global(settings);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
        let catalog = test_catalog();
        cx.update(|cx| cx.new(|cx| WorkflowShell::new(&catalog, cx)))
    }

    fn test_catalog() -> Catalog {
        workflow_runtime::worker::runtime_catalog().expect("catalog")
    }

    #[gpui::test]
    async fn shell_switches_tabs_and_filters_palette(cx: &mut gpui::TestAppContext) {
        let shell = init_shell(cx);
        shell.update(cx, |shell, cx| {
            shell.set_tab(Tab::Executions, cx);
            assert_eq!(shell.tab, Tab::Executions);
            shell.open_palette(cx);
            shell.set_palette_query("http", cx);
            assert!(
                shell
                    .palette_matches()
                    .iter()
                    .all(|node| node.contains("http"))
            );
            assert!(!shell.palette_matches().is_empty());
            shell.select("n1".into(), cx);
            shell.set_ndv_tab(NdvTab::Output, cx);
            assert_eq!(shell.ndv_tab, NdvTab::Output);
        });
    }

    #[test]
    fn categories_follow_node_type() {
        for (node_type, category) in [
            ("n8n-nodes-base.manualTrigger", Category::Triggers),
            ("n8n-nodes-base.webhook", Category::Triggers),
            ("n8n-nodes-base.set", Category::Core),
            ("skill", Category::WuNodes),
            ("document", Category::WuNodes),
            ("voiceover", Category::AiMedia),
            ("comfyui", Category::AiMedia),
            ("acme-pdf.extract", Category::Community),
        ] {
            assert_eq!(Category::of(node_type), category, "{node_type}");
        }
        assert_eq!(
            PaletteEntry::new("context_file").display_name,
            "Context File"
        );
    }

    #[gpui::test]
    async fn palette_groups_hide_when_empty(cx: &mut gpui::TestAppContext) {
        let shell = init_shell(cx);
        shell.update(cx, |shell, cx| {
            let categories = |shell: &WorkflowShell| -> Vec<Category> {
                let mut found: Vec<Category> = shell
                    .matching_entries()
                    .map(|entry| entry.category)
                    .collect();
                found.dedup();
                found
            };
            assert!(categories(shell).contains(&Category::Triggers));
            assert!(categories(shell).contains(&Category::Core));
            assert!(categories(shell).windows(2).all(|pair| pair[0] < pair[1]));
            shell.set_palette_query("trigger", cx);
            assert_eq!(categories(shell), vec![Category::Triggers]);
        });
    }

    #[gpui::test]
    async fn panel_focus_routes_real_keystrokes_to_shell(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let settings = settings::SettingsStore::test(cx);
            cx.set_global(settings);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            bind_keys(cx);
        });
        let root = tempfile::tempdir().expect("tempdir");
        let path = root.path().to_path_buf();
        let (panel, cx) = cx.add_window_view(|_, cx| {
            let mut panel = crate::WorkflowPanel::with_root(
                gpui::WeakEntity::new_invalid(),
                path.clone(),
                Some(path.clone()),
                path.clone(),
                cx,
            );
            panel.builder.package = Some(package(2));
            panel
        });
        cx.run_until_parked();
        let handle = panel.read_with(cx, |panel, cx| panel.focus_handle(cx));
        cx.update(|window, cx| window.focus(&handle, cx));
        cx.run_until_parked();
        let shell = panel.read_with(cx, |panel, _| panel.shell().clone());
        cx.simulate_keystrokes("a");
        assert!(shell.read_with(cx, |shell, _| shell.palette_open));
        cx.simulate_keystrokes("a");
        shell.read_with(cx, |shell, _| {
            assert!(shell.palette_open);
            assert_eq!(shell.palette_query, "a");
        });
    }

    #[gpui::test]
    async fn palette_opens_closes_and_rejects_nonsense(cx: &mut gpui::TestAppContext) {
        let shell = init_shell(cx);
        shell.update(cx, |shell, cx| {
            shell.open_palette(cx);
            assert!(shell.palette_open);
            shell.set_palette_query("zzz-no-such-node", cx);
            assert!(shell.palette_matches().is_empty());
            shell.dismiss(cx);
            assert!(!shell.palette_open);
            assert!(shell.palette_query.is_empty());
        });
    }

    #[gpui::test]
    async fn switcher_is_keyboard_operable_and_escape_closes_it(cx: &mut gpui::TestAppContext) {
        let shell = init_shell(cx);
        let (events, _subscription) = collect_events(&shell, cx);
        let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
        shell.update(cx, |shell, cx| {
            shell.set_workflow_list(vec![(first, "One".into()), (second, "Two".into())], cx);
            shell.toggle_switcher(cx);
            assert!(shell.key_context().contains("switcher_open"));
            shell.dismiss(cx);
            assert!(!shell.switcher_is_open());
            shell.toggle_switcher(cx);
            shell.move_highlight(true, cx);
            shell.confirm_palette(cx);
            assert!(!shell.switcher_is_open());
        });
        cx.run_until_parked();
        let events = events.lock().expect("events");
        assert_eq!(*events, vec![ShellEvent::OpenWorkflow(second)]);
    }

    #[gpui::test]
    async fn escape_clears_selection_after_palette(cx: &mut gpui::TestAppContext) {
        let shell = init_shell(cx);
        shell.update(cx, |shell, cx| {
            shell.select("n1".into(), cx);
            assert_eq!(shell.selected.as_deref(), Some("n1"));
            shell.open_palette(cx);
            shell.dismiss(cx);
            assert_eq!(shell.selected.as_deref(), Some("n1"));
            shell.dismiss(cx);
            assert_eq!(shell.selected, None);
        });
    }

    #[gpui::test]
    async fn tab_cycles_nodes_and_enter_adds_highlight(cx: &mut gpui::TestAppContext) {
        let shell = init_shell(cx);
        let added = Arc::new(std::sync::Mutex::new(Vec::new()));
        let _subscription = cx.update(|cx| {
            let added = added.clone();
            cx.subscribe(&shell, move |_, event: &ShellEvent, _| {
                if let ShellEvent::AddNode(node_type) = event {
                    if let Ok(mut added) = added.lock() {
                        added.push(node_type.clone());
                    }
                }
            })
        });
        let expected = shell.update(cx, |shell, cx| {
            shell.set_nodes(vec!["a".into(), "b".into()], cx);
            shell.cycle_node(cx);
            assert_eq!(shell.selected.as_deref(), Some("a"));
            shell.cycle_node(cx);
            shell.cycle_node(cx);
            assert_eq!(shell.selected.as_deref(), Some("a"));
            shell.open_palette(cx);
            shell.move_highlight(true, cx);
            let expected = shell.palette_matches().get(1).cloned();
            shell.confirm_palette(cx);
            assert!(!shell.palette_open);
            expected
        });
        cx.run_until_parked();
        assert!(expected.is_some());
        assert_eq!(
            added.lock().ok().and_then(|added| added.first().cloned()),
            expected
        );
    }

    fn node(
        id: &str,
        node_type: &str,
        version: f64,
        parameters: serde_json::Value,
    ) -> workflow_core::Node {
        workflow_core::Node {
            id: id.into(),
            label: id.into(),
            node_type: node_type.into(),
            version: 1,
            type_version: version,
            parameters,
            on_error: workflow_core::OnError::Stop,
            retry_on_fail: false,
            always_output_data: false,
            credential: None,
            configuration: serde_json::json!({}),
            x: 0.0,
            y: 0.0,
            ports: Vec::new(),
            bindings: BTreeMap::new(),
            worker: None,
            policy: workflow_core::ExecutionPolicy::Automatic,
            source: None,
        }
    }

    fn http_node(parameters: serde_json::Value) -> workflow_core::Node {
        node("http", "n8n-nodes-base.httpRequest", 4.0, parameters)
    }

    fn collect_events(
        shell: &gpui::Entity<WorkflowShell>,
        cx: &mut gpui::TestAppContext,
    ) -> (Arc<std::sync::Mutex<Vec<ShellEvent>>>, gpui::Subscription) {
        let events = Arc::new(std::sync::Mutex::new(Vec::new()));
        let subscription = cx.update(|cx| {
            let events = events.clone();
            cx.subscribe(shell, move |_, event: &ShellEvent, _| {
                if let Ok(mut events) = events.lock() {
                    events.push(event.clone());
                }
            })
        });
        (events, subscription)
    }

    #[gpui::test]
    async fn ndv_shows_unresolved_node_and_input_output(cx: &mut gpui::TestAppContext) {
        let shell = init_shell(cx);
        shell.update(cx, |shell, cx| {
            shell.select("unknown".into(), cx);
            let state = shell.ndv_state().expect("ndv");
            assert!(state.error.is_some());
            assert!(shell.ndv_input_is_available("unknown"));
            shell.set_node_output("unknown", vec![workflow_core::item(json!({"ok":true}))], cx);
            assert_eq!(
                shell.ndv_output("unknown").unwrap()[0].json["ok"],
                json!(true)
            );
        });
    }

    #[gpui::test]
    async fn unresolved_node_is_read_only_with_raw_parameters(cx: &mut gpui::TestAppContext) {
        let shell = init_shell(cx);
        let (events, _subscription) = collect_events(&shell, cx);
        shell.update(cx, |shell, cx| {
            let params = json!({"mystery": {"deep": [1, 2]}});
            shell.set_node_models(vec![node("x", "acme.unheard", 1.0, params.clone())], cx);
            shell.select("x".into(), cx);
            let state = shell.ndv_state().expect("ndv");
            assert!(state.form.read_only);
            assert!(state.form.fields.is_empty());
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(state.form.raw.as_deref().expect("raw"))
                    .expect("json"),
                params
            );
            assert!(state.error.expect("reason").contains("acme.unheard"));
            assert!(
                shell
                    .edit_parameter("x", "mystery", json!("changed"), cx)
                    .is_err()
            );
            assert_eq!(shell.node_model("x").expect("node").parameters, params);
        });
        cx.run_until_parked();
        assert!(events.lock().expect("events").is_empty());
    }

    #[gpui::test]
    async fn parameter_edit_preserves_unknown_keys(cx: &mut gpui::TestAppContext) {
        let shell = init_shell(cx);
        let (events, _subscription) = collect_events(&shell, cx);
        shell.update(cx, |shell, cx| {
            shell.set_node_models(
                vec![http_node(
                    json!({"url": "a", "retries": 2, "flag": true, "x-unknown": {"k": [1]}}),
                )],
                cx,
            );
            shell.select("http".into(), cx);
            let state = shell.ndv_state().expect("ndv");
            assert!(state.error.is_none() && !state.form.read_only);
            let kinds: Vec<_> = state
                .form
                .fields
                .iter()
                .map(|field| (field.key.as_str(), field.kind))
                .collect();
            assert!(kinds.contains(&("url", ParameterKind::Text)));
            assert!(kinds.contains(&("retries", ParameterKind::Number)));
            assert!(kinds.contains(&("flag", ParameterKind::Toggle)));
            assert!(kinds.contains(&("x-unknown", ParameterKind::Json)));
            shell.edit_parameter_text("http", "url", "https://example.com", cx);
            shell.edit_parameter_text("http", "retries", "5", cx);
            shell.edit_parameter_text("http", "retries", "five", cx);
            assert!(shell.edit_error.is_some());
            let parameters = shell.node_model("http").expect("node").parameters.clone();
            assert_eq!(
                parameters,
                json!({"url": "https://example.com", "retries": 5, "flag": true, "x-unknown": {"k": [1]}})
            );
        });
        cx.run_until_parked();
        assert!(!events.lock().expect("events").is_empty());
    }

    #[gpui::test]
    async fn settings_edit_updates_node_fields_and_emits(cx: &mut gpui::TestAppContext) {
        let shell = init_shell(cx);
        let (events, _subscription) = collect_events(&shell, cx);
        let credential = uuid::Uuid::new_v4();
        shell.update(cx, |shell, cx| {
            shell.set_node_models(vec![http_node(json!({}))], cx);
            shell.set_on_error("http", workflow_core::OnError::ErrorOutput, cx);
            shell.set_retry_on_fail("http", true, cx);
            shell.set_always_output_data("http", true, cx);
            shell.set_credential("http", Some(credential), cx);
            shell.set_notes("http", "remember", cx);
            let node = shell.node_model("http").expect("node");
            assert_eq!(node.on_error, workflow_core::OnError::ErrorOutput);
            assert!(node.retry_on_fail && node.always_output_data);
            assert_eq!(node.credential, Some(credential));
            assert_eq!(
                node.source.as_ref().expect("source")["notes"],
                json!("remember")
            );
        });
        cx.run_until_parked();
        let events = events.lock().expect("events");
        assert_eq!(events.len(), 5);
        assert!(
            events
                .iter()
                .all(|event| matches!(event, ShellEvent::NodeChanged(_)))
        );
    }

    #[test]
    fn binary_items_show_only_name_and_mime() {
        let secret_artifact = uuid::Uuid::new_v4();
        let mut with_binary = workflow_core::item(json!({"id": 1}));
        with_binary.binary = Some(BTreeMap::from([(
            "photo".to_string(),
            workflow_core::BinaryRef {
                mime_type: "image/png".into(),
                artifact: secret_artifact,
            },
        )]));
        let blocks = item_json_blocks(&[with_binary.clone()]);
        assert!(blocks[0].contains("photo") && blocks[0].contains("image/png"));
        assert!(!blocks[0].contains(&secret_artifact.to_string()));
        let table = item_table(&[with_binary]);
        assert!(table.rows[0].iter().any(|cell| cell == "photo (image/png)"));
    }

    #[test]
    fn item_lists_are_windowed_and_values_clipped() {
        let items: Vec<_> = (0..ITEM_WINDOW + 7)
            .map(|index| workflow_core::item(json!({"n": index})))
            .collect();
        let (shown, hidden) = item_window(&items);
        assert_eq!((shown.len(), hidden), (ITEM_WINDOW, 7));
        let huge = workflow_core::item(json!({"text": "x".repeat(100_000)}));
        let table = item_table(&[huge.clone()]);
        assert!(table.rows[0][0].chars().count() <= CELL_LIMIT + 1);
        assert!(item_json_blocks(&[huge])[0].len() < 2 * CELL_LIMIT + 100);
    }

    #[test]
    fn credential_form_masks_secret_fields_and_holds_no_values() {
        use workflow_core::validation::{
            CredentialField, CredentialFieldKind, CredentialType, Injection,
        };
        let kind = CredentialType {
            name: "httpHeaderAuth".into(),
            fields: vec![
                CredentialField {
                    name: "name".into(),
                    kind: CredentialFieldKind::Text,
                    required: true,
                },
                CredentialField {
                    name: "token".into(),
                    kind: CredentialFieldKind::Secret,
                    required: true,
                },
            ],
            inject: Injection::Bearer,
        };
        let rows = credential_form_rows(&kind);
        assert_eq!(rows.len(), 2);
        assert!(!rows[0].masked);
        assert!(rows[1].masked && rows[1].display == "\u{2022}".repeat(8));
        assert!(rows.iter().all(|row| row.display.is_empty() || row.masked));
    }

    fn seeded_runs() -> (uuid::Uuid, uuid::Uuid, Vec<RunRecord>) {
        let (old, new) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let step = |label: &str, status, input: i64| NodeStep {
            node: label.into(),
            label: label.into(),
            status,
            input: Some(vec![workflow_core::item(json!({"in": input}))]),
            output: Some(vec![workflow_core::item(json!({"out": input + 1}))]),
        };
        let runs = vec![
            RunRecord {
                id: old,
                status: workflow_core::RunStatus::Succeeded,
                started_ms: 1_000,
                finished_ms: 1_450,
                error: None,
                steps: vec![step("A", workflow_core::RunStatus::Succeeded, 1)],
            },
            RunRecord {
                id: new,
                status: workflow_core::RunStatus::Failed,
                started_ms: 5_000,
                finished_ms: 5_200,
                error: Some("boom".into()),
                steps: vec![
                    step("A", workflow_core::RunStatus::Succeeded, 2),
                    step("B", workflow_core::RunStatus::Failed, 3),
                ],
            },
        ];
        (old, new, runs)
    }

    #[gpui::test]
    async fn executions_list_shows_status_and_node_items(cx: &mut gpui::TestAppContext) {
        let shell = init_shell(cx);
        let (old, new, runs) = seeded_runs();
        shell.update(cx, |shell, cx| {
            shell.set_runs(runs, cx);
            let rows = shell.execution_rows();
            assert_eq!(
                rows.iter().map(|row| row.run).collect::<Vec<_>>(),
                vec![new, old]
            );
            assert_eq!(rows[0].status, workflow_core::RunStatus::Failed);
            assert_eq!((rows[0].duration_ms, rows[1].duration_ms), (200, 450));
            let steps = shell.node_steps(new);
            assert_eq!(steps.len(), 2);
            assert_eq!(steps[1].0, "B");
            assert_eq!(steps[1].1, workflow_core::RunStatus::Failed);
            assert_eq!(steps[1].2.as_ref().expect("input")[0].json["in"], json!(3));
            assert_eq!(
                steps[1].3.as_ref().expect("output")[0].json["out"],
                json!(4)
            );
            assert!(shell.node_steps(uuid::Uuid::new_v4()).is_empty());
            shell.set_node_models(vec![http_node(json!({}))], cx);
            assert!(input_items(shell, "B").is_some());
            assert_eq!(
                output_items(shell, "B").expect("out")[0].json["out"],
                json!(4)
            );
        });
    }

    #[gpui::test]
    async fn unrepresentable_parameters_are_read_only_and_never_rewritten(
        cx: &mut gpui::TestAppContext,
    ) {
        let shell = init_shell(cx);
        shell.update(cx, |shell, cx| {
            let long = "x".repeat(50_000);
            let parameters = json!({
                "long": long, "multi": "a\nb", "obj": {"k": [1, 2]}, "nothing": null,
                "short": "ok", "count": 3
            });
            shell.set_node_models(vec![http_node(parameters.clone())], cx);
            shell.select("http".into(), cx);
            let state = shell.ndv_state().expect("ndv");
            let mut editable: Vec<_> = state
                .form
                .fields
                .iter()
                .filter(|field| field.editable)
                .map(|field| field.key.as_str())
                .collect();
            editable.sort();
            assert_eq!(editable, vec!["count", "short"]);
            for key in ["long", "multi", "obj", "nothing"] {
                shell.edit_parameter_text("http", key, "changed", cx);
                assert!(shell.edit_error.is_some(), "{key}");
            }
            shell.edit_parameter_text("http", "short", "fine", cx);
            let mut expected = parameters;
            expected["short"] = json!("fine");
            assert_eq!(shell.node_model("http").expect("node").parameters, expected);
        });
    }

    #[test]
    fn clipped_json_caps_keys_and_depth() {
        let wide: serde_json::Map<String, serde_json::Value> = (0..500)
            .map(|index| (format!("k{index:03}"), json!(index)))
            .collect();
        let clipped = clip_strings(&serde_json::Value::Object(wide));
        let object = clipped.as_object().expect("object");
        assert_eq!(object.len(), ITEM_WINDOW + 1);
        assert_eq!(object["\u{2026}"], json!("450 more"));
        let mut deep = json!(1);
        for _ in 0..40 {
            deep = json!({ "n": deep });
        }
        let clipped = clip_strings(&deep);
        let mut depth = 0;
        let mut cursor = &clipped;
        while let Some(next) = cursor.get("n") {
            depth += 1;
            cursor = next;
        }
        assert!(depth <= MAX_DEPTH, "{depth}");
        assert!(cursor.is_string());
        let long_array = clip_strings(&json!(vec![1; 200]));
        assert_eq!(long_array.as_array().expect("array").len(), ITEM_WINDOW + 1);
        assert!(serde_json::to_string_pretty(&clipped).expect("json").len() < 2_000);
    }

    #[gpui::test]
    async fn settings_refuse_unresolved_nodes(cx: &mut gpui::TestAppContext) {
        let shell = init_shell(cx);
        let (events, _subscription) = collect_events(&shell, cx);
        shell.update(cx, |shell, cx| {
            let original = node("x", "acme.unheard", 1.0, json!({"a": 1}));
            shell.set_node_models(vec![original.clone()], cx);
            shell.set_on_error("x", workflow_core::OnError::Continue, cx);
            shell.set_retry_on_fail("x", true, cx);
            shell.set_always_output_data("x", true, cx);
            shell.set_credential("x", Some(uuid::Uuid::new_v4()), cx);
            shell.set_notes("x", "n", cx);
            assert_eq!(shell.node_model("x"), Some(&original));
        });
        cx.run_until_parked();
        assert!(events.lock().expect("events").is_empty());
    }

    #[gpui::test]
    async fn borrowing_accessors_match_cloning_api(cx: &mut gpui::TestAppContext) {
        let shell = init_shell(cx);
        let (_, new, runs) = seeded_runs();
        shell.update(cx, |shell, cx| {
            shell.set_runs(runs, cx);
            assert_eq!(
                shell.input_items_ref("B"),
                input_items(shell, "B").as_deref()
            );
            assert_eq!(
                shell.output_items_ref("B"),
                output_items(shell, "B").as_deref()
            );
            assert_eq!(shell.run_steps(new).len(), shell.node_steps(new).len());
        });
    }

    #[gpui::test]
    async fn palette_editor_filters_and_blocks_shortcuts(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let settings = settings::SettingsStore::test(cx);
            cx.set_global(settings);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            bind_keys(cx);
        });
        let catalog = test_catalog();
        let (shell, cx) = cx.add_window_view(|_, cx| WorkflowShell::new(&catalog, cx));
        shell.update(cx, |shell, cx| {
            shell.set_node_models(vec![http_node(json!({"url": "u"}))], cx);
            shell.open_palette(cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("s e t");
        shell.read_with(cx, |shell, _| {
            assert_eq!(shell.palette_query, "set");
            assert!(shell.palette_open);
            assert!(!shell.palette_matches().is_empty());
            assert!(
                shell
                    .palette_matches()
                    .iter()
                    .all(|node| node.to_lowercase().contains("set"))
            );
        });
        shell.update(cx, |shell, cx| shell.dismiss(cx));
        cx.run_until_parked();
        shell.update(cx, |shell, cx| shell.select("http".into(), cx));
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let field = shell.read_with(cx, |shell, cx| {
            shell
                .parameter_editor("url")
                .expect("url editor")
                .focus_handle(cx)
        });
        cx.update(|window, cx| window.focus(&field, cx));
        cx.simulate_keystrokes("a");
        shell.read_with(cx, |shell, _| {
            assert!(!shell.palette_open);
            assert_eq!(
                shell.node_model("http").expect("node").parameters["url"],
                json!("ua")
            );
        });
    }

    #[test]
    fn legacy_editor_stays_selected_unless_api_version_two() {
        let state = |package| crate::panel::BuilderState {
            package,
            ..Default::default()
        };
        assert!(!state(None).uses_n8n_layout());
        assert!(!state(Some(package(1))).uses_n8n_layout());
        assert!(state(Some(package(2))).uses_n8n_layout());
    }

    #[gpui::test]
    async fn import_dialog_previews_before_import_and_export_lists_refusals(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            let settings = settings::SettingsStore::test(cx);
            cx.set_global(settings);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
        });
        let catalog = test_catalog();
        let (shell, cx) = cx.add_window_view(|_, cx| WorkflowShell::new(&catalog, cx));
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let _subscription = cx.update(|_, cx| {
            let events = events.clone();
            cx.subscribe(&shell, move |_, event: &ShellEvent, _| {
                events.borrow_mut().push(event.clone())
            })
        });
        shell.update(cx, |shell, cx| {
            shell.open_transfer(TransferMode::Import, cx)
        });
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let editor = shell.read_with(cx, |shell, _| {
            shell.transfer.as_ref().and_then(|t| t.editor.clone())
        });
        let editor = editor.expect("import editor");
        let json = r#"{"name":"W","nodes":[{"parameters":{},"type":"community.x","typeVersion":1,"position":[0,0],"id":"n","extra":1}],"connections":{},"meta":{}}"#;
        cx.update(|window, cx| editor.update(cx, |editor, cx| editor.set_text(json, window, cx)));
        shell.update(cx, |shell, cx| shell.confirm_transfer(cx));
        assert!(events.borrow().is_empty(), "import needs a preview first");
        shell.read_with(cx, |shell, _| {
            let outcome = shell.transfer.as_ref().and_then(|t| t.outcome.clone());
            assert_eq!(
                outcome,
                Some(TransferOutcome::Info(
                    "1 nodes, 1 unresolved, 2 unknown fields preserved".into()
                ))
            );
        });
        shell.update(cx, |shell, cx| shell.confirm_transfer(cx));
        assert_eq!(events.borrow().len(), 1);
        assert!(matches!(events.borrow()[0], ShellEvent::ImportConfirmed(_)));
        cx.update(|window, cx| editor.update(cx, |editor, cx| editor.set_text("nope", window, cx)));
        shell.update(cx, |shell, cx| shell.preview_transfer(cx));
        shell.read_with(cx, |shell, _| {
            assert!(matches!(
                shell.transfer.as_ref().and_then(|t| t.outcome.clone()),
                Some(TransferOutcome::Error(_))
            ));
            assert!(
                shell
                    .transfer
                    .as_ref()
                    .is_some_and(|t| t.previewed.is_none())
            );
        });

        let mut graph = workflow_core::WorkflowGraph::template_agents_skill_loop()
            .to_v2(Uuid::new_v4())
            .expect("graph");
        graph.edges[0].kind = workflow_core::EdgeKind::Async;
        let edge = graph.edges[0].id.clone();
        shell.update(cx, |shell, cx| {
            shell.set_current_workflow(Some(("w.json".into(), graph)), cx);
            shell.open_transfer(TransferMode::Export, cx);
        });
        shell.read_with(cx, |shell, _| {
            let transfer = shell.transfer.as_ref().expect("dialog");
            assert!(transfer.refused.iter().any(|item| item.contains(&edge)));
            assert!(matches!(transfer.outcome, Some(TransferOutcome::Error(_))));
        });
    }
}
