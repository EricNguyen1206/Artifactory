use anyhow::Result;
use serde_json::{Value, json};
use std::{
    path::Path,
    time::{Duration, SystemTime},
};
use uuid::Uuid;
use workflow_core::{ExecutionPolicy, Node};
use workflow_runtime::{
    artifacts::Scope,
    worker::{Grant, Job, Service, Trust, Worker},
};

pub fn scope() -> Scope {
    Scope {
        profile: Uuid::new_v4(),
        workspace: Uuid::new_v4(),
    }
}
pub fn registration(scope: Scope, kind: &str, target: Value) -> (Node, Value) {
    let reference = json!({"type":kind,"scope":scope,"endpoint":Uuid::new_v4(),"credential":null});
    let node = Node {
        id: kind.into(),
        label: kind.into(),
        node_type: kind.into(),
        version: 1,
        type_version: 1.0,
        parameters: json!({}),
        on_error: Default::default(),
        retry_on_fail: false,
        always_output_data: false,
        credential: None,
        configuration: reference.clone(),
        x: 0.,
        y: 0.,
        ports: {
            let mut ports = workflow_core::migrated_ports(kind);
            if let Some(media) = match kind {
                "comfyui" => Some("visual"),
                "voiceover" | "music" => Some("audio/wav"),
                "render" => Some("video/mp4"),
                _ => None,
            } {
                ports.last_mut().expect("output").kind =
                    workflow_core::PortType::Artifact(media.to_owned());
            }
            ports
        },
        bindings: Default::default(),
        worker: None,
        policy: if kind == "publish" {
            ExecutionPolicy::Approval
        } else {
            ExecutionPolicy::Automatic
        },
        source: None,
    };
    (node, json!({"reference":reference,"target":target}))
}
pub fn worker(
    root: &Path,
    scope: Scope,
    run: Uuid,
    node: Node,
    record: Value,
) -> Result<(Worker, Job)> {
    let endpoint = serde_json::from_value(node.configuration["endpoint"].clone())?;
    let service = if record.is_null() {
        Service::None
    } else {
        Service::External(serde_json::from_value(record)?)
    };
    let grant = Grant {
        trust: Trust::Trusted,
        id: Uuid::new_v4(),
        run,
        worker: Uuid::new_v4(),
        scope,
        root: root.to_owned(),
        node,
        endpoint,
        credential: None,
        quota: workflow_runtime::worker::media::MEDIA_LIMIT,
    };
    let job = serde_json::from_value(
        json!({"grant":grant.id,"run":run,"scope":scope,"attempt":{"id":Uuid::new_v4(),"node":grant.node.id,"iteration":{},"number":1,"inputs":{},"flow_inputs":{},"exchanges":[],"async_parents":[]},"inputs":[],"deadline":SystemTime::now()+Duration::from_secs(20)}),
    )?;
    Ok((Worker::trusted(grant, root.join("cache"), service)?, job))
}
