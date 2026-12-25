//! 所有路径仅取自内置映射。标准候选先发现，实际生效顺序由产品策略决定。
use devpulse_core::agent_layouts::{Layout, layout};
use serde_json::{Map, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};
pub struct Paths<'a> {
    pub spec: &'static Layout,
    pub base: &'a Path,
    pub project: bool,
}
fn env(key: &str) -> Option<PathBuf> {
    if key.is_empty() {
        return None;
    }
    std::env::var_os(key)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}
pub fn safe(p: &Path) -> bool {
    p.ancestors()
        .all(|d| fs::symlink_metadata(d).is_ok_and(|m| !m.is_symlink()))
}
fn expand(p: PathBuf) -> Vec<PathBuf> {
    if let Some(suffix) = p
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| s.strip_prefix('*'))
    {
        let Some(dir) = p.parent().filter(|d| safe(d)) else {
            return vec![];
        };
        let mut paths: Vec<_> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .take(256)
            .map(|e| e.path())
            .filter(|p| p.to_string_lossy().ends_with(suffix))
            .collect();
        paths.sort();
        paths
    } else {
        vec![p]
    }
}
impl<'a> Paths<'a> {
    pub fn new(id: &str, base: &'a Path, project: bool) -> Option<Self> {
        Some(Self {
            spec: layout(id)?,
            base,
            project,
        })
    }
    fn path(&self, s: &str) -> PathBuf {
        if let Some(rel) = s.strip_prefix("@/") {
            env(&self.spec.env)
                .unwrap_or_else(|| self.base.join(&self.spec.dir))
                .join(rel)
        } else {
            self.base.join(s)
        }
    }
    fn rule(&self) -> &str {
        let s = if self.project {
            &self.spec.project_rule
        } else {
            &self.spec.rule
        };
        if s.is_empty() { "AGENTS.md" } else { s }
    }
    pub fn target(&self, kind: &str, slug: &str) -> (PathBuf, bool) {
        if kind == "skill" {
            return (self.path(self.skills_root()).join(slug), false);
        }
        let r = self.rule();
        if r == "session" {
            return (PathBuf::new(), false);
        }
        (self.path(&r.replace('*', slug)), !r.contains('*'))
    }
    pub fn rules(&self) -> Vec<(PathBuf, bool)> {
        let l = self.spec;
        let extra = if self.project {
            &l.project_rules
        } else {
            &l.rules
        };
        let mut paths = extra.clone();
        let r = self.rule().replace("devpulse-*", "*");
        if r != "session" && !paths.contains(&r) {
            if l.rule_mode == "fallback" {
                paths.insert(0, r)
            } else {
                paths.push(r)
            }
        }
        let standard = self.base.join("AGENTS.md");
        let mut out = vec![];
        for p in paths.iter().flat_map(|s| expand(self.path(s))) {
            if !p.is_file() || !safe(&p) || out.iter().any(|(q, _)| q == &p) {
                continue;
            }
            let active = l.rule_mode != "explicit"
                && (!matches!(l.rule_mode.as_str(), "first" | "fallback") || out.is_empty());
            out.push((p, active))
        }
        if self.project
            && standard.is_file()
            && safe(&standard)
            && !out.iter().any(|(q, _)| q == &standard)
        {
            out.push((standard, false))
        }
        out
    }
    fn skills_root(&self) -> &str {
        let s = if self.project {
            &self.spec.project_skills
        } else {
            &self.spec.skills
        };
        if s.is_empty() { ".agents/skills" } else { s }
    }
    pub fn skills(&self) -> Vec<PathBuf> {
        let l = self.spec;
        if l.no_skills {
            return vec![];
        }
        let mut out = vec![];
        if l.standard {
            out.push(self.base.join(".agents/skills"))
        }
        let extra = if self.project {
            &l.project_skills_extra
        } else {
            &l.skills_extra
        };
        for p in std::iter::once(self.skills_root()).chain(extra.iter().map(String::as_str)) {
            let path = self.path(p);
            if !out.contains(&path) {
                out.push(path)
            }
        }
        out
    }
    pub fn plugins(&self) -> Option<PathBuf> {
        (!self.project && !self.spec.plugins.is_empty()).then(|| self.path(&self.spec.plugins))
    }
    pub fn mcp(&self) -> Vec<PathBuf> {
        let l = self.spec;
        let list = if self.project { &l.project_mcp } else { &l.mcp };
        let mut paths = vec![self.base.join("mcp.json"), self.base.join(".mcp.json")];
        if !self.project
            && let Some(p) = env(&l.mcp_env)
        {
            paths.push(p)
        }
        for p in list.iter().flat_map(|s| expand(self.path(s))) {
            if !paths.contains(&p) {
                paths.push(p)
            }
        }
        paths
    }
    pub fn watch(&self) -> Vec<PathBuf> {
        let mut v = self.mcp();
        v.extend(self.plugins());
        v.extend(self.rules().into_iter().map(|(p, _)| p));
        for d in self.skills() {
            if safe(&d) {
                v.extend(
                    fs::read_dir(&d)
                        .into_iter()
                        .flatten()
                        .flatten()
                        .take(256)
                        .map(|e| e.path().join("SKILL.md")),
                )
            }
            v.push(d)
        }
        for s in [
            "AGENTS.md",
            ".agents/skills",
            ".agents/rules",
            ".agents/skills.json",
        ] {
            v.push(self.base.join(s))
        }
        v
    }
}
pub fn scopes<'a>(id: &str, root: Option<&'a Path>, home: Option<&'a Path>) -> Vec<Paths<'a>> {
    [(home, false), (root, true)]
        .into_iter()
        .filter_map(|(p, proj)| Paths::new(id, p?, proj))
        .collect()
}
/// 解析期间使用原值，调用者只保留脱敏结构。绝不返回解析错误中的配置片段。
fn parse(path: &Path, key: &str) -> Option<Value> {
    if !safe(path) || !path.is_file() || fs::metadata(path).ok()?.len() > 16 * 1024 * 1024 {
        return None;
    }
    let text = fs::read_to_string(path).ok()?;
    let mut v: Value = match path.extension()?.to_str()? {
        "toml" => toml::from_str(&text).ok()?,
        "yaml" | "yml" => serde_yaml_ng::from_str(&text).ok()?,
        _ => jsonc_parser::parse_to_serde_value(&text, &Default::default()).ok()?,
    };
    let mut servers = Map::new();
    for name in [
        key,
        "mcpServers",
        "servers",
        "mcp_servers",
        "context_servers",
        "mcp.servers",
        "mcp",
    ] {
        if name.is_empty() {
            continue;
        }
        let ptr = format!("/{}", name.replace('.', "/"));
        match v.pointer(&ptr) {
            Some(Value::Object(obj)) => {
                servers = obj.clone();
                break;
            }
            Some(Value::Array(rows)) => {
                for row in rows {
                    if let Some(n) = row["name"].as_str() {
                        servers.insert(n.into(), row.clone());
                    }
                }
            }
            _ => (),
        }
    }
    if servers.is_empty()
        && v["command"].is_string()
        && let Some(n) = v["name"].as_str()
    {
        servers.insert(n.into(), v.clone());
    }
    for s in servers.values_mut() {
        if !s.is_object() {
            continue;
        }
        if let Some(parts) = s["command"].as_array()
            && !parts.is_empty()
        {
            let (command, args) = (parts[0].clone(), Value::Array(parts[1..].to_vec()));
            s["command"] = command;
            s["args"] = args;
        }
        if s["environment"].is_object() && s["env"].is_null() {
            s["env"] = s["environment"].take()
        }
    }
    if !v.is_object() {
        return None;
    }
    v["mcpServers"] = Value::Object(servers);
    let mut normalized = serde_json::json!({"mcpServers":v["mcpServers"].take()});
    if v["projects"].is_object() {
        normalized["projects"] = v["projects"].take()
    }
    Some(normalized)
}
pub fn configs(
    id: &str,
    root: Option<&Path>,
    home: Option<&Path>,
) -> Vec<(PathBuf, &'static str, Value)> {
    let mut out = vec![];
    for s in scopes(id, root, home) {
        for p in s.mcp() {
            if let Some(v) = parse(&p, &s.spec.mcp_key) {
                out.push((p, if s.project { "project" } else { "user" }, v))
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    fn put(base: &Path, path: &str, text: &str) {
        let p = base.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }
    #[test]
    fn precedence_and_destinations() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for path in ["AGENTS.md", "AGENTS.override.md", "CLAUDE.md", ".rules"] {
            put(&root, path, "body")
        }
        for (id, winner) in [
            ("zed", ".rules"),
            ("codex", "AGENTS.override.md"),
            ("claude", "CLAUDE.md"),
            ("opencode", "AGENTS.md"),
        ] {
            let s = Paths::new(id, &root, true).unwrap();
            assert_eq!(
                s.rules()
                    .into_iter()
                    .filter(|(_, a)| *a)
                    .map(|(p, _)| p)
                    .collect::<Vec<_>>(),
                [root.join(winner)]
            );
        }
        assert!(
            Paths::new("cursor", &root, true)
                .unwrap()
                .target("rule", "x")
                .0
                .ends_with(".cursor/rules/devpulse-x.mdc")
        );
        for l in devpulse_core::agent_layouts::LAYOUTS.iter() {
            for s in scopes(&l.id, Some(&root), Some(&root)) {
                assert!(!s.skills().is_empty() || l.no_skills)
            }
        }
    }
    #[test]
    fn config_dialects() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        for (id, p, body) in [
            (
                "zed",
                ".config/zed/settings.json",
                r#"{"context_servers":{"a":{"command":"run"}}}"#,
            ),
            (
                "copilot",
                ".vscode/mcp.json",
                r#"{"servers":{"a":{"command":"run"}}}"#,
            ),
            (
                "opencode",
                "opencode.jsonc",
                "// config\n{\"mcp\":{\"servers\":{\"a\":{\"command\":[\"run\",\"arg\"],}}}}",
            ),
            (
                "continue",
                ".continue/mcpServers/test.yaml",
                "mcpServers:\n - name: a\n   command: run",
            ),
            (
                "codex",
                ".codex/config.toml",
                "[mcp_servers.a]\ncommand = 'run'",
            ),
            (
                "qwen",
                ".qwen/settings.json",
                r#"{"mcpServers":{"a":{"command":"run"}}}"#,
            ),
        ] {
            put(&root, p, body);
            let configs = configs(id, Some(&root), Some(&root));
            assert!(
                configs
                    .iter()
                    .any(|(_, _, v)| v["mcpServers"]["a"]["command"] == "run"),
                "{id}"
            );
        }
    }
}
