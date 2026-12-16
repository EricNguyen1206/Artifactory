use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use agent_harness::{HarnessId, PermissionMode, ReasoningLevel};
use anyhow::{Context, Result, ensure};
use extension_host::WorkflowNodeSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use workflow_core::{
    Catalog, ExecutionPolicy, Node as NodeV2, NodeKind, Port, PortDirection, PortType,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Profile {
    Personal,
    Company,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct WorkspaceBinding {
    root: PathBuf,
    kind: Profile,
    profile: Uuid,
    workspace: Uuid,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    Trigger,
    Action,
    Decision,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Template {
    pub name: String,
    pub shape: Shape,
    pub icon: String,
    pub color: String,
    pub prompt: String,
    pub ports: Vec<Port>,
    pub worker: Option<Uuid>,
    pub mode: ExecutionPolicy,
    pub harness: HarnessId,
    pub model: Option<String>,
    pub reasoning: Option<ReasoningLevel>,
    pub permission: PermissionMode,
}

impl Default for Template {
    fn default() -> Self {
        Self {
            name: String::new(),
            shape: Shape::Action,
            icon: "✦".into(),
            color: "#a267ff".into(),
            prompt: String::new(),
            worker: None,
            mode: ExecutionPolicy::Automatic,
            harness: HarnessId::Codex,
            model: None,
            reasoning: None,
            permission: PermissionMode::ReadOnly,
            ports: vec![
                Port {
                    name: "in".into(),
                    direction: PortDirection::Input,
                    kind: PortType::Flow,
                    required: false,
                },
                Port {
                    name: "out".into(),
                    direction: PortDirection::Output,
                    kind: PortType::Flow,
                    required: false,
                },
                Port {
                    name: "output".into(),
                    direction: PortDirection::Output,
                    kind: PortType::Text,
                    required: false,
                },
            ],
        }
    }
}

impl Template {
    pub fn from_node(node: &NodeV2) -> Result<Self> {
        let mut draft = Self {
            name: node.label.clone(),
            ports: node.ports.clone(),
            worker: node.worker,
            mode: node.policy,
            ..Default::default()
        };
        let config = &node.configuration;
        ensure!(
            config.get("type").and_then(|value| value.as_str()) == Some("harness_step"),
            "Choose an agent to save as a reusable node"
        );
        for (name, target) in [
            ("prompt", &mut draft.prompt),
            ("icon", &mut draft.icon),
            ("color", &mut draft.color),
        ] {
            if let Some(value) = config.get(name).and_then(|value| value.as_str()) {
                *target = value.into();
            }
        }
        if let Some(value) = config.get("shape") {
            draft.shape = serde_json::from_value(value.clone())?;
        }
        if let Some(value) = config.get("harness") {
            draft.harness = serde_json::from_value(value.clone())?;
        }
        if let Some(value) = config.get("permission") {
            draft.permission = serde_json::from_value(value.clone())?;
        }
        draft.model = serde_json::from_value(config["model"].clone())?;
        draft.reasoning = serde_json::from_value(config["reasoning"].clone())?;
        Ok(draft)
    }

    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            !self.name.trim().is_empty() && self.name.chars().count() <= 40,
            "Use a name of 1–40 characters"
        );
        ensure!(
            !self.icon.trim().is_empty()
                && self.icon.chars().count() <= 8
                && self.color.len() == 7
                && self
                    .color
                    .strip_prefix('#')
                    .is_some_and(|hex| hex.bytes().all(|byte| byte.is_ascii_hexdigit())),
            "Choose an icon and a #RRGGBB color"
        );
        ensure!(
            self.worker.is_none_or(|id| !id.is_nil())
                && self.permission != PermissionMode::FullAccess,
            "Choose a valid worker and restricted tool access"
        );
        ensure!(
            !self.ports.is_empty()
                && self.ports.iter().all(|port| {
                    port.name.trim() == port.name
                        && (!port.required
                            || port.direction == PortDirection::Input
                                && port.kind != PortType::Flow)
                        && !matches!(&port.kind, PortType::Artifact(kind) if kind.trim().is_empty())
                }),
            "Use named ports with valid types. Only data inputs may be required"
        );
        Catalog::default().register("template", 1, self.ports.clone())?;
        Self::validate_text(&serde_json::to_string(self)?)
    }

    fn validate_text(text: &str) -> Result<()> {
        ensure!(text.len() <= 65536, "Template exceeds 64 KiB");
        ensure!(
            !workflow_runtime::contains_s3_credentials(text),
            "Use a registered S3 reference instead of credentials"
        );
        let compact: String = text
            .to_ascii_lowercase()
            .chars()
            .filter(|character| !character.is_whitespace() && !matches!(character, '"' | '\\'))
            .collect();
        ensure!(
            ![
                "bearer",
                "cookie:",
                "x-auth:",
                "x-auth-token:",
                "authorization:",
                "authorization=",
                "privatekey-----",
                "ghp_",
                "github_pat_",
                "akia",
                "xoxb-"
            ]
            .iter()
            .any(|pattern| compact.contains(pattern))
                && !text
                    .to_ascii_lowercase()
                    .split("basic ")
                    .skip(1)
                    .any(|rest| {
                        let length = rest
                            .bytes()
                            .take_while(|byte| {
                                byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'=')
                            })
                            .count();
                        length >= 12
                    })
                && !text
                    .to_ascii_lowercase()
                    .split(|character: char| !character.is_ascii_alphanumeric()
                        && !matches!(character, '-' | '_'))
                    .any(|word| word.starts_with("sk-") && word.len() > 12)
                && ![
                    "password",
                    "secret",
                    "token",
                    "api_key",
                    "api-key",
                    "apikey",
                    "access_key"
                ]
                .iter()
                .any(|key| compact.contains(&format!("{key}="))
                    || compact.contains(&format!("{key}:")))
                && !compact.split("://").skip(1).any(|tail| tail
                    .split('/')
                    .next()
                    .is_some_and(|host| host.contains('@'))),
            "Remove credentials before saving a reusable node"
        );
        Ok(())
    }

    fn instance(&self, node_type: String, version: u32) -> Result<NodeV2> {
        self.validate()?;
        let mut configuration = serde_json::to_value(NodeKind::HarnessStep {
            prompt: self.prompt.clone(),
            harness: self.harness,
            model: self.model.clone(),
            reasoning: self.reasoning,
            permission: self.permission,
        })?;
        configuration["shape"] = serde_json::to_value(&self.shape)?;
        configuration["icon"] = self.icon.clone().into();
        configuration["color"] = self.color.clone().into();
        Ok(NodeV2 {
            id: Uuid::new_v4().to_string(),
            label: self.name.clone(),
            node_type,
            version,
            type_version: 1.0,
            parameters: serde_json::json!({}),
            on_error: Default::default(),
            retry_on_fail: false,
            always_output_data: false,
            credential: None,
            configuration,
            x: 0.,
            y: 0.,
            ports: self.ports.clone(),
            bindings: Default::default(),
            worker: self.worker,
            policy: self.mode,
            source: None,
        })
    }
}

pub fn preset(schema: &WorkflowNodeSchema) -> Result<NodeV2> {
    let mut draft = Template {
        name: schema.label.clone(),
        ports: schema.ports.clone(),
        shape: match schema.id.as_str() {
            "start" => Shape::Trigger,
            "decision" | "approval" | "decider" => Shape::Decision,
            _ => Shape::Action,
        },
        ..Default::default()
    };
    if matches!(
        schema.id.as_str(),
        "approval" | "publish" | "aws-deploy" | "deployer"
    ) {
        draft.mode = ExecutionPolicy::Approval;
    }
    if schema.category == "actor" {
        draft.prompt = format!("Act as {}. Complete the assigned task.", schema.label);
    }
    let mut node = draft.instance(schema.id.clone(), 1)?;
    if schema.id == "context-bucket" {
        use workflow_core::Binding;
        node.configuration = serde_json::json!({"type":"context-bucket","task":"","thread":""});
        node.bindings.insert("iteration".into(), Binding::Iteration);
    } else if matches!(schema.id.as_str(), "frontend" | "backend") {
        node.configuration = serde_json::json!({"type":schema.id});
    } else if matches!(schema.id.as_str(), "document" | "voiceover" | "music") {
        node.configuration = serde_json::json!({"type":schema.id,"path":""});
    } else if schema.category != "actor" {
        node.configuration = serde_json::json!({"type":schema.id,"shape":draft.shape});
    }
    Ok(node)
}

pub(crate) fn bind_context(node: &mut NodeV2, task: String, thread: String) -> Result<()> {
    use workflow_core::Binding;
    Template::validate_text(&format!("{task} {thread}"))?;
    for (key, text, binding) in [
        ("task", task, Binding::Task),
        ("thread", thread, Binding::ThreadSummary),
    ] {
        if text.trim().is_empty() {
            node.bindings.remove(key);
        } else {
            node.bindings.insert(key.into(), binding);
        }
        node.configuration[key] = text.into();
    }
    Ok(())
}

pub fn native_actor(node: &NodeV2) -> Result<NodeV2> {
    let draft = Template::from_node(node)?;
    draft.validate()?;
    ensure!(
        draft.ports == Template::default().ports,
        "Custom ports require a compatible worker"
    );
    let mut native = node.clone();
    native.node_type = "harness_step".into();
    native.version = 1;
    for key in ["shape", "icon", "color"] {
        native
            .configuration
            .as_object_mut()
            .context("Invalid actor configuration")?
            .remove(key);
    }
    Ok(native)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Revision {
    id: Uuid,
    version: u32,
    template: Template,
}

#[derive(Clone)]
pub struct TemplateStore {
    path: PathBuf,
    pub kind: Profile,
    pub profile: Uuid,
    pub workspace: Uuid,
    revisions: Vec<Revision>,
}

fn read_list<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Vec<T>> {
    if !path.try_exists()? {
        return Ok(Vec::new());
    }
    serde_json::from_slice(&fs::read(path)?).map_err(|_| anyhow::anyhow!("Invalid Builder storage"))
}

fn replace(path: &Path, value: &impl Serialize) -> Result<()> {
    let mut temporary =
        tempfile::NamedTempFile::new_in(path.parent().context("Missing store directory")?)?;
    temporary.write_all(&serde_json::to_vec(value)?)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path)?;
    Ok(())
}

fn lock(directory: &Path) -> Result<crate::graph::WorkflowLock> {
    fs::create_dir_all(directory)?;
    crate::graph::WorkflowLock::acquire(&directory.join(".lock"))
        .context("Builder library is busy, retry")
}

impl TemplateStore {
    pub fn visible(&self, graph: &workflow_core::GraphV2) -> bool {
        graph.profile == self.profile
            && graph
                .workspace
                .is_none_or(|workspace| workspace == self.workspace)
    }

    pub fn owns(&self, graph: &workflow_core::GraphV2) -> bool {
        graph.profile == self.profile && graph.workspace == Some(self.workspace)
    }

    pub fn open(directory: &Path, root: &Path) -> Result<Option<Self>> {
        Self::load(directory, root, None)
    }

    pub fn bind(directory: &Path, root: &Path, kind: Profile) -> Result<Self> {
        Self::load(directory, root, Some(kind))?.context("Choose a profile")
    }

    fn load(directory: &Path, root: &Path, kind: Option<Profile>) -> Result<Option<Self>> {
        let directory = directory.join("builder");
        if kind.is_none() && !directory.join("bindings.json").try_exists()? {
            return Ok(None);
        }
        let root = root.canonicalize()?;
        let _guard = lock(&directory)?;
        let index = directory.join("bindings.json");
        let mut bindings: Vec<WorkspaceBinding> = read_list(&index)?;
        let binding = if let Some(existing) = bindings.iter().find(|binding| binding.root == root) {
            ensure!(
                kind.is_none_or(|kind| kind == existing.kind),
                "Workspace already assigned to a different profile"
            );
            existing.clone()
        } else if let Some(kind) = kind {
            let profile = bindings
                .iter()
                .find(|binding| binding.kind == kind)
                .map(|binding| binding.profile)
                .unwrap_or_else(Uuid::new_v4);
            let binding = WorkspaceBinding {
                root,
                kind,
                profile,
                workspace: Uuid::new_v4(),
            };
            bindings.push(binding.clone());
            replace(&index, &bindings)?;
            binding
        } else {
            return Ok(None);
        };
        let path = directory
            .join(binding.profile.to_string())
            .join(format!("{}.json", binding.workspace));
        let revisions: Vec<Revision> = read_list(&path)?;
        let mut store = Self {
            path,
            profile: binding.profile,
            workspace: binding.workspace,
            kind: binding.kind,
            revisions: Vec::new(),
        };
        for revision in revisions {
            store.check_revision(&revision)?;
            store.revisions.push(revision);
        }
        Ok(Some(store))
    }

    fn check_revision(&self, revision: &Revision) -> Result<()> {
        revision.template.validate()?;
        let mut expected = 1;
        for prior in &self.revisions {
            if prior.id == revision.id {
                expected = prior
                    .version
                    .checked_add(1)
                    .context("Version limit reached")?;
            } else {
                ensure!(
                    prior.template.name.trim().to_lowercase()
                        != revision.template.name.trim().to_lowercase(),
                    "Template name already exists"
                );
            }
        }
        ensure!(
            !revision.id.is_nil() && revision.version == expected,
            "Invalid template version"
        );
        Ok(())
    }

    pub fn latest(&self) -> impl Iterator<Item = (Uuid, u32, &Template)> {
        let mut seen = std::collections::HashSet::new();
        self.revisions
            .iter()
            .rev()
            .filter(move |revision| seen.insert(revision.id))
            .map(|revision| (revision.id, revision.version, &revision.template))
    }

    pub fn save(&mut self, base: Option<(Uuid, u32)>, mut template: Template) -> Result<Uuid> {
        template.name = template.name.trim().into();
        let (id, version) = base.unwrap_or_else(|| (Uuid::new_v4(), 0));
        ensure!(base.is_none() || version > 0, "Missing template version");
        let revision = Revision {
            id,
            version: version.checked_add(1).context("Version limit reached")?,
            template,
        };
        self.check_revision(&revision)?;
        let _guard = lock(self.path.parent().context("Missing store directory")?)?;
        let mut stored: Vec<Revision> = read_list(&self.path)?;
        ensure!(
            serde_json::to_value(&stored)? == serde_json::to_value(&self.revisions)?,
            "Library changed. Refresh before saving"
        );
        stored.push(revision);
        replace(&self.path, &stored)?;
        self.revisions = stored;
        Ok(id)
    }

    fn get(&self, id: Uuid, version: u32) -> Result<&Template> {
        self.revisions
            .iter()
            .find(|revision| revision.id == id && revision.version == version)
            .map(|revision| &revision.template)
            .context("Template version unavailable")
    }

    pub fn instantiate(&self, id: Uuid, version: u32) -> Result<NodeV2> {
        self.get(id, version)?
            .instance(format!("template:{id}"), version)
    }

    pub fn preview_upgrade(&self, node: &NodeV2) -> Result<NodeV2> {
        let id = Uuid::parse_str(
            node.node_type
                .strip_prefix("template:")
                .context("Select a template instance")?,
        )?;
        self.get(id, node.version)?;
        let (_, version, _) = self
            .latest()
            .find(|entry| entry.0 == id)
            .context("Missing template")?;
        ensure!(version > node.version, "Already at the latest version");
        let mut proposed = self.instantiate(id, version)?;
        ensure!(
            node.ports == proposed.ports,
            "Ports changed. Insert a new instance and reconnect it"
        );
        proposed.id = node.id.clone();
        proposed.x = node.x;
        proposed.y = node.y;
        proposed.bindings = node.bindings.clone();
        Ok(proposed)
    }

    pub fn export(&self, id: Uuid, version: u32) -> Result<String> {
        let mut portable = self.get(id, version)?.clone();
        portable.worker = None;
        portable.validate()?;
        Ok(serde_json::to_string_pretty(&portable)?)
    }

    pub fn import(&mut self, text: &str) -> Result<Uuid> {
        ensure!(text.len() <= 131072, "Import exceeds 128 KiB");
        let template: Template =
            serde_json::from_str(text).map_err(|_| anyhow::anyhow!("Invalid template JSON"))?;
        ensure!(
            template.worker.is_none()
                && serde_json::to_value(&template)?
                    == serde_json::from_str::<serde_json::Value>(text)?,
            "Remove workspace-specific or unknown fields"
        );
        self.save(None, template)
    }
}

#[cfg(test)]
#[test]
fn builder_activation_export_rechecks_preexisting_credentials() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut library = TemplateStore::bind(directory.path(), directory.path(), Profile::Personal)?;
    let id = Uuid::new_v4();
    library.revisions.push(Revision {
        id,
        version: 1,
        template: Template {
            name: "Reviewer".into(),
            prompt: "X-Auth: Basic ZmFrZTpmYWtl".into(),
            ..Default::default()
        },
    });
    assert!(library.export(id, 1).is_err());
    assert!(library.instantiate(id, 1).is_err());
    Ok(())
}

#[test]
fn adapter_contract_signed_urls_rejected_before_edit() -> Result<()> {
    let mut node = Template {
        name: "Inputs".into(),
        ..Default::default()
    }
    .instance("context-bucket".into(), 1)?;
    let original = node.clone();
    for url in [
        "https://example.invalid/object?X-Amz-Signature=fake",
        "https://example.invalid/object?X%2dAmz%2dSignature=fake",
    ] {
        assert!(bind_context(&mut node, url.into(), String::new()).is_err());
        assert!(bind_context(&mut node, String::new(), url.into()).is_err());
        assert_eq!(node, original);
    }
    Ok(())
}
