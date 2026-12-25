//! 已安装的模板作为运行时连接器使用，不改写用户的连接器列表或 Agent 配置。
use super::*;
use crate::agents::store_install::{Entry, mcps};
use axum::http::StatusCode;
use std::collections::BTreeMap;
use zeroize::Zeroize;
impl Entry {
    fn config(self) -> Option<ConnectorConfig> {
        let t = self.template?;
        let server_name = format!(
            "store_{}_{}",
            self.slug.replace('-', "_"),
            &self.id[self.id.len() - 8..]
        );
        Some(ConnectorConfig {
            id: self.id,
            name: self.name,
            server_name,
            enabled: true,
            transport: if t.transport == "stdio" {
                ConnectorTransport::McpStdio
            } else {
                ConnectorTransport::McpHttp
            },
            url: t.url,
            command: t.command,
            args: t.args,
            auth_mode: ConnectorAuthMode::None,
            token_env_var: String::new(),
            readonly_only: false,
            project_scope: if self.project.is_some() {
                ProjectScope::Selected
            } else {
                ProjectScope::All
            },
            enabled_project_ids: self.project.into_iter().collect(),
            discovered_tools: vec![],
            last_checked_at: None,
            last_error: None,
            legacy_source: None,
            created_at: 0,
            updated_at: 0,
        })
    }
}
#[derive(Default)]
pub(super) struct Bindings {
    pub env: BTreeMap<String, String>,
    pub headers: BTreeMap<String, String>,
}
impl Drop for Bindings {
    fn drop(&mut self) {
        for s in self.env.values_mut().chain(self.headers.values_mut()) {
            s.zeroize()
        }
    }
}
impl Bindings {
    pub fn expand(&self, s: &str) -> String {
        static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"\$\{([A-Za-z_][A-Za-z0-9_]*)\}").unwrap()
        });
        RE.replace_all(s, |m: &regex::Captures<'_>| {
            self.env.get(&m[1]).cloned().unwrap_or_default()
        })
        .into_owned()
    }
}
impl ConnectorsService {
    pub(super) fn configs_for(&self, agent: &str) -> Vec<ConnectorConfig> {
        let mut configs = self.load_configs();
        configs.extend(
            mcps(&self.lock_store())
                .into_iter()
                .filter(|e| e.agent == agent)
                .filter_map(Entry::config),
        );
        configs
    }
    pub(super) fn runtime_config(&self, id: &str) -> Option<ConnectorConfig> {
        if id.starts_with("store-") {
            mcps(&self.lock_store())
                .into_iter()
                .find(|e| e.id == id)?
                .config()
        } else {
            self.find_config(id)
        }
    }
    pub(super) async fn bindings(&self, id: &str) -> Result<Bindings, StatusCode> {
        if !id.starts_with("store-") {
            return Ok(Bindings::default());
        }
        let e = mcps(&self.lock_store())
            .into_iter()
            .find(|e| e.id == id)
            .ok_or(StatusCode::FORBIDDEN)?;
        let mut out = Bindings::default();
        if e.secrets {
            let backend = self.backend.clone();
            let data = tokio::task::spawn_blocking(move || backend.load(&e.id))
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
                .ok_or(StatusCode::BAD_GATEWAY)?;
            out.env = serde_json::from_str(data.expose()).map_err(|_| StatusCode::BAD_GATEWAY)?;
            for h in e.template.ok_or(StatusCode::FORBIDDEN)?.headers {
                if let Some(v) = out.env.remove(&h.key) {
                    out.headers.insert(h.key, v);
                }
            }
        }
        Ok(out)
    }
}
