//! codex 可用模型目录（`model/list`）。

use serde::Serialize;
use serde_json::{Value, json};

use crate::appserver::{AppServer, RpcError};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Effort {
    pub id: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ModelInfo {
    pub id: String,
    pub name: String,
    pub description: String,
    pub efforts: Vec<Effort>,
    pub default_effort: Option<String>,
    pub images: bool,
    pub is_default: bool,
}

fn text(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string)
}

fn parse(m: &Value) -> Option<ModelInfo> {
    if m.get("hidden").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let id = text(m, "model").or_else(|| text(m, "id"))?;
    let list = |k: &str| m.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
    Some(ModelInfo {
        name: text(m, "displayName").unwrap_or_else(|| id.clone()),
        description: text(m, "description").unwrap_or_default(),
        efforts: list("supportedReasoningEfforts")
            .iter()
            .filter_map(|e| Some(Effort { id: text(e, "reasoningEffort")?, description: text(e, "description").unwrap_or_default() }))
            .collect(),
        default_effort: text(m, "defaultReasoningEffort"),
        // 旧版本不返回该字段，按可用处理
        images: m.get("inputModalities").and_then(Value::as_array).is_none_or(|a| a.iter().any(|x| x == "image")),
        is_default: m.get("isDefault").and_then(Value::as_bool).unwrap_or(false),
        id,
    })
}

pub async fn list(server: &AppServer) -> Result<Vec<ModelInfo>, RpcError> {
    let mut out = Vec::new();
    let mut cursor = Value::Null;
    for _ in 0..10 {
        let r = server.request("model/list", json!({"limit": 100, "cursor": cursor})).await?;
        out.extend(r.get("data").and_then(Value::as_array).into_iter().flatten().filter_map(parse));
        cursor = r.get("nextCursor").cloned().unwrap_or(Value::Null);
        if cursor.is_null() {
            break;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_models_and_skips_hidden() {
        let m = parse(&json!({"id": "x", "model": "gpt-x", "displayName": "GPT X", "hidden": false, "isDefault": true, "inputModalities": ["text"],
            "supportedReasoningEfforts": [{"reasoningEffort": "low", "description": "快"}], "defaultReasoningEffort": "low"}))
        .unwrap();
        assert_eq!((m.id.as_str(), m.images, m.is_default, m.efforts[0].id.as_str()), ("gpt-x", false, true, "low"));
        assert!(parse(&json!({"id": "x", "hidden": true})).is_none());
        assert!(parse(&json!({"id": "old"})).unwrap().images);
    }
}
