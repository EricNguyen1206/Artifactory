use agent_harness::{
    AcpHarness, CancellationToken, ClaudeHarness, CodexHarness, Harness, HarnessId,
    OpencodeHarness, PermissionMode, ReasoningLevel, RunControls, RunRequest, SkillRef, Steer,
};
use anyhow::{Context as _, Result};
use regex::Regex;
use std::{path::Path, sync::Arc};
use tokio::sync::{mpsc, oneshot, watch};
use workflow_core::ConditionOperator;

pub fn create_harness(harness_id: HarnessId) -> Arc<dyn Harness> {
    match harness_id {
        HarnessId::ClaudeCode => Arc::new(ClaudeHarness::new()),
        HarnessId::Codex => Arc::new(CodexHarness::new()),
        HarnessId::Opencode => Arc::new(OpencodeHarness::new()),
        HarnessId::Antigravity => {
            Arc::new(AcpHarness::new(&agent_harness::antigravity::ANTIGRAVITY))
        }
    }
}

pub fn skill_path(
    skills: impl IntoIterator<Item = agent_harness::Skill>,
    name: &str,
) -> Option<String> {
    skills
        .into_iter()
        .find(|skill| skill.name.eq_ignore_ascii_case(name))
        .and_then(|skill| skill.path)
        .filter(|path| !path.trim().is_empty())
}

pub fn context_section(id: &str, label: &str, text: &str) -> String {
    format!("### Context from {label} ({id})\n{text}")
}

pub fn request(
    model: Option<&str>,
    reasoning: Option<ReasoningLevel>,
    permission: PermissionMode,
    skills: Vec<SkillRef>,
    effective_context: &str,
    interpolated_prompt: &str,
    cwd: &Path,
) -> RunRequest {
    let full_prompt = if effective_context.is_empty() {
        interpolated_prompt.to_string()
    } else if interpolated_prompt.is_empty() {
        effective_context.to_string()
    } else {
        format!("{effective_context}\n\n{interpolated_prompt}")
    };

    RunRequest {
        prompt: full_prompt,
        model: model.map(str::to_string),
        reasoning,
        model_options: serde_json::Map::new(),
        cwd: cwd.to_string_lossy().into_owned(),
        permission,
        resume: None,
        fork: None,
        attachments: Vec::new(),
        skills,
        auto_compact_tokens: None,
        chrome: false,
        drop_prompt: None,
        ephemeral: true,
    }
}

pub struct Senders {
    _steering: mpsc::Sender<Steer>,
    _permission: watch::Sender<PermissionMode>,
}

pub fn controls(permission: PermissionMode, cancel: CancellationToken) -> (RunControls, Senders) {
    let (steering_sender, steering_receiver) = mpsc::channel(8);
    let (permission_sender, permission_receiver) = watch::channel(permission);
    let controls = RunControls {
        request_input: Box::new(|_questions| {
            let (_sender, receiver) = oneshot::channel();
            receiver
        }),
        steering: steering_receiver,
        interrupt: cancel,
        permission: permission_receiver,
    };

    (
        controls,
        Senders {
            _steering: steering_sender,
            _permission: permission_sender,
        },
    )
}

pub fn interpolate<'a>(template: &str, mut output: impl FnMut(&str) -> Option<&'a str>) -> String {
    let mut result = String::with_capacity(template.len());
    let mut remaining = template;

    while let Some(open_index) = remaining.find("{{") {
        result.push_str(&remaining[..open_index]);
        let after_open = &remaining[open_index + 2..];
        let Some(close_index) = after_open.find("}}") else {
            result.push_str(&remaining[open_index..]);
            return result;
        };

        let expression = after_open[..close_index].trim();
        if let Some(node_id) = expression.strip_suffix(".output")
            && !node_id.is_empty()
            && !node_id.contains('{')
            && !node_id.contains('}')
        {
            if let Some(output) = output(node_id) {
                result.push_str(output);
            }
        } else {
            result.push_str(&remaining[open_index..open_index + 2 + close_index + 2]);
        }

        remaining = &after_open[close_index + 2..];
    }

    result.push_str(remaining);
    result
}

pub fn evaluate_condition(operator: ConditionOperator, pattern: &str, input: &str) -> Result<bool> {
    match operator {
        ConditionOperator::Contains => Ok(input.contains(pattern)),
        ConditionOperator::NotContains => Ok(!input.contains(pattern)),
        ConditionOperator::MatchesRegex => {
            let expression = Regex::new(pattern)
                .with_context(|| format!("invalid condition regex pattern: {pattern}"))?;
            Ok(expression.is_match(input))
        }
        ConditionOperator::Always => Ok(true),
    }
}
