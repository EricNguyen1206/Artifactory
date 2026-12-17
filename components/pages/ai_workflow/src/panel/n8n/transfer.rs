use std::path::PathBuf;

use editor::Editor;
use gpui::{Context, Entity, IntoElement, ParentElement, Styled, Window, prelude::*, px};
use ui::{Button, ButtonStyle, LabelSize, Typography, prelude::*};
use workflow_core::GraphV2;

use super::{ShellEvent, WorkflowShell};
use crate::graph::{ImportReport, export_n8n, export_refusals, preview_import};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferMode {
    Import,
    Export,
    Upgrade,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransferOutcome {
    Info(String),
    Error(String),
}

pub struct Transfer {
    pub mode: TransferMode,
    pub(super) editor: Option<Entity<Editor>>,
    pub outcome: Option<TransferOutcome>,
    pub refused: Vec<String>,
    /// Bytes that passed preview; Import only enables for exactly this text.
    pub previewed: Option<Vec<u8>>,
    pub confirmable: bool,
}

impl WorkflowShell {
    pub fn open_transfer(&mut self, mode: TransferMode, cx: &mut Context<Self>) {
        let mut transfer = Transfer {
            mode,
            editor: self
                .transfer
                .as_mut()
                .and_then(|existing| existing.editor.take()),
            outcome: None,
            refused: Vec::new(),
            previewed: None,
            confirmable: false,
        };
        match mode {
            TransferMode::Export => match &self.current {
                None => {
                    transfer.outcome = Some(TransferOutcome::Error(
                        "Open a workflow before exporting.".into(),
                    ))
                }
                Some((_, graph)) => {
                    transfer.refused = export_refusals(graph);
                    transfer.outcome = Some(match export_n8n(graph) {
                        Ok(_) => TransferOutcome::Info(
                            "Export strips Wu metadata and credentials.".into(),
                        ),
                        Err(error) => TransferOutcome::Error(format!("{error:#}")),
                    });
                }
            },
            TransferMode::Upgrade => match &self.current {
                None if self.upgrade_without_open => cx.emit(ShellEvent::UpgradePreviewRequested),
                None => {
                    transfer.outcome = Some(TransferOutcome::Error(
                        "Open a workflow before upgrading.".into(),
                    ))
                }
                Some(_) => cx.emit(ShellEvent::UpgradePreviewRequested),
            },
            TransferMode::Import => {}
        }
        self.transfer = Some(transfer);
        self.sync_transfer_text = true;
        cx.notify();
    }

    /// A library with only legacy workflows has nothing open to upgrade; the owner supplies the file.
    pub fn open_upgrade_of_unopened_workflow(&mut self, cx: &mut Context<Self>) {
        self.upgrade_without_open = true;
        self.open_transfer(TransferMode::Upgrade, cx);
        self.upgrade_without_open = false;
    }

    pub fn transfer_outcome(&self) -> Option<&TransferOutcome> {
        self.transfer
            .as_ref()
            .and_then(|transfer| transfer.outcome.as_ref())
    }

    pub fn transfer_is_open(&self) -> bool {
        self.transfer.is_some()
    }

    pub fn close_transfer(&mut self, cx: &mut Context<Self>) {
        self.transfer = None;
        cx.notify();
    }

    /// The panel reports the result of a requested IO step back to the dialog.
    pub fn set_transfer_outcome(
        &mut self,
        outcome: TransferOutcome,
        confirmable: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(transfer) = &mut self.transfer {
            transfer.outcome = Some(outcome);
            transfer.confirmable = confirmable;
            cx.notify();
        }
    }

    pub fn set_current_workflow(
        &mut self,
        current: Option<(PathBuf, GraphV2)>,
        cx: &mut Context<Self>,
    ) {
        self.report = None;
        self.current = current;
        cx.notify();
    }

    /// Keeps Export in step with edits made in the detail panel.
    pub fn update_current_graph(&mut self, graph: GraphV2, cx: &mut Context<Self>) {
        if let Some((_, current)) = &mut self.current {
            *current = graph;
            cx.notify();
        }
    }

    pub fn set_import_report(&mut self, report: ImportReport, cx: &mut Context<Self>) {
        self.report = Some(report);
        cx.notify();
    }

    pub fn current_path(&self) -> Option<&PathBuf> {
        self.current.as_ref().map(|(path, _)| path)
    }

    fn transfer_text(&self, cx: &Context<Self>) -> String {
        self.transfer
            .as_ref()
            .and_then(|transfer| transfer.editor.as_ref())
            .map(|editor| editor.read(cx).text(cx))
            .unwrap_or_default()
    }

    pub fn preview_transfer(&mut self, cx: &mut Context<Self>) {
        let text = self.transfer_text(cx);
        let result = preview_import(text.as_bytes(), &self.catalog);
        let Some(transfer) = &mut self.transfer else {
            return;
        };
        transfer.previewed = None;
        transfer.outcome = Some(match result {
            Ok(preview) => {
                transfer.previewed = Some(text.into_bytes());
                TransferOutcome::Info(preview.summary())
            }
            Err(error) => TransferOutcome::Error(format!("Cannot import: {error:#}")),
        });
        cx.notify();
    }

    pub fn confirm_transfer(&mut self, cx: &mut Context<Self>) {
        let Some(transfer) = &self.transfer else {
            return;
        };
        match transfer.mode {
            TransferMode::Import => {
                // The text may have been edited after the preview; require a fresh one.
                if let Some(bytes) = transfer.previewed.clone()
                    && bytes == self.transfer_text(cx).into_bytes()
                {
                    cx.emit(ShellEvent::ImportConfirmed(bytes));
                } else {
                    self.preview_transfer(cx);
                }
            }
            TransferMode::Upgrade if transfer.confirmable => cx.emit(ShellEvent::UpgradeConfirmed),
            TransferMode::Upgrade | TransferMode::Export => {}
        }
    }

    pub(super) fn ensure_transfer_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(transfer) = &mut self.transfer else {
            return;
        };
        if transfer.mode == TransferMode::Upgrade {
            return;
        }
        let mode = transfer.mode;
        if transfer.editor.is_none() {
            let editor = cx.new(|cx| {
                let mut editor = Editor::multi_line(window, cx);
                editor.set_placeholder_text("Paste n8n workflow JSON", window, cx);
                editor
            });
            transfer.editor = Some(editor);
            self.sync_transfer_text = true;
        }
        if !std::mem::take(&mut self.sync_transfer_text) {
            return;
        }
        let Some(editor) = self
            .transfer
            .as_ref()
            .and_then(|transfer| transfer.editor.clone())
        else {
            return;
        };
        let exported = match (mode, &self.current) {
            (TransferMode::Export, Some((_, graph))) => Some(
                export_n8n(graph)
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                    .unwrap_or_default(),
            ),
            _ => None,
        };
        editor.update(cx, |editor, cx| {
            editor.set_read_only(mode == TransferMode::Export);
            editor.set_text(exported.unwrap_or_default(), window, cx);
        });
    }
}

pub(super) fn render_transfer(
    shell: &WorkflowShell,
    cx: &mut Context<WorkflowShell>,
) -> Option<impl IntoElement> {
    let transfer = shell.transfer.as_ref()?;
    let colors = cx.theme().colors();
    let mode = transfer.mode;
    let title = match mode {
        TransferMode::Import => "Import n8n workflow",
        TransferMode::Export => "Export n8n workflow",
        TransferMode::Upgrade => "Upgrade to n8n format",
    };
    let (message, message_color) = match &transfer.outcome {
        Some(TransferOutcome::Info(text)) => (text.clone(), Color::Success),
        Some(TransferOutcome::Error(text)) => (text.clone(), Color::Error),
        None => (String::new(), Color::Muted),
    };
    Some(
        v_flex()
            .id("transfer-dialog")
            .w(px(420.0))
            .h_full()
            .p_2()
            .gap_2()
            .border_l_1()
            .border_color(colors.border)
            .child(Typography::new(title).size(LabelSize::Small))
            .when(mode == TransferMode::Import, |this| {
                this.child(
                    Typography::new("Paste an n8n .json below (file picking is not available here).")
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
            })
            .when(mode == TransferMode::Upgrade, |this| {
                this.child(
                    Typography::new(
                        "The workflow is rewritten in n8n form after a backup. Wu-only items refuse the upgrade.",
                    )
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
                )
            })
            .when_some(
                transfer.editor.clone().filter(|_| mode != TransferMode::Upgrade),
                |this, editor| {
                    this.child(
                        div()
                            .h(px(240.0))
                            .p_1()
                            .border_1()
                            .border_color(colors.border_focused)
                            .overflow_hidden()
                            .child(editor),
                    )
                },
            )
            .when(!message.is_empty(), |this| {
                this.child(
                    Typography::new(message)
                        .size(LabelSize::XSmall)
                        .color(message_color),
                )
            })
            .when(!transfer.refused.is_empty(), |this| {
                this.child(
                    Typography::new("Not exportable to n8n:")
                        .size(LabelSize::XSmall)
                        .color(Color::Warning),
                )
                .children(transfer.refused.iter().map(|item| {
                    Typography::new(item.clone())
                        .size(LabelSize::XSmall)
                        .color(Color::Muted)
                }))
            })
            .child(
                h_flex()
                    .gap_2()
                    .when(mode == TransferMode::Import, |this| {
                        this.child(
                            Button::new("transfer-preview", "Preview")
                                .on_click(cx.listener(|shell, _, _, cx| shell.preview_transfer(cx))),
                        )
                        .child(
                            Button::new("transfer-import", "Import")
                                .style(ButtonStyle::Filled)
                                .disabled(transfer.previewed.is_none())
                                .on_click(cx.listener(|shell, _, _, cx| shell.confirm_transfer(cx))),
                        )
                    })
                    .when(mode == TransferMode::Upgrade, |this| {
                        this.child(
                            Button::new("transfer-upgrade", "Upgrade")
                                .style(ButtonStyle::Filled)
                                .disabled(!transfer.confirmable)
                                .on_click(cx.listener(|shell, _, _, cx| shell.confirm_transfer(cx))),
                        )
                    })
                    .when(mode == TransferMode::Export, |this| {
                        this.child(
                            Button::new("transfer-copy", "Copy")
                                .disabled(!transfer.refused.is_empty() || shell.current.is_none())
                                .on_click(cx.listener(|shell, _, _, cx| {
                                    let text = shell.transfer_text(cx);
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                                })),
                        )
                    })
                    .child(
                        Button::new("transfer-close", "Close")
                            .on_click(cx.listener(|shell, _, _, cx| shell.close_transfer(cx))),
                    ),
            ),
    )
}

pub(super) fn report_badge(report: &ImportReport) -> Option<String> {
    match report {
        ImportReport::Ok => None,
        ImportReport::Unresolved(ids) => Some(format!(
            "{} unresolved node(s): {}",
            ids.len(),
            ids.join(", ")
        )),
        ImportReport::Blocked(ids) => Some(format!(
            "Branches blocked by unresolved nodes: {}",
            ids.join(", ")
        )),
        ImportReport::Loops { loops, .. } => Some(format!(
            "Blocked, {}: {}",
            workflow_core::validation::LOOP_BLOCKED_REASON,
            loops.join(", ")
        )),
    }
}

#[cfg(test)]
mod report_tests {
    use super::*;

    #[test]
    fn loop_reports_carry_the_blocked_reason() {
        let badge = report_badge(&ImportReport::Loops {
            loops: vec!["b".into()],
            blocked: vec!["body".into()],
        });
        assert_eq!(
            badge.as_deref(),
            Some("Blocked, loops over batches are not supported yet: b")
        );
    }
}
