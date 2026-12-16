use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::CoordinatorRef;

pub const WU_KEY: &str = "wu";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WuMeta {
    pub id: Uuid,
    pub profile: Uuid,
    #[serde(default)]
    pub workspace: Option<Uuid>,
    pub coordinator: CoordinatorRef,
    pub revision: u64,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowFile {
    #[serde(default)]
    pub name: String,
    pub nodes: Vec<serde_json::Value>,
    pub connections: serde_json::Value,
    #[serde(default)]
    pub settings: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wu: Option<WuMeta>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

pub fn is_n8n(value: &serde_json::Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    let Some(first) = object
        .get("nodes")
        .and_then(|nodes| nodes.as_array())
        .and_then(|nodes| nodes.first())
    else {
        return false;
    };
    first.get("type").is_some_and(serde_json::Value::is_string)
        && first
            .get("parameters")
            .is_some_and(serde_json::Value::is_object)
        && object
            .get("connections")
            .is_some_and(serde_json::Value::is_object)
}

pub fn read(bytes: &[u8]) -> Result<WorkflowFile> {
    let value: serde_json::Value = serde_json::from_slice(bytes)?;
    ensure!(is_n8n(&value), "Not an n8n workflow");
    let file: WorkflowFile = serde_json::from_value(value)?;
    ensure!(
        file.nodes.iter().all(serde_json::Value::is_object),
        "n8n workflow nodes must be objects"
    );
    Ok(file)
}

pub fn write(file: &WorkflowFile) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec_pretty(file)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn n8n_round_trip_preserves_unknown_fields() -> Result<()> {
        let source = br#"{"name":"Imported","nodes":[{"parameters":{"path":"a.txt"},"type":"n8n-nodes-base.readWriteFile","typeVersion":1,"position":[10,20],"id":"n1","unknownNodeKey":{"keep":true}}],"connections":{},"settings":{"executionOrder":"v1"},"pinData":{},"versionId":"abc","meta":{"templateCredsSetupCompleted":true}}"#;
        let file = read(source)?;
        assert_eq!(file.name, "Imported");
        assert!(file.extra.contains_key("pinData") && file.extra.contains_key("meta"));
        let written = write(&file)?;
        let original: serde_json::Value = serde_json::from_slice(source)?;
        let again: serde_json::Value = serde_json::from_slice(&written)?;
        for key in ["pinData", "versionId", "meta", "settings"] {
            assert_eq!(again.get(key), original.get(key), "{key}");
        }
        assert_eq!(
            again["nodes"][0]["unknownNodeKey"]["keep"],
            serde_json::json!(true)
        );
        Ok(())
    }

    #[test]
    fn n8n_detected_by_shape_not_version() -> Result<()> {
        let bytes = br#"{"nodes":[{"parameters":{},"type":"n8n-nodes-base.noOp","typeVersion":1,"position":[0,0],"id":"a"}],"connections":{}}"#;
        assert!(matches!(
            crate::read_document(bytes)?,
            crate::Document::N8n(_)
        ));
        Ok(())
    }
}
