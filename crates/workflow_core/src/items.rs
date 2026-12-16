use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinaryRef {
    pub mime_type: String,
    pub artifact: Uuid,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub json: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary: Option<BTreeMap<String, BinaryRef>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paired_item: Option<u32>,
}

pub type Items = Vec<Item>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutputMode {
    Paired,
    All,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeOutput {
    pub port: String,
    pub items: Items,
}

pub fn item(json: Value) -> Item {
    Item {
        json,
        binary: None,
        paired_item: None,
    }
}

/// An out-of-range index reuses the last input (n8n-compatible).
pub fn paired_item(inputs: &[Item], index: usize, produced: &Item) -> Item {
    let source = match inputs.get(index) {
        Some(_) => Some(index),
        None => inputs.len().checked_sub(1),
    };
    Item {
        paired_item: source.and_then(|source| u32::try_from(source).ok()),
        ..produced.clone()
    }
}

pub fn split_by_paired(inputs: &[Item], mode: OutputMode) -> Vec<Items> {
    match mode {
        OutputMode::All => vec![inputs.to_vec()],
        OutputMode::Paired => inputs.iter().cloned().map(|item| vec![item]).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn items_pair_like_n8n() {
        let inputs = vec![item(json!({"i":0})), item(json!({"i":1}))];
        assert_eq!(split_by_paired(&inputs, OutputMode::All).len(), 1);
        assert_eq!(split_by_paired(&inputs, OutputMode::All)[0].len(), 2);
        assert_eq!(split_by_paired(&inputs, OutputMode::Paired).len(), 2);
        assert_eq!(
            split_by_paired(&inputs, OutputMode::Paired)[1][0].json,
            json!({"i":1})
        );
        assert_eq!(
            split_by_paired(&[], OutputMode::All),
            vec![Vec::<Item>::new()]
        );
        assert!(split_by_paired(&[], OutputMode::Paired).is_empty());
        let produced = item(json!({"o":9}));
        assert_eq!(paired_item(&inputs, 1, &produced).paired_item, Some(1));
        assert_eq!(paired_item(&inputs, 7, &produced).paired_item, Some(1));
        assert_eq!(paired_item(&[], 0, &produced).paired_item, None);
    }
}
