use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use editor::Editor;
use gpui::{
    Action, AnyElement, App, AsyncWindowContext, Context, Entity, EventEmitter, FocusHandle,
    Focusable, IntoElement, ParentElement, Pixels, Render, SharedString, Styled, Task, WeakEntity,
    Window, div, px,
};
use gpui_tokio::Tokio;
use ui::{
    Button, ButtonStyle, Color, Icon, IconButton, IconName, IconSize, LabelSize, ListItem,
    ListItemSpacing, Typography, prelude::*,
};
use uuid::Uuid;
use workspace::Workspace;
use workspace::dock::{DockPosition, Panel, PanelEvent};

use crate::ToggleFocus;
use crate::connection::{
    ConnectionConfig, DatabaseKind, default_connections_path, load_connections, save_connections,
};
use crate::driver::{BrowserNode, BrowserNodeKind, DatabaseDriver};
use crate::drivers;
use crate::query_view::QueryView;

const DB_PANEL_KEY: &str = "DbPanel";

struct ConnectionForm {
    kind: DatabaseKind,
    name_editor: Entity<Editor>,
    host_editor: Entity<Editor>,
    port_editor: Entity<Editor>,
    username_editor: Entity<Editor>,
    password_editor: Entity<Editor>,
    database_editor: Entity<Editor>,
    region_editor: Entity<Editor>,
    use_tls: bool,
    path_style: bool,
}

impl ConnectionForm {
    fn new(kind: DatabaseKind, window: &mut Window, cx: &mut Context<DbPanel>) -> Self {
        let defaults = ConnectionConfig::new("", kind);
        let name_editor = Self::make_input("Connection name (e.g. Local PG)", "", window, cx);
        let host_placeholder = if kind == DatabaseKind::S3 {
            "Endpoint URL (optional, e.g. http://127.0.0.1:9000)"
        } else {
            "Host (e.g. 127.0.0.1)"
        };
        let host_editor = Self::make_input(host_placeholder, &defaults.host, window, cx);
        let port_editor = Self::make_input("Port", &defaults.port.to_string(), window, cx);
        let user_placeholder = if kind == DatabaseKind::S3 {
            "Access Key ID"
        } else {
            "Username"
        };
        let username_editor = Self::make_input(user_placeholder, &defaults.username, window, cx);
        let pass_placeholder = if kind == DatabaseKind::S3 {
            "Secret Access Key"
        } else {
            "Password"
        };
        let password_editor = Self::make_input(pass_placeholder, "", window, cx);
        let db_placeholder = if kind == DatabaseKind::S3 {
            "Default Bucket (optional)"
        } else {
            "Database (optional)"
        };
        let database_editor = Self::make_input(db_placeholder, "", window, cx);
        let region_editor = Self::make_input(
            "Region (e.g. us-east-1)",
            defaults.region.as_deref().unwrap_or("us-east-1"),
            window,
            cx,
        );

        Self {
            kind,
            name_editor,
            host_editor,
            port_editor,
            username_editor,
            password_editor,
            database_editor,
            region_editor,
            use_tls: defaults.use_tls,
            path_style: kind == DatabaseKind::S3,
        }
    }

    fn make_input(
        placeholder: &str,
        initial: &str,
        window: &mut Window,
        cx: &mut Context<DbPanel>,
    ) -> Entity<Editor> {
        cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text(placeholder, window, cx);
            if !initial.is_empty() {
                editor.set_text(initial.to_string(), window, cx);
            }
            editor
        })
    }

    fn switch_kind(&mut self, kind: DatabaseKind, window: &mut Window, cx: &mut Context<DbPanel>) {
        self.kind = kind;
        let defaults = ConnectionConfig::new("", kind);
        self.port_editor.update(cx, |editor, cx| {
            editor.set_text(defaults.port.to_string(), window, cx);
        });
        if kind == DatabaseKind::S3 {
            self.host_editor.update(cx, |editor, cx| {
                editor.set_placeholder_text(
                    "Endpoint URL (optional, e.g. http://127.0.0.1:9000)",
                    window,
                    cx,
                );
                editor.set_text(String::new(), window, cx);
            });
            self.username_editor.update(cx, |editor, cx| {
                editor.set_placeholder_text("Access Key ID", window, cx);
                editor.set_text(String::new(), window, cx);
            });
            self.password_editor.update(cx, |editor, cx| {
                editor.set_placeholder_text("Secret Access Key", window, cx);
            });
            self.database_editor.update(cx, |editor, cx| {
                editor.set_placeholder_text("Default Bucket (optional)", window, cx);
            });
            self.use_tls = true;
            self.path_style = true;
        } else {
            let database_placeholder = match kind {
                DatabaseKind::Redis => "DB index (optional, default 0)",
                DatabaseKind::Oracle => "Service Name / SID (e.g. ORCLPDB1)",
                DatabaseKind::MongoDb => "Database (optional)",
                _ => "Database (optional)",
            };
            let host_placeholder = match kind {
                DatabaseKind::MongoDb => "Host or mongodb+srv:// URI",
                DatabaseKind::Oracle => "Host or Easy Connect / TNS",
                _ => "Host (e.g. 127.0.0.1)",
            };
            self.host_editor.update(cx, |editor, cx| {
                editor.set_placeholder_text(host_placeholder, window, cx);
                editor.set_text(defaults.host, window, cx);
            });
            self.username_editor.update(cx, |editor, cx| {
                editor.set_placeholder_text("Username", window, cx);
                editor.set_text(defaults.username, window, cx);
            });
            self.password_editor.update(cx, |editor, cx| {
                editor.set_placeholder_text("Password", window, cx);
            });
            self.database_editor.update(cx, |editor, cx| {
                editor.set_placeholder_text(database_placeholder, window, cx);
            });
            self.use_tls = false;
            self.path_style = false;
        }
    }

    fn build_config(&self, cx: &App) -> ConnectionConfig {
        let name = self.name_editor.read(cx).text(cx).trim().to_string();
        let host_or_endpoint = self.host_editor.read(cx).text(cx).trim().to_string();
        let port = self
            .port_editor
            .read(cx)
            .text(cx)
            .trim()
            .parse::<u16>()
            .unwrap_or_else(|_| self.kind.default_port());
        let username = self.username_editor.read(cx).text(cx).trim().to_string();
        let password = self.password_editor.read(cx).text(cx);
        let database = self.database_editor.read(cx).text(cx).trim().to_string();
        let region = self.region_editor.read(cx).text(cx).trim().to_string();

        let display_name = if name.is_empty() {
            format!("{} {}", self.kind.display_name(), host_or_endpoint)
        } else {
            name
        };

        let mut config = ConnectionConfig::new(display_name, self.kind);
        if self.kind == DatabaseKind::S3 {
            config.endpoint = if host_or_endpoint.is_empty() {
                None
            } else {
                Some(host_or_endpoint)
            };
            config.region = Some(if region.is_empty() {
                "us-east-1".to_string()
            } else {
                region
            });
            config.path_style = self.path_style;
        } else {
            config.host = if host_or_endpoint.is_empty() {
                "127.0.0.1".to_string()
            } else {
                host_or_endpoint
            };
            config.port = port;
        }
        config.username = username;
        config.password = password;
        config.database = database;
        config.use_tls = self.use_tls;
        config
    }
}

struct ActiveConnection {
    driver: Arc<dyn DatabaseDriver>,
    root_nodes: Vec<BrowserNode>,
    children_by_node_id: HashMap<String, Vec<BrowserNode>>,
    expanded_node_ids: HashSet<String>,
    loading_node_ids: HashSet<String>,
}

pub struct DbPanel {
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    position: DockPosition,
    config_path: PathBuf,
    connections: Vec<ConnectionConfig>,
    active_connections: HashMap<Uuid, ActiveConnection>,
    connecting_ids: HashSet<Uuid>,
    form: Option<ConnectionForm>,
    status_message: Option<(SharedString, bool)>,
    pending_tasks: Vec<Task<()>>,
}

impl DbPanel {
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> Result<Entity<Self>> {
        workspace.update_in(&mut cx, |workspace, _window, cx| {
            cx.new(|cx| Self::new(workspace.weak_handle(), cx))
        })
    }

    pub fn new(workspace: WeakEntity<Workspace>, cx: &mut Context<Self>) -> Self {
        let config_path = default_connections_path();
        let (connections, status_message) = match load_connections(&config_path) {
            Ok(loaded) => (loaded, None),
            Err(error) => (
                Vec::new(),
                Some((
                    SharedString::from(format!("Failed to load connections: {error:#}")),
                    true,
                )),
            ),
        };

        Self {
            workspace,
            focus_handle: cx.focus_handle(),
            position: DockPosition::Left,
            config_path,
            connections,
            active_connections: HashMap::new(),
            connecting_ids: HashSet::new(),
            form: None,
            status_message,
            pending_tasks: Vec::new(),
        }
    }

    pub fn open_new_connection_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.form = Some(ConnectionForm::new(DatabaseKind::Postgres, window, cx));
        self.status_message = None;
        cx.notify();
    }

    fn test_form_connection(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.form.as_ref() else {
            return;
        };
        let config = form.build_config(cx);
        self.status_message = Some((
            SharedString::from(format!("Testing {}...", config.name)),
            false,
        ));
        let tokio_task = Tokio::spawn_result(cx, async move {
            let driver = drivers::connect(&config).await?;
            driver.test_connection().await?;
            if let Err(disconnect_err) = driver.disconnect().await {
                log::warn!("error closing test DB connection: {disconnect_err:#}");
            }
            Ok(())
        });

        let task = cx.spawn(async move |this, cx| {
            let test_result = tokio_task.await;
            if let Err(error) = this.update(cx, |panel, cx| {
                panel.status_message = match test_result {
                    Ok(()) => Some((SharedString::from("Connection test succeeded."), false)),
                    Err(err) => Some((
                        SharedString::from(format!("Connection test failed: {err:#}")),
                        true,
                    )),
                };
                cx.notify();
            }) {
                log::warn!("failed to update DbPanel after connection test: {error:#}");
            }
        });
        self.pending_tasks.push(task);
        cx.notify();
    }

    fn save_form_connection(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.form.as_ref() else {
            return;
        };
        let config = form.build_config(cx);
        self.connections.push(config);
        match save_connections(&self.config_path, &self.connections) {
            Ok(()) => {
                self.form = None;
                self.status_message = Some((SharedString::from("Connection saved."), false));
            }
            Err(error) => {
                self.status_message = Some((
                    SharedString::from(format!("Failed to save connection: {error:#}")),
                    true,
                ));
            }
        }
        cx.notify();
    }

    fn delete_connection(&mut self, connection_id: Uuid, cx: &mut Context<Self>) {
        self.disconnect_connection(connection_id, cx);
        self.connections
            .retain(|connection| connection.id != connection_id);
        if let Err(error) = save_connections(&self.config_path, &self.connections) {
            self.status_message = Some((
                SharedString::from(format!("Failed to persist deletion: {error:#}")),
                true,
            ));
        }
        cx.notify();
    }

    fn connect_or_refresh(&mut self, connection_id: Uuid, cx: &mut Context<Self>) {
        let Some(config) = self
            .connections
            .iter()
            .find(|connection| connection.id == connection_id)
            .cloned()
        else {
            return;
        };

        self.connecting_ids.insert(connection_id);
        self.status_message = Some((
            SharedString::from(format!("Connecting to {}...", config.name)),
            false,
        ));

        let tokio_task = Tokio::spawn_result(cx, async move {
            let driver = drivers::connect(&config).await?;
            let root_nodes = driver.list_children(None).await?;
            Ok((driver, root_nodes))
        });

        let task = cx.spawn(async move |this, cx| {
            let connect_result = tokio_task.await;
            if let Err(error) = this.update(cx, |panel, cx| {
                panel.connecting_ids.remove(&connection_id);
                match connect_result {
                    Ok((driver, root_nodes)) => {
                        panel.active_connections.insert(
                            connection_id,
                            ActiveConnection {
                                driver,
                                root_nodes,
                                children_by_node_id: HashMap::new(),
                                expanded_node_ids: HashSet::new(),
                                loading_node_ids: HashSet::new(),
                            },
                        );
                        panel.status_message = None;
                    }
                    Err(err) => {
                        panel.status_message = Some((
                            SharedString::from(format!("Connection failed: {err:#}")),
                            true,
                        ));
                    }
                }
                cx.notify();
            }) {
                log::warn!("failed to update DbPanel after connect: {error:#}");
            }
        });
        self.pending_tasks.push(task);
        cx.notify();
    }

    fn disconnect_connection(&mut self, connection_id: Uuid, cx: &mut Context<Self>) {
        if let Some(active) = self.active_connections.remove(&connection_id) {
            let driver = active.driver;
            let disconnect_task = Tokio::spawn_result(cx, async move { driver.disconnect().await });
            self.pending_tasks.push(cx.spawn(async move |_, _| {
                if let Err(error) = disconnect_task.await {
                    log::warn!("error disconnecting DB driver: {error:#}");
                }
            }));
            cx.notify();
        }
    }

    fn toggle_node(
        &mut self,
        connection_id: Uuid,
        node: BrowserNode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !node.expandable {
            self.open_query_tab(connection_id, node.default_query, true, window, cx);
            return;
        }

        let Some(active) = self.active_connections.get_mut(&connection_id) else {
            return;
        };

        if active.expanded_node_ids.contains(&node.id) {
            active.expanded_node_ids.remove(&node.id);
            cx.notify();
            return;
        }

        active.expanded_node_ids.insert(node.id.clone());
        if active.children_by_node_id.contains_key(&node.id) {
            cx.notify();
            return;
        }

        active.loading_node_ids.insert(node.id.clone());
        let driver = active.driver.clone();
        let node_id = node.id.clone();

        let tokio_task =
            Tokio::spawn_result(cx, async move { driver.list_children(Some(&node)).await });

        let task = cx.spawn(async move |this, cx| {
            let children_result = tokio_task.await;
            if let Err(error) = this.update(cx, |panel, cx| {
                if let Some(active) = panel.active_connections.get_mut(&connection_id) {
                    active.loading_node_ids.remove(&node_id);
                    match children_result {
                        Ok(children) => {
                            active.children_by_node_id.insert(node_id, children);
                        }
                        Err(err) => {
                            panel.status_message = Some((
                                SharedString::from(format!("Failed to load children: {err:#}")),
                                true,
                            ));
                        }
                    }
                }
                cx.notify();
            }) {
                log::warn!("failed to update DbPanel after listing children: {error:#}");
            }
        });
        self.pending_tasks.push(task);
        cx.notify();
    }

    pub fn open_query_tab(
        &mut self,
        connection_id: Uuid,
        initial_query: Option<String>,
        auto_run: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(config) = self
            .connections
            .iter()
            .find(|connection| connection.id == connection_id)
            .cloned()
        else {
            return;
        };
        let Some(active) = self.active_connections.get(&connection_id) else {
            self.status_message = Some((
                SharedString::from("Connect to the database before opening a query tab."),
                true,
            ));
            cx.notify();
            return;
        };
        let driver = active.driver.clone();

        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            if let Err(error) = workspace.update(cx, |workspace, cx| {
                let query_view = cx
                    .new(|cx| QueryView::new(&config, driver, initial_query, auto_run, window, cx));
                workspace.add_item_to_active_pane(Box::new(query_view), None, true, window, cx);
            }) {
                log::warn!("failed to open QueryView in workspace: {error:#}");
            }
        });
    }

    pub fn open_query_for_first_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(connection_id) = self.active_connections.keys().next().copied() {
            self.open_query_tab(connection_id, None, false, window, cx);
        } else {
            self.status_message = Some((
                SharedString::from("No active database connection. Connect one first."),
                true,
            ));
            cx.notify();
        }
    }

    fn render_form(&self, form: &ConnectionForm, cx: &mut Context<Self>) -> AnyElement {
        let border_color = cx.theme().colors().border;
        let is_s3 = form.kind == DatabaseKind::S3;

        v_flex()
            .p_2()
            .gap_2()
            .border_b_1()
            .border_color(border_color)
            .bg(cx.theme().colors().surface_background)
            .child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .children(DatabaseKind::ALL.iter().copied().map(|kind| {
                        let selected = form.kind == kind;
                        Button::new(
                            SharedString::from(format!("db-kind-{}", kind.short_badge())),
                            kind.short_badge(),
                        )
                        .style(if selected {
                            ButtonStyle::Filled
                        } else {
                            ButtonStyle::Subtle
                        })
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                if let Some(ref mut current_form) = this.form {
                                    current_form.switch_kind(kind, window, cx);
                                    cx.notify();
                                }
                            },
                        ))
                    })),
            )
            .child(self.render_input_box(&form.name_editor, cx))
            .child(self.render_input_box(&form.host_editor, cx))
            .when(!is_s3, |element| {
                element.child(self.render_input_box(&form.port_editor, cx))
            })
            .when(is_s3, |element| {
                element.child(self.render_input_box(&form.region_editor, cx))
            })
            .child(self.render_input_box(&form.username_editor, cx))
            .child(self.render_input_box(&form.password_editor, cx))
            .child(self.render_input_box(&form.database_editor, cx))
            .child(
                h_flex()
                    .gap_2()
                    .justify_between()
                    .child(
                        Button::new(
                            "db-tls-toggle",
                            if form.use_tls { "TLS: On" } else { "TLS: Off" },
                        )
                        .style(ButtonStyle::Subtle)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(ref mut current_form) = this.form {
                                current_form.use_tls = !current_form.use_tls;
                                cx.notify();
                            }
                        })),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new("db-form-test", "Test")
                                    .style(ButtonStyle::Subtle)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.test_form_connection(cx);
                                    })),
                            )
                            .child(
                                Button::new("db-form-cancel", "Cancel")
                                    .style(ButtonStyle::Subtle)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.form = None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("db-form-save", "Save")
                                    .style(ButtonStyle::Filled)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.save_form_connection(cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_input_box(&self, editor: &Entity<Editor>, cx: &Context<Self>) -> AnyElement {
        div()
            .w_full()
            .px_2()
            .py_1()
            .rounded_sm()
            .bg(cx.theme().colors().editor_background)
            .border_1()
            .border_color(cx.theme().colors().border_variant)
            .child(editor.clone())
            .into_any_element()
    }

    fn render_browser_nodes(
        &self,
        connection_id: Uuid,
        active: &ActiveConnection,
        nodes: &[BrowserNode],
        depth: usize,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut elements = Vec::new();
        for (index, node) in nodes.iter().enumerate() {
            let is_expanded = active.expanded_node_ids.contains(&node.id);
            let is_loading = active.loading_node_ids.contains(&node.id);
            let icon = icon_for_node(node.kind, is_expanded);
            let node_for_click = node.clone();
            let item_id = SharedString::from(format!(
                "db-node-{connection_id}-{depth}-{index}-{}",
                node.id
            ));

            let mut item = ListItem::new(item_id)
                .spacing(ListItemSpacing::Dense)
                .indent_level(depth)
                .start_slot(Icon::new(icon).size(IconSize::Small).color(Color::Muted))
                .child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .overflow_hidden()
                        .child(
                            Typography::new(node.label.clone())
                                .size(LabelSize::Small)
                                .single_line()
                                .truncate(),
                        )
                        .when_some(node.metadata.clone(), |element, meta| {
                            element.child(
                                Typography::new(meta)
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            )
                        })
                        .when(is_loading, |element| {
                            element.child(
                                Typography::new("...")
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            )
                        }),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.toggle_node(connection_id, node_for_click.clone(), window, cx);
                }));

            if let Some(default_query) = node.default_query.clone() {
                if node.expandable {
                    item = item.end_slot(
                        IconButton::new(
                            SharedString::from(format!("db-node-run-{connection_id}-{}", node.id)),
                            IconName::PlayFilled,
                        )
                        .icon_size(IconSize::XSmall)
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.open_query_tab(
                                    connection_id,
                                    Some(default_query.clone()),
                                    true,
                                    window,
                                    cx,
                                );
                            },
                        )),
                    );
                }
            }

            elements.push(item.into_any_element());

            if is_expanded {
                if let Some(children) = active.children_by_node_id.get(&node.id) {
                    elements.extend(self.render_browser_nodes(
                        connection_id,
                        active,
                        children,
                        depth + 1,
                        cx,
                    ));
                }
            }
        }
        elements
    }
}

fn icon_for_node(kind: BrowserNodeKind, expanded: bool) -> IconName {
    match kind {
        BrowserNodeKind::Database | BrowserNodeKind::Schema | BrowserNodeKind::Bucket => {
            IconName::Server
        }
        BrowserNodeKind::Table | BrowserNodeKind::View | BrowserNodeKind::Collection => {
            IconName::Table
        }
        BrowserNodeKind::Prefix | BrowserNodeKind::KeyGroup => {
            if expanded {
                IconName::FolderOpen
            } else {
                IconName::Folder
            }
        }
        BrowserNodeKind::Object | BrowserNodeKind::Key => IconName::File,
    }
}

impl Focusable for DbPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<PanelEvent> for DbPanel {}

impl Panel for DbPanel {
    fn persistent_name() -> &'static str {
        "Database"
    }

    fn panel_key() -> &'static str {
        DB_PANEL_KEY
    }

    fn position(&self, _window: &Window, _cx: &App) -> DockPosition {
        self.position
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        matches!(position, DockPosition::Left | DockPosition::Right)
    }

    fn set_position(
        &mut self,
        position: DockPosition,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.position = position;
        cx.notify();
    }

    fn default_size(&self, _window: &Window, _cx: &App) -> Pixels {
        px(280.0)
    }

    fn icon(&self, _window: &Window, _cx: &App) -> Option<IconName> {
        Some(IconName::Server)
    }

    fn icon_tooltip(&self, _window: &Window, _cx: &App) -> Option<&'static str> {
        Some("Database Client")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        11
    }
}

impl Render for DbPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border_color = cx.theme().colors().border;
        let panel_bg = cx.theme().colors().panel_background;

        let form_element = self.form.as_ref().map(|form| self.render_form(form, cx));

        let mut list_elements: Vec<AnyElement> = Vec::new();
        for connection in self.connections.clone() {
            let connection_id = connection.id;
            let is_connected = self.active_connections.contains_key(&connection_id);
            let is_connecting = self.connecting_ids.contains(&connection_id);

            let connection_row =
                ListItem::new(SharedString::from(format!("db-conn-{connection_id}")))
                    .spacing(ListItemSpacing::Dense)
                    .start_slot(
                        Icon::new(if is_connected {
                            IconName::Link
                        } else {
                            IconName::Server
                        })
                        .size(IconSize::Small)
                        .color(if is_connected {
                            Color::Success
                        } else {
                            Color::Muted
                        }),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .overflow_hidden()
                            .child(
                                Typography::new(connection.kind.short_badge())
                                    .size(LabelSize::XSmall)
                                    .color(Color::Accent),
                            )
                            .child(
                                Typography::new(connection.name)
                                    .size(LabelSize::Small)
                                    .single_line()
                                    .truncate(),
                            )
                            .when(is_connecting, |element| {
                                element.child(
                                    Typography::new("connecting...")
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted),
                                )
                            }),
                    )
                    .end_slot(
                        h_flex()
                            .gap_0p5()
                            .when(is_connected, |element| {
                                element
                                    .child(
                                        IconButton::new(
                                            SharedString::from(format!("db-query-{connection_id}")),
                                            IconName::PlayFilled,
                                        )
                                        .icon_size(IconSize::XSmall)
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                this.open_query_tab(
                                                    connection_id,
                                                    None,
                                                    false,
                                                    window,
                                                    cx,
                                                );
                                            }),
                                        ),
                                    )
                                    .child(
                                        IconButton::new(
                                            SharedString::from(format!(
                                                "db-refresh-{connection_id}"
                                            )),
                                            IconName::RotateCw,
                                        )
                                        .icon_size(IconSize::XSmall)
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                this.connect_or_refresh(connection_id, cx);
                                            }),
                                        ),
                                    )
                                    .child(
                                        IconButton::new(
                                            SharedString::from(format!(
                                                "db-disconnect-{connection_id}"
                                            )),
                                            IconName::Disconnected,
                                        )
                                        .icon_size(IconSize::XSmall)
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                this.disconnect_connection(connection_id, cx);
                                            }),
                                        ),
                                    )
                            })
                            .child(
                                IconButton::new(
                                    SharedString::from(format!("db-delete-{connection_id}")),
                                    IconName::Trash,
                                )
                                .icon_size(IconSize::XSmall)
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.delete_connection(connection_id, cx);
                                    },
                                )),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.active_connections.contains_key(&connection_id) {
                            this.connect_or_refresh(connection_id, cx);
                        }
                    }));

            list_elements.push(connection_row.into_any_element());

            if let Some(active) = self.active_connections.get(&connection_id) {
                list_elements.extend(self.render_browser_nodes(
                    connection_id,
                    active,
                    &active.root_nodes,
                    1,
                    cx,
                ));
            }
        }

        v_flex()
            .key_context("DbPanel")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(panel_bg)
            .child(
                h_flex()
                    .w_full()
                    .px_2()
                    .py_1p5()
                    .justify_between()
                    .items_center()
                    .border_b_1()
                    .border_color(border_color)
                    .child(Typography::new("Databases").size(LabelSize::Small))
                    .child(
                        IconButton::new("db-add-connection", IconName::Plus)
                            .icon_size(IconSize::Small)
                            .on_click(cx.listener(|this, _, window, cx| {
                                if this.form.is_some() {
                                    this.form = None;
                                    cx.notify();
                                } else {
                                    this.open_new_connection_form(window, cx);
                                }
                            })),
                    ),
            )
            .when_some(form_element, |element, form| element.child(form))
            .when_some(self.status_message.clone(), |element, (message, is_error)| {
                element.child(
                    div()
                        .px_2()
                        .py_1()
                        .border_b_1()
                        .border_color(border_color)
                        .child(
                            Typography::new(message)
                                .size(LabelSize::XSmall)
                                .color(if is_error { Color::Error } else { Color::Muted }),
                        ),
                )
            })
            .child(
                v_flex()
                    .id("db-connections-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .when(list_elements.is_empty(), |element| {
                        element.p_3().child(
                            Typography::new("Click + to add a Postgres, MySQL, S3, Redis, MongoDB, or Oracle connection.")
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                    })
                    .children(list_elements),
            )
    }
}
