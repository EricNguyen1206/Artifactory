use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use chrono::Utc;
use editor::Editor;
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, IntoElement,
    ParentElement, Render, SharedString, Styled, Task, UniformListScrollHandle, Window, div, px,
    uniform_list,
};
use gpui_tokio::Tokio;
use ui::{
    Button, ButtonStyle, Color, Icon, IconName, IconSize, LabelSize, ListItem, ListItemSpacing,
    Typography, prelude::*,
};
use uuid::Uuid;
use workspace::item::{Item, ItemEvent};

use crate::RunQuery;
use crate::connection::ConnectionConfig;
use crate::driver::{DEFAULT_MAX_ROWS, DatabaseDriver, QueryExecution, QueryResult};
use crate::export::{ExportFormat, default_exports_dir, write_export_file};
use crate::history::{QueryHistoryEntry, default_history_path, load_history, record_query};

const MAX_ROWS_PRESETS: [usize; 3] = [100, DEFAULT_MAX_ROWS, 2000];

pub struct QueryView {
    connection_id: Uuid,
    connection_name: SharedString,
    connection_badge: SharedString,
    driver: Arc<dyn DatabaseDriver>,
    query_editor: Entity<Editor>,
    max_rows: usize,
    is_running: bool,
    running_task: Option<Task<()>>,
    last_execution: Option<QueryExecution>,
    last_error: Option<SharedString>,
    notice_message: Option<SharedString>,
    show_history: bool,
    history_path: PathBuf,
    history_entries: Vec<QueryHistoryEntry>,
    result_scroll_handle: UniformListScrollHandle,
    focus_handle: FocusHandle,
}

impl QueryView {
    pub fn new(
        config: &ConnectionConfig,
        driver: Arc<dyn DatabaseDriver>,
        initial_query: Option<String>,
        auto_run: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let placeholder = config.kind.default_query_placeholder();
        let query_editor = cx.new(|cx| {
            let mut editor = Editor::multi_line(window, cx);
            editor.set_placeholder_text(placeholder, window, cx);
            if let Some(ref query) = initial_query {
                editor.set_text(query.clone(), window, cx);
            }
            editor
        });

        let history_path = default_history_path();
        let connection_id = config.id;
        let history_entries = load_history(&history_path)
            .unwrap_or_default()
            .into_iter()
            .filter(|entry| entry.connection_id == connection_id)
            .collect();

        let mut view = Self {
            connection_id,
            connection_name: SharedString::from(config.name.clone()),
            connection_badge: SharedString::from(config.kind.short_badge()),
            driver,
            query_editor,
            max_rows: DEFAULT_MAX_ROWS,
            is_running: false,
            running_task: None,
            last_execution: None,
            last_error: None,
            notice_message: None,
            show_history: false,
            history_path,
            history_entries,
            result_scroll_handle: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
        };

        if auto_run
            && initial_query
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty())
        {
            view.execute_current_query(cx);
        }

        view
    }

    pub fn execute_current_query(&mut self, cx: &mut Context<Self>) {
        let query_text = self.query_editor.read(cx).text(cx);
        let trimmed_query = query_text.trim().to_string();
        if trimmed_query.is_empty() {
            self.last_error = Some(SharedString::from("Query is empty."));
            cx.notify();
            return;
        }

        self.is_running = true;
        self.last_error = None;
        self.notice_message = None;
        let driver = self.driver.clone();
        let max_rows = self.max_rows;
        let started_at = Instant::now();

        let query_for_exec = trimmed_query.clone();
        let tokio_task = Tokio::spawn_result(cx, async move {
            driver.execute(&query_for_exec, max_rows).await
        });

        self.running_task = Some(cx.spawn(async move |this, cx| {
            let execution_result = tokio_task.await;
            if let Err(error) = this.update(cx, |view, cx| {
                view.is_running = false;
                view.running_task = None;
                let (succeeded, elapsed_ms) = match execution_result {
                    Ok(execution) => {
                        let millis = execution.elapsed.as_millis() as u64;
                        view.last_execution = Some(execution);
                        view.last_error = None;
                        (true, millis)
                    }
                    Err(err) => {
                        view.last_error = Some(SharedString::from(format!("{err:#}")));
                        (false, started_at.elapsed().as_millis() as u64)
                    }
                };

                let entry = QueryHistoryEntry {
                    connection_id: view.connection_id,
                    connection_name: view.connection_name.to_string(),
                    query: trimmed_query,
                    executed_at: Utc::now(),
                    elapsed_ms,
                    succeeded,
                };
                match record_query(&view.history_path, entry) {
                    Ok(all_entries) => {
                        view.history_entries = all_entries
                            .into_iter()
                            .filter(|item| item.connection_id == view.connection_id)
                            .collect();
                    }
                    Err(history_err) => {
                        log::warn!("failed to record DB query history: {history_err:#}");
                    }
                }

                cx.notify();
            }) {
                log::warn!("failed to update query view after execution: {error:#}");
            }
        }));
        cx.notify();
    }

    pub fn cancel_query(&mut self, cx: &mut Context<Self>) {
        self.running_task = None;
        self.is_running = false;
        self.last_error = Some(SharedString::from("Query cancelled."));
        cx.notify();
    }

    fn cycle_max_rows(&mut self, cx: &mut Context<Self>) {
        let current_index = MAX_ROWS_PRESETS
            .iter()
            .position(|&preset| preset == self.max_rows)
            .unwrap_or(1);
        let next_index = (current_index + 1) % MAX_ROWS_PRESETS.len();
        self.max_rows = MAX_ROWS_PRESETS[next_index];
        cx.notify();
    }

    fn export_current_result(&mut self, format: ExportFormat, cx: &mut Context<Self>) {
        let Some(execution) = self.last_execution.as_ref() else {
            return;
        };
        let exports_dir = default_exports_dir();
        match write_export_file(
            &exports_dir,
            self.connection_name.as_ref(),
            format,
            &execution.result,
        ) {
            Ok(saved_path) => {
                self.notice_message = Some(SharedString::from(format!(
                    "Exported to {}",
                    saved_path.display()
                )));
            }
            Err(error) => {
                self.last_error = Some(SharedString::from(format!("Export failed: {error:#}")));
            }
        }
        cx.notify();
    }

    fn render_history_drawer(&self, cx: &mut Context<Self>) -> AnyElement {
        let border_color = cx.theme().colors().border;
        let surface_bg = cx.theme().colors().surface_background;

        v_flex()
            .w_full()
            .max_h(px(160.0))
            .bg(surface_bg)
            .border_b_1()
            .border_color(border_color)
            .child(
                v_flex()
                    .id("db-query-history-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .when(self.history_entries.is_empty(), |element| {
                        element.p_2().child(
                            Typography::new("No query history for this connection yet.")
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        )
                    })
                    .children(
                        self.history_entries
                            .iter()
                            .enumerate()
                            .map(|(index, entry)| {
                                let query_text = entry.query.clone();
                                let preview = entry
                                    .query
                                    .lines()
                                    .next()
                                    .unwrap_or_default()
                                    .trim()
                                    .to_string();
                                let meta = format!("{} ms", entry.elapsed_ms);
                                let status_color = if entry.succeeded {
                                    Color::Success
                                } else {
                                    Color::Error
                                };

                                ListItem::new(SharedString::from(format!("db-history-{index}")))
                                    .spacing(ListItemSpacing::Dense)
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .justify_between()
                                            .gap_2()
                                            .overflow_hidden()
                                            .child(
                                                Typography::new(preview)
                                                    .size(LabelSize::XSmall)
                                                    .single_line()
                                                    .truncate(),
                                            )
                                            .child(
                                                Typography::new(meta)
                                                    .size(LabelSize::XSmall)
                                                    .color(status_color),
                                            ),
                                    )
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.query_editor.update(cx, |editor, cx| {
                                            editor.set_text(query_text.clone(), window, cx);
                                        });
                                        this.show_history = false;
                                        cx.notify();
                                    }))
                            }),
                    ),
            )
            .into_any_element()
    }

    fn render_table_rows(
        &mut self,
        range: Range<usize>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(execution) = self.last_execution.as_ref() else {
            return Vec::new();
        };
        let border_color = cx.theme().colors().border_variant;
        let striped_bg = cx.theme().colors().element_background.opacity(0.35);

        match &execution.result {
            QueryResult::Table { rows, .. } => range
                .filter_map(|row_index| {
                    let row = rows.get(row_index)?;
                    let is_odd = row_index % 2 == 1;
                    Some(
                        h_flex()
                            .id(("db-row", row_index))
                            .w_full()
                            .h(px(26.0))
                            .border_b_1()
                            .border_color(border_color)
                            .when(is_odd, |element| element.bg(striped_bg))
                            .children(row.iter().enumerate().map(|(col_index, cell)| {
                                div()
                                    .id(("db-cell", row_index * 1024 + col_index))
                                    .w(px(180.0))
                                    .flex_shrink_0()
                                    .px_2()
                                    .overflow_hidden()
                                    .border_r_1()
                                    .border_color(border_color)
                                    .child(
                                        Typography::new(cell.clone())
                                            .size(LabelSize::Small)
                                            .single_line()
                                            .truncate(),
                                    )
                            }))
                            .into_any_element(),
                    )
                })
                .collect(),
            QueryResult::Objects(objects) => range
                .filter_map(|row_index| {
                    let entry = objects.get(row_index)?;
                    let is_odd = row_index % 2 == 1;
                    let kind_label = if entry.is_prefix { "DIR" } else { "OBJ" };
                    Some(
                        h_flex()
                            .id(("s3-row", row_index))
                            .w_full()
                            .h(px(26.0))
                            .border_b_1()
                            .border_color(border_color)
                            .when(is_odd, |element| element.bg(striped_bg))
                            .child(
                                div().w(px(56.0)).flex_shrink_0().px_2().child(
                                    Typography::new(kind_label)
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted),
                                ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(240.0))
                                    .px_2()
                                    .overflow_hidden()
                                    .child(
                                        Typography::new(entry.key.clone())
                                            .size(LabelSize::Small)
                                            .single_line()
                                            .truncate(),
                                    ),
                            )
                            .child(
                                div().w(px(110.0)).flex_shrink_0().px_2().child(
                                    Typography::new(format_byte_size(entry.size))
                                        .size(LabelSize::Small)
                                        .color(Color::Muted),
                                ),
                            )
                            .child(
                                div()
                                    .w(px(200.0))
                                    .flex_shrink_0()
                                    .px_2()
                                    .overflow_hidden()
                                    .child(
                                        Typography::new(entry.last_modified.clone())
                                            .size(LabelSize::Small)
                                            .color(Color::Muted)
                                            .single_line()
                                            .truncate(),
                                    ),
                            )
                            .into_any_element(),
                    )
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    fn render_results(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if let Some(error_message) = self.last_error.clone() {
            return v_flex()
                .p_3()
                .gap_1()
                .child(
                    Typography::new("Query Error")
                        .size(LabelSize::Small)
                        .color(Color::Error),
                )
                .child(
                    div()
                        .p_2()
                        .rounded_md()
                        .bg(cx.theme().status().error_background)
                        .border_1()
                        .border_color(cx.theme().status().error_border)
                        .child(Typography::new(error_message).size(LabelSize::Small)),
                )
                .into_any_element();
        }

        let Some(execution) = self.last_execution.as_ref() else {
            return v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .child(
                    Typography::new("Press Run (or Cmd/Ctrl+Enter) to execute query")
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .into_any_element();
        };

        let border_color = cx.theme().colors().border;
        let header_bg = cx.theme().colors().surface_background;

        match &execution.result {
            QueryResult::Table {
                columns,
                rows,
                truncated,
            } => {
                let row_count = rows.len();
                let columns = columns.clone();
                let truncated = *truncated;
                let scroll_handle = self.result_scroll_handle.clone();

                v_flex()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .w_full()
                            .h(px(28.0))
                            .bg(header_bg)
                            .border_b_1()
                            .border_color(border_color)
                            .children(columns.iter().enumerate().map(|(index, column_name)| {
                                div()
                                    .id(("db-col", index))
                                    .w(px(180.0))
                                    .flex_shrink_0()
                                    .px_2()
                                    .overflow_hidden()
                                    .border_r_1()
                                    .border_color(border_color)
                                    .child(
                                        Typography::new(column_name.clone())
                                            .size(LabelSize::Small)
                                            .color(Color::Accent)
                                            .single_line()
                                            .truncate(),
                                    )
                            })),
                    )
                    .child(
                        div().flex_1().min_h_0().w_full().child(
                            uniform_list(
                                "db-query-result-table",
                                row_count,
                                cx.processor(Self::render_table_rows),
                            )
                            .size_full()
                            .track_scroll(&scroll_handle),
                        ),
                    )
                    .when(truncated, |element| {
                        element.child(
                            div()
                                .px_2()
                                .py_1()
                                .bg(header_bg)
                                .border_t_1()
                                .border_color(border_color)
                                .child(
                                    Typography::new(format!(
                                        "Result truncated at {} rows for performance.",
                                        self.max_rows
                                    ))
                                    .size(LabelSize::XSmall)
                                    .color(Color::Warning),
                                ),
                        )
                    })
                    .into_any_element()
            }
            QueryResult::Objects(objects) => {
                let object_count = objects.len();
                let scroll_handle = self.result_scroll_handle.clone();
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .w_full()
                            .h(px(28.0))
                            .bg(header_bg)
                            .border_b_1()
                            .border_color(border_color)
                            .child(
                                div().w(px(56.0)).flex_shrink_0().px_2().child(
                                    Typography::new("Type")
                                        .size(LabelSize::Small)
                                        .color(Color::Accent),
                                ),
                            )
                            .child(
                                div().flex_1().min_w(px(240.0)).px_2().child(
                                    Typography::new("Key")
                                        .size(LabelSize::Small)
                                        .color(Color::Accent),
                                ),
                            )
                            .child(
                                div().w(px(110.0)).flex_shrink_0().px_2().child(
                                    Typography::new("Size")
                                        .size(LabelSize::Small)
                                        .color(Color::Accent),
                                ),
                            )
                            .child(
                                div().w(px(200.0)).flex_shrink_0().px_2().child(
                                    Typography::new("Last Modified")
                                        .size(LabelSize::Small)
                                        .color(Color::Accent),
                                ),
                            ),
                    )
                    .child(
                        div().flex_1().min_h_0().w_full().child(
                            uniform_list(
                                "s3-objects-list",
                                object_count,
                                cx.processor(Self::render_table_rows),
                            )
                            .size_full()
                            .track_scroll(&scroll_handle),
                        ),
                    )
                    .into_any_element()
            }
            QueryResult::Json(value) => {
                let pretty =
                    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string());
                div()
                    .id("db-json-result")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_3()
                    .child(Typography::new(pretty).size(LabelSize::Small))
                    .into_any_element()
            }
            QueryResult::Text(text) => div()
                .id("db-text-result")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p_3()
                .child(Typography::new(text.clone()).size(LabelSize::Small))
                .into_any_element(),
            QueryResult::AffectedRows(affected) => v_flex()
                .p_3()
                .child(
                    Typography::new(format!("Query OK — {affected} row(s) affected."))
                        .size(LabelSize::Small)
                        .color(Color::Success),
                )
                .into_any_element(),
        }
    }
}

impl EventEmitter<ItemEvent> for QueryView {}

impl Focusable for QueryView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.query_editor.read(cx).focus_handle(cx)
    }
}

impl Item for QueryView {
    type Event = ItemEvent;

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        SharedString::from(format!("{} Query", self.connection_name))
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::Table).size(IconSize::Small))
    }

    fn show_toolbar(&self) -> bool {
        false
    }

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(ItemEvent)) {
        f(*event);
    }
}

impl Render for QueryView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border_color = cx.theme().colors().border;
        let toolbar_bg = cx.theme().colors().toolbar_background;
        let editor_bg = cx.theme().colors().editor_background;

        let stats_text = self.last_execution.as_ref().map(|execution| {
            format!(
                "{} row(s) • {} ms",
                execution.result.row_count(),
                execution.elapsed.as_millis()
            )
        });
        let has_result = self.last_execution.is_some();
        let history_drawer = if self.show_history {
            Some(self.render_history_drawer(cx))
        } else {
            None
        };

        v_flex()
            .key_context("DbQueryView")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &RunQuery, _, cx| {
                this.execute_current_query(cx);
            }))
            .size_full()
            .bg(editor_bg)
            .child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .gap_2()
                    .justify_between()
                    .bg(toolbar_bg)
                    .border_b_1()
                    .border_color(border_color)
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(cx.theme().colors().element_background)
                                    .child(
                                        Typography::new(self.connection_badge.clone())
                                            .size(LabelSize::XSmall)
                                            .color(Color::Accent),
                                    ),
                            )
                            .child(
                                Typography::new(self.connection_name.clone())
                                    .size(LabelSize::Small),
                            )
                            .when_some(stats_text, |element, stats| {
                                element.child(
                                    Typography::new(stats)
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(
                                Button::new("db-max-rows", format!("Limit: {}", self.max_rows))
                                    .style(ButtonStyle::Subtle)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.cycle_max_rows(cx);
                                    })),
                            )
                            .child(
                                Button::new("db-history-toggle", "History")
                                    .style(if self.show_history {
                                        ButtonStyle::Filled
                                    } else {
                                        ButtonStyle::Subtle
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_history = !this.show_history;
                                        cx.notify();
                                    })),
                            )
                            .when(has_result, |element| {
                                element
                                    .child(
                                        Button::new("db-export-csv", "CSV")
                                            .style(ButtonStyle::Subtle)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.export_current_result(ExportFormat::Csv, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("db-export-json", "JSON")
                                            .style(ButtonStyle::Subtle)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.export_current_result(ExportFormat::Json, cx);
                                            })),
                                    )
                            })
                            .when(self.is_running, |element| {
                                element.child(
                                    Button::new("cancel-db-query", "Cancel")
                                        .style(ButtonStyle::Subtle)
                                        .color(Color::Error)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.cancel_query(cx);
                                        })),
                                )
                            })
                            .child(
                                Button::new("run-db-query", "Run")
                                    .style(ButtonStyle::Filled)
                                    .start_icon(
                                        Icon::new(IconName::PlayFilled).size(IconSize::XSmall),
                                    )
                                    .disabled(self.is_running)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.execute_current_query(cx);
                                    })),
                            ),
                    ),
            )
            .when_some(self.notice_message.clone(), |element, notice| {
                element.child(
                    div()
                        .px_3()
                        .py_1()
                        .bg(toolbar_bg)
                        .border_b_1()
                        .border_color(border_color)
                        .child(
                            Typography::new(notice)
                                .size(LabelSize::XSmall)
                                .color(Color::Success),
                        ),
                )
            })
            .when_some(history_drawer, |element, drawer| element.child(drawer))
            .child(
                div()
                    .w_full()
                    .h(px(160.0))
                    .flex_shrink_0()
                    .p_2()
                    .border_b_1()
                    .border_color(border_color)
                    .child(self.query_editor.clone()),
            )
            .child(self.render_results(cx))
    }
}

fn format_byte_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;

    let value = bytes as f64;
    if value >= GB {
        format!("{:.2} GB", value / GB)
    } else if value >= MB {
        format!("{:.2} MB", value / MB)
    } else if value >= KB {
        format!("{:.1} KB", value / KB)
    } else {
        format!("{bytes} B")
    }
}
