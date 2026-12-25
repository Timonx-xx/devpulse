//! 共享中心唯一产品清单，桌面表单直接读取同一 JSON。省略的字段采用标准布局。
use serde::Deserialize;
use std::sync::LazyLock;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Layout {
    pub id: String,
    pub user_first: bool,
    pub rule_cap: usize,
    pub rule_mode: String,
    pub standard: bool,
    pub header: String,
    pub plugins: String,
    pub mcp_key: String,
    pub mcp_env: String,
    pub no_skills: bool,
    pub no_mcp: bool,
    pub name: String,
    pub legacy: bool,
    pub dir: String,
    pub env: String,
    pub rule: String,
    pub rules: Vec<String>,
    pub skills: String,
    pub skills_extra: Vec<String>,
    pub mcp: Vec<String>,
    pub project_rule: String,
    pub project_rules: Vec<String>,
    pub project_skills: String,
    pub project_skills_extra: Vec<String>,
    pub project_mcp: Vec<String>,
}
pub static LAYOUTS: LazyLock<Vec<Layout>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("agent_layouts.json")).expect("valid agent layout registry")
});
pub fn layout(id: &str) -> Option<&'static Layout> {
    LAYOUTS.iter().find(|l| l.id == id)
}
