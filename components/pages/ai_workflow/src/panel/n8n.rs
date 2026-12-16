use gpui::{
    AnyElement, App, Context, EventEmitter, FocusHandle, Focusable, IntoElement, KeyBinding,
    KeyContext, KeyDownEvent, ParentElement, Render, SharedString, Styled, Window, actions, div,
    prelude::*, px,
};
use ui::{Button, ButtonStyle, LabelSize, Typography, prelude::*};
use workflow_core::Catalog;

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
    ]
);

const SHELL_CONTEXT: &str = "AiWorkflowShell";

pub fn bind_keys(cx: &mut App) {
    let run_key = if cfg!(target_os = "macos") {
        "cmd-enter"
    } else {
        "ctrl-enter"
    };
    let idle = Some("AiWorkflowShell && !palette_open && !Editor");
    let palette = Some("AiWorkflowShell && palette_open");
    cx.bind_keys([
        KeyBinding::new("a", TogglePalette, idle),
        KeyBinding::new("s", StopRun, idle),
        KeyBinding::new("home", FitView, idle),
        KeyBinding::new("tab", CycleNode, idle),
        KeyBinding::new("escape", Dismiss, Some("AiWorkflowShell && !Editor")),
        KeyBinding::new(run_key, RunWorkflow, Some("AiWorkflowShell")),
        KeyBinding::new("up", MoveUp, palette),
        KeyBinding::new("down", MoveDown, palette),
        KeyBinding::new("enter", Confirm, palette),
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellEvent {
    AddNode(String),
    FitView,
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
    palette_highlight: usize,
    entries: Vec<PaletteEntry>,
    nodes: Vec<String>,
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
        let mut entries: Vec<PaletteEntry> = catalog
            .node_schemas()
            .map(|schema| PaletteEntry::new(&schema.node_type))
            .collect();
        entries.sort_by(|left, right| {
            (left.category, &left.node_type).cmp(&(right.category, &right.node_type))
        });
        Self {
            tab: Tab::Editor,
            palette_open: false,
            palette_query: String::new(),
            selected: None,
            ndv_tab: NdvTab::Parameters,
            palette_highlight: 0,
            entries,
            nodes: Vec::new(),
            focus_handle: cx.focus_handle(),
        }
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

    fn move_highlight(&mut self, forward: bool, cx: &mut Context<Self>) {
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
        let Some(entry) = self.matching_entries().nth(self.palette_highlight) else {
            return;
        };
        let node_type = entry.node_type.clone();
        self.close_palette(cx);
        cx.emit(ShellEvent::AddNode(node_type));
    }

    // Typing is routed here, not to a shortcut, so letters like A and S extend the query.
    pub fn type_into_palette(&mut self, text: &str, cx: &mut Context<Self>) {
        if !self.palette_open {
            return;
        }
        let mut query = self.palette_query.clone();
        query.push_str(text);
        self.set_palette_query(&query, cx);
    }

    fn backspace_palette(&mut self, cx: &mut Context<Self>) {
        let mut query = self.palette_query.clone();
        if query.pop().is_some() {
            self.set_palette_query(&query, cx);
        }
    }

    pub fn select(&mut self, node_id: String, cx: &mut Context<Self>) {
        self.selected = Some(node_id);
        self.ndv_tab = NdvTab::Parameters;
        cx.notify();
    }

    pub fn deselect(&mut self, cx: &mut Context<Self>) {
        self.selected = None;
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
        if self.palette_open {
            self.close_palette(cx);
        } else {
            self.deselect(cx);
        }
    }

    fn key_context(&self) -> KeyContext {
        let mut context = KeyContext::new_with_defaults();
        context.add(SHELL_CONTEXT);
        if self.palette_open {
            context.add("palette_open");
        }
        context
    }
}

impl Render for WorkflowShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
        .on_action(cx.listener(|shell, _: &MoveUp, _, cx| shell.move_highlight(false, cx)))
        .on_action(cx.listener(|shell, _: &MoveDown, _, cx| shell.move_highlight(true, cx)))
        .on_action(cx.listener(|shell, _: &Confirm, _, cx| shell.confirm_palette(cx)))
        .on_action(cx.listener(|shell, _: &Dismiss, _, cx| shell.dismiss(cx)))
        .on_action(cx.listener(|shell, _: &CycleNode, _, cx| shell.cycle_node(cx)))
        .on_action(cx.listener(|_, _: &FitView, _, cx| cx.emit(ShellEvent::FitView)))
        .on_key_down(cx.listener(|shell, event: &KeyDownEvent, _, cx| {
            if !shell.palette_open {
                cx.propagate();
                return;
            }
            let keystroke = &event.keystroke;
            if keystroke.key == "backspace" {
                shell.backspace_palette(cx);
            } else if let Some(text) = keystroke
                .key_char
                .as_ref()
                .filter(|_| !keystroke.modifiers.control && !keystroke.modifiers.platform)
            {
                shell.type_into_palette(text, cx);
            } else {
                cx.propagate();
            }
        }))
        .child(render_top_bar(shell, cx))
        .child(
            h_flex()
                .flex_1()
                .min_h_0()
                .when(shell.palette_open, |this| {
                    this.child(render_palette(shell, cx))
                })
                .child(match shell.tab {
                    Tab::Editor => render_canvas_slot(shell, cx),
                    Tab::Executions => render_executions(cx),
                })
                .when(shell.selected.is_some(), |this| {
                    this.child(render_ndv(shell, cx))
                }),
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
        .child(Typography::new("Workflow").size(LabelSize::Small))
        .child(
            Button::new("shell-run", "Test workflow")
                .style(ButtonStyle::Filled)
                .on_click(|_, window, cx| window.dispatch_action(Box::new(RunWorkflow), cx)),
        )
        .child(
            Button::new("shell-stop", "Stop")
                .on_click(|_, window, cx| window.dispatch_action(Box::new(StopRun), cx)),
        )
        .child(tab_button("shell-tab-editor", "Editor", Tab::Editor))
        .child(tab_button("shell-tab-executions", "Executions", Tab::Executions))
        .child(
            Typography::new("Run is manual: payload supplied at launch")
                .size(LabelSize::XSmall)
                .color(Color::Muted),
        )
}

fn render_palette(shell: &WorkflowShell, cx: &mut Context<WorkflowShell>) -> impl IntoElement {
    let colors = cx.theme().colors();
    let matches: Vec<&PaletteEntry> = shell.matching_entries().collect();
    let query_label: SharedString = if shell.palette_query.is_empty() {
        "Search nodes".into()
    } else {
        shell.palette_query.clone().into()
    };
    v_flex()
        .w(px(220.0))
        .h_full()
        .p_2()
        .gap_1()
        .border_r_1()
        .border_color(colors.border)
        .child(Typography::new("Add node").size(LabelSize::Small))
        .child(
            div()
                .px_2()
                .py_1()
                .border_1()
                .border_color(colors.border_focused)
                .child(Typography::new(query_label).size(LabelSize::Small)),
        )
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
                .child(div()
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
                .child(Typography::new(entry.display_name.clone()).size(LabelSize::Small)))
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

fn render_executions(_cx: &mut Context<WorkflowShell>) -> AnyElement {
    v_flex()
        .flex_1()
        .h_full()
        .p_2()
        .gap_2()
        .child(Typography::new("Executions").size(LabelSize::Small))
        .child(
            Typography::new("Execution history is not available in this panel yet.")
                .size(LabelSize::XSmall)
                .color(Color::Muted),
        )
        .into_any_element()
}

fn render_ndv(shell: &WorkflowShell, cx: &mut Context<WorkflowShell>) -> impl IntoElement {
    let colors = cx.theme().colors();
    let title: SharedString = shell.selected.clone().unwrap_or_default().into();
    v_flex()
        .w(px(280.0))
        .h_full()
        .p_2()
        .gap_2()
        .border_l_1()
        .border_color(colors.border)
        .child(
            h_flex()
                .justify_between()
                .child(Typography::new(title).size(LabelSize::Small))
                .child(
                    Button::new("ndv-close", "Close")
                        .on_click(cx.listener(|shell, _, _, cx| shell.deselect(cx))),
                ),
        )
        .child(
            h_flex()
                .gap_1()
                .children(NdvTab::ALL.into_iter().map(|(tab, label)| {
                    Button::new(("ndv-tab", tab as usize), label)
                        .style(if shell.ndv_tab == tab {
                            ButtonStyle::Filled
                        } else {
                            ButtonStyle::Subtle
                        })
                        .on_click(cx.listener(move |shell, _, _, cx| shell.set_ndv_tab(tab, cx)))
                })),
        )
        .child(
            Typography::new(format!(
                "{} content arrives with the node detail view.",
                NdvTab::ALL
                    .iter()
                    .find(|(tab, _)| *tab == shell.ndv_tab)
                    .map_or("", |(_, label)| label)
            ))
            .size(LabelSize::XSmall)
            .color(Color::Muted),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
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
        // The runtime catalog does not register the HTTP node yet, so the fixture adds it.
        let mut catalog = workflow_runtime::worker::runtime_catalog().expect("catalog");
        catalog
            .register_node(workflow_core::validation::NodeSchema {
                node_type: "n8n-nodes-base.httpRequest".into(),
                versions: 1..=4,
                ports: workflow_core::n8n::n8n_ports("httpRequest", 1),
                credentials: Vec::new(),
                error_output: true,
                variable_ports: false,
            })
            .expect("http node");
        cx.update(|cx| cx.new(|cx| WorkflowShell::new(&catalog, cx)))
    }

    #[gpui::test]
    async fn shell_switches_tabs_and_filters_palette(cx: &mut gpui::TestAppContext) {
        let shell = init_shell(cx);
        shell.update(cx, |shell, cx| {
            shell.set_tab(Tab::Executions, cx);
            assert_eq!(shell.tab, Tab::Executions);
            shell.open_palette(cx);
            shell.set_palette_query("http", cx);
            assert!(shell.palette_matches().iter().all(|node| node.contains("http")));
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
        assert_eq!(PaletteEntry::new("context_file").display_name, "Context File");
    }

    #[gpui::test]
    async fn palette_groups_hide_when_empty(cx: &mut gpui::TestAppContext) {
        let shell = init_shell(cx);
        shell.update(cx, |shell, cx| {
            let categories = |shell: &WorkflowShell| -> Vec<Category> {
                let mut found: Vec<Category> =
                    shell.matching_entries().map(|entry| entry.category).collect();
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

    #[gpui::test]
    async fn typing_shortcut_letters_extends_palette_query(cx: &mut gpui::TestAppContext) {
        let shell = init_shell(cx);
        shell.update(cx, |shell, cx| {
            shell.type_into_palette("a", cx);
            assert!(shell.palette_query.is_empty());
            shell.open_palette(cx);
            shell.type_into_palette("s", cx);
            shell.type_into_palette("e", cx);
            assert_eq!(shell.palette_query, "se");
            assert!(shell.palette_open);
            shell.backspace_palette(cx);
            assert_eq!(shell.palette_query, "s");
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
}
