//! codex 可用模型目录（`model/list`）。
//!
//! 用户可能在 codex 自己的配置里改过默认模型，所以还要看 `config/read`；
//! 该接口返回整份配置，这里只取模型与推理强度两项，其余不读取、不记录。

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
    // 读不到配置时，以目录自带的默认为准
    if let Ok(cfg) = server.request("config/read", json!({})).await {
        apply_config(&mut out, cfg.pointer("/config/model").and_then(Value::as_str), cfg.pointer("/config/model_reasoning_effort").and_then(Value::as_str));
    }
    Ok(out)
}

/// 按用户配置修正“默认”：配置了模型就以它为默认（不在目录里则补上），配置了强度则作为默认模型的强度。
fn apply_config(list: &mut Vec<ModelInfo>, model: Option<&str>, effort: Option<&str>) {
    let clean = |s: Option<&str>| s.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    if let Some(id) = clean(model) {
        if !list.iter().any(|m| m.id == id) {
            let efforts = list.iter().find(|m| m.is_default).map(|m| m.efforts.clone()).unwrap_or_default();
            list.push(ModelInfo { name: id.clone(), description: "来自 codex 配置".into(), efforts, default_effort: None, images: true, is_default: false, id: id.clone() });
        }
        list.iter_mut().for_each(|m| m.is_default = m.id == id);
    }
    if let (Some(e), Some(m)) = (clean(effort), list.iter_mut().find(|m| m.is_default)) {
        if !m.efforts.iter().any(|x| x.id == e) {
            m.efforts.push(Effort { id: e.clone(), description: String::new() });
        }
        m.default_effort = Some(e);
    }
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

    #[test]
    fn user_config_overrides_default() {
        let base = || vec![
            parse(&json!({"id": "a", "isDefault": true, "supportedReasoningEfforts": [{"reasoningEffort": "low"}], "defaultReasoningEffort": "low"})).unwrap(),
            parse(&json!({"id": "b", "defaultReasoningEffort": "medium"})).unwrap(),
        ];
        let def = |l: &[ModelInfo]| l.iter().filter(|m| m.is_default).map(|m| (m.id.clone(), m.default_effort.clone())).collect::<Vec<_>>();
        let mut l = base();
        apply_config(&mut l, None, None);
        assert_eq!(def(&l), [("a".into(), Some("low".into()))]);
        apply_config(&mut l, Some("b"), Some("high"));
        assert_eq!(def(&l), [("b".into(), Some("high".into()))]);
        let mut l = base();
        apply_config(&mut l, Some("custom"), None);
        assert_eq!((l.len(), def(&l), l[2].efforts.len()), (3, vec![("custom".into(), None)], 1));
    }
}
