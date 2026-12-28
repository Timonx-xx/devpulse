//! 共享中心安装。记录仅在本地 meta，凭据只交给系统密钥环。
mod files;
use crate::connectors::secrets::ConnectorCredentialBackend;
use devpulse_core::{
    Store, ids,
    sanitize::sha256_hex,
    store_mcp::McpTemplate,
    store_pkg::{Manifest, PkgFile, valid_segment},
    store_scan::{self, Metadata},
};
use files::{Contents, Edit};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf};
use zeroize::Zeroizing;

const KEY: &str = "local_store_installs_v1";
type Res<T> = Result<T, String>;
type Values = BTreeMap<String, String>;
#[derive(Serialize, Deserialize, Clone)]
pub(crate) struct Entry {
    pub id: String,
    space: String,
    item: String,
    pub agent: String,
    pub name: String,
    pub slug: String,
    version: i64,
    digest: String,
    kind: String,
    pinned: bool,
    at: i64,
    path: PathBuf,
    managed: String,
    created: bool,
    shared: bool,
    session: Option<String>,
    pub project: Option<String>,
    pub template: Option<McpTemplate>,
    pub secrets: bool,
}
#[derive(Default, Serialize, Deserialize)]
struct Registry {
    active: Vec<Entry>,
    history: Vec<Value>,
}
fn load(db: &Store) -> Res<Registry> {
    match db.meta_get(KEY).map_err(|e| e.to_string())? {
        None => Ok(Registry::default()),
        Some(s) => serde_json::from_str(&s).map_err(|_| "本机安装记录损坏，已停止".into()),
    }
}
pub(crate) fn mcps(db: &Store) -> Vec<Entry> {
    load(db)
        .unwrap_or_default()
        .active
        .into_iter()
        .filter(|e| e.template.is_some())
        .collect()
}
impl Registry {
    fn save(&mut self, db: &mut Store, e: &Entry, action: &str) -> Res<()> {
        self.history.push(json!({"space":e.space,"item":e.item,"name":e.name,"agent":e.agent,"version":e.version,"action":action,"at":ids::now_ms()}));
        db.meta_set(
            KEY,
            Some(&serde_json::to_string(self).map_err(|e| e.to_string())?),
        )
        .map_err(|e| e.to_string())
    }
}
#[derive(Deserialize)]
pub struct Package {
    space: String,
    item: String,
    agent: String,
    project: Option<String>,
    version: i64,
    latest: i64,
    digest: String,
    manifest: Manifest,
    files: Vec<PkgFile>,
    metadata: Metadata,
}
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Request {
    List {
        space: String,
    },
    Pin {
        space: String,
        id: String,
        pinned: bool,
    },
    Remove {
        space: String,
        id: String,
    },
    Preview {
        package: Box<Package>,
    },
    Apply {
        package: Box<Package>,
        token: String,
        values: Values,
        pinned: bool,
    },
}
fn edit(
    e: &Entry,
    old: Option<&Entry>,
    shared: bool,
    new: Option<(&Manifest, Vec<Vec<u8>>)>,
) -> Res<Option<Edit>> {
    if e.session.is_some() {
        return Ok(None);
    }
    Ok(match e.kind.as_str() {
        "skill" => Some(Edit::skill(
            e.path.clone(),
            old.map(|o| o.managed.as_str()),
            new.map(|(m, b)| m.files.iter().map(|f| f.path.clone()).zip(b).collect()),
        )?),
        "rule" => {
            let key = sha256_hex(&serde_json::to_vec(&(&e.space, &e.item)).unwrap());
            let body = new
                .as_ref()
                .map(|(_, b)| {
                    std::str::from_utf8(&b[0])
                        .map(|s| (e.version, s))
                        .map_err(|_| "规则编码错误")
                })
                .transpose()?;
            let mut result = Edit::rule(
                e.path.clone(),
                &key,
                shared,
                old.map(|o| (o.managed.as_str(), o.created)),
                body,
            )?;
            if !shared
                && body.is_some()
                && let Some(l) = devpulse_core::agent_layouts::layout(&e.agent)
                && !l.header.is_empty()
            {
                result.added = format!("---\n{}\n---\n{}", l.header, result.added);
                result.after = Contents::File(result.added.clone());
                result.managed = result.after.hash();
            }
            Some(result)
        }
        "mcp" => None,
        _ => return Err("安装类型异常".into()),
    })
}
fn replace(
    db: &mut Store,
    backend: &dyn ConnectorCredentialBackend,
    mut reg: Registry,
    old: Option<Entry>,
    next: Option<Entry>,
    change: Option<Edit>,
    values: Values,
) -> Res<Value> {
    let action = match (&old, &next) {
        (_, None) => "卸载",
        (Some(_), _) => "更新",
        _ => "安装",
    };
    let entry = next.as_ref().or(old.as_ref()).ok_or("缺少记录")?;
    if let Some(o) = &old {
        reg.active.retain(|r| r.id != o.id)
    }
    if let Some(n) = &next {
        reg.active.push(n.clone())
    }
    let save = || reg.save(db, entry, action);
    if let Some(edit) = change {
        edit.commit(save)?
    } else {
        if let Some(n) = &next
            && let Some(t) = &n.template
        {
            for v in t.env.iter().chain(&t.headers) {
                if v.required && values.get(&v.key).is_none_or(|s| s.trim().is_empty()) {
                    return Err(format!("请填写 {}", v.key));
                }
            }
            if values.iter().any(|(k, v)| {
                !t.env.iter().chain(&t.headers).any(|var| var.key == *k)
                    || v.chars().any(char::is_control)
            }) {
                return Err("变量名或值无效".into());
            }
        }
        let new_key = next.as_ref().filter(|n| n.secrets);
        let old_key = old.as_ref().filter(|o| o.secrets);
        let previous = old_key.map(|o| backend.load(&o.id)).transpose()?.flatten();
        if let Some(n) = new_key {
            let secret =
                Zeroizing::new(serde_json::to_string(&values).map_err(|_| "无法编码变量")?);
            backend.save(&n.id, &secret)?;
        }
        let mut save = save;
        if let Err(err) = old_key
            .map_or(Ok(()), |o| backend.delete(&o.id))
            .and_then(|_| save())
        {
            if let Some(n) = new_key {
                backend.delete(&n.id)?
            }
            if let (Some(o), Some(value)) = (old_key, previous) {
                backend.save(&o.id, value.expose())?
            }
            return Err(err);
        }
    }
    Ok(json!({"removed":old.map(|o|o.id)}))
}
pub fn run(db: &mut Store, backend: &dyn ConnectorCredentialBackend, req: Request) -> Res<Value> {
    let mut reg = load(db)?;
    let (p, apply) = match req {
        Request::List { space } => {
            let mut agents: Vec<_> = super::load_configs(db)
                .into_iter()
                .filter(|c| c.enabled)
                .map(|c| c.id)
                .collect();
            // 没有派活驱动的编辑器也允许使用明确映射的原生文件安装。
            agents.extend(
                devpulse_core::agent_layouts::LAYOUTS
                    .iter()
                    .filter(|l| super::resolve_config(db, &l.id).is_none())
                    .map(|l| l.id.clone()),
            );
            reg.active.retain(|e| e.space == space);
            reg.history.retain(|h| h["space"] == space);
            reg.history.reverse();
            return Ok(json!({"active":reg.active,"history":reg.history,"agents":agents}));
        }
        Request::Pin { space, id, pinned } => {
            let e = reg
                .active
                .iter_mut()
                .find(|r| r.space == space && r.id == id)
                .ok_or("未安装")?;
            e.pinned = pinned;
            let row = e.clone();
            reg.save(db, &row, if pinned { "钉住" } else { "取消钉住" })?;
            return Ok(json!({}));
        }
        Request::Remove { space, id } => {
            let e = reg
                .active
                .iter()
                .find(|r| r.space == space && r.id == id)
                .ok_or("未安装")?
                .clone();
            let change = edit(&e, Some(&e), e.shared, None)?;
            return replace(db, backend, reg, Some(e), None, change, Values::new());
        }
        Request::Preview { package } => (package, None),
        Request::Apply {
            package,
            token,
            values,
            pinned,
        } => (package, Some((token, values, pinned))),
    };
    let m = &p.manifest;
    let slug = &p.metadata.slug;
    if !valid_segment(slug)
        || slug.len() > 64
        || !slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        || p.version < 1
        || p.latest < p.version
    {
        return Err("无效的安装目标或版本".into());
    }
    let cfg = super::resolve_config(db, &p.agent);
    if cfg.as_ref().is_some_and(|c| !c.enabled) {
        return Err("请先在设置中启用此 Agent".into());
    }
    let (checked, blobs) =
        store_scan::inspect_with_mcp(&m.kind, &m.agents, &p.files, &p.metadata, m.mcp.as_ref())?;
    if checked.manifest != *m || m.digest() != p.digest {
        return Err("条目摘要不符，请重新下载".into());
    }
    if checked.report.blocked() {
        return Err("本机安全扫描已拦截此版本".into());
    }
    let mut root = None;
    let mut project = None;
    let mut unbound_project_session_rule = false;
    if let Some(pid) = &p.project {
        let view = db
            .list_projects_in_space(&p.space)
            .map_err(|e| e.to_string())?
            .into_iter()
            .find(|v| v.project.hub_project_id.as_ref() == Some(pid))
            .ok_or("请先同步团队项目")?;
        project = Some(view.project.id);
        root = view
            .local_path
            .as_ref()
            .map(PathBuf::from)
            .filter(|p| p.is_dir());
        if m.kind != "mcp" && root.is_none() {
            if m.kind == "rule" && cfg.is_some() {
                unbound_project_session_rule = true;
            } else {
                return Err("请先绑定项目本地目录".into());
            }
        }
    }
    let home = crate::env::home_dir().ok_or("找不到用户目录")?;
    let layout =
        super::layout::Paths::new(&p.agent, root.as_deref().unwrap_or(&home), root.is_some())
            .ok_or("未知 Agent")?;
    let spec = layout.spec;
    if (m.kind == "skill" && spec.no_skills) || (m.kind == "mcp" && spec.no_mcp) {
        return Err("此产品不支持该类型".into());
    }
    let (path, shared) = if m.kind == "mcp" || unbound_project_session_rule {
        (PathBuf::new(), false)
    } else {
        layout.target(&m.kind, slug)
    };
    if cfg.is_none() && path.as_os_str().is_empty() {
        return Err("此产品需先配置并启用同名派活驱动，才能使用会话规则或 MCP".into());
    }
    let session = if m.kind == "rule" && path.as_os_str().is_empty() {
        Some(String::from_utf8(blobs[0].clone()).map_err(|_| "规则编码无效")?)
    } else {
        None
    };
    let old = reg
        .active
        .iter()
        .find(|r| r.space == p.space && r.item == p.item && r.agent == p.agent)
        .cloned();
    if let Some(o) = &old
        && (o.path != path || o.kind != m.kind || o.project != project)
    {
        return Err("安装目标已变化，请先卸载旧版".into());
    }
    let mut e = Entry {
        id: format!("store-{}", ids::new_id()),
        space: p.space,
        item: p.item,
        agent: p.agent,
        name: p.metadata.name.clone(),
        slug: slug.clone(),
        version: p.version,
        digest: p.digest,
        kind: m.kind.clone(),
        pinned: p.version < p.latest,
        at: ids::now_ms(),
        path,
        created: false,
        shared,
        session,
        managed: String::new(),
        project,
        template: m.mcp.clone(),
        secrets: false,
    };
    if e.kind == "skill" {
        let i = m
            .files
            .iter()
            .position(|f| f.path == "SKILL.md")
            .ok_or("缺少 SKILL.md")?;
        validate_skill(&blobs[i])?;
    }
    let change = edit(&e, old.as_ref(), shared, Some((m, blobs)))?;
    let mut warnings = Vec::new();
    if cfg.is_none() {
        warnings.push("仅在该产品原生目录安装，DevPulse 尚未配置此派活驱动".into())
    }
    if !e.path.as_os_str().is_empty()
        && let Some(other) = reg
            .active
            .iter()
            .find(|o| o.path == e.path && o.agent != e.agent)
    {
        warnings.push(format!(
            "此路径与 {} 共用，修改会影响其他读取此文件的产品",
            other.agent
        ))
    }
    if !m.agents.contains(&e.agent) && !m.agents.iter().any(|a| a == "all") {
        warnings.push("作者未标注此产品，请核对兼容性".to_owned())
    }
    if unbound_project_session_rule {
        warnings.push("该项目尚未绑定本地目录，规则将作为 DevPulse 会话规则在派活时自动注入（终端直接运行不生效）；绑定目录后可卸载重装为原生文件".into())
    } else if e.session.is_some() {
        warnings.push("仅在 DevPulse 派活时注入，终端直接运行不生效".into())
    }
    if e.project.is_some() && change.is_some() {
        warnings.push("此文件写入项目工作目录，可能出现在 Git 变更中，请勿误提交".into())
    }
    if let Some(template) = &e.template {
        let key = |t: &McpTemplate| {
            if t.transport == "http" {
                super::mcp_merge::normalize_target_key_http(&t.url)
            } else {
                super::mcp_merge::normalize_stdio_target_key(&t.command, &t.args).1
            }
        };
        let target = key(template);
        if reg.active.iter().any(|o| {
            o.agent == e.agent
                && o.item != e.item
                && o.template.as_ref().is_some_and(|t| key(t) == target)
        }) {
            warnings.push("已安装的 MCP 指向同一服务，请检查是否重复".into());
        }
        for server in
            super::mcp_merge::discover_native_mcps_layered(&e.agent, root.as_deref(), Some(&home))
        {
            if server.name == e.slug || server.target_key == target {
                warnings.push(format!(
                    "原生 MCP「{}」同名或指向相同服务，请检查冲突",
                    server.name
                ));
            }
        }
    }
    if m.kind == "skill" {
        for scope in super::layout::scopes(&e.agent, root.as_deref(), Some(&home)) {
            for dir in scope.skills() {
                let other = dir.join(slug);
                if other != e.path && other.join("SKILL.md").is_file() {
                    warnings.push(format!(
                        "同名技能 {}，{}优先",
                        other.display(),
                        if spec.user_first {
                            "用户目录"
                        } else {
                            "项目目录"
                        }
                    ))
                }
            }
        }
    }
    let mut before = String::new();
    if let Some(c) = &change {
        e.managed = c.managed.clone();
        before = c.before.hash();
        e.created = matches!(c.before, Contents::Absent)
            || reg.active.iter().any(|r| r.path == e.path && r.created);
        if e.kind == "rule" {
            let rules = layout.rules();
            if let Some((winner, _)) = rules.iter().find(|(_, active)| *active)
                && spec.rule_mode == "first"
                && winner != &e.path
            {
                warnings.push(format!("{} 优先，当前规则可能不生效", winner.display()))
            }
            if spec.rule_cap > 0 && matches!(&c.after,Contents::File(s) if s.len()>spec.rule_cap) {
                warnings.push(format!(
                    "规则超过 {} KiB，尾部可能被截断",
                    spec.rule_cap / 1024
                ))
            }
        }
    }
    let token = sha256_hex(
        &serde_json::to_vec(&(
            &e.space,
            &e.item,
            &e.agent,
            &e.project,
            &e.path,
            &e.digest,
            e.version,
            p.latest,
            &p.metadata,
            &old,
            before,
            &warnings,
            &checked.report,
        ))
        .unwrap(),
    );
    if let Some((confirmed, values, pinned)) = apply {
        if confirmed != token {
            return Err("预览或本机内容已变化，请重新预览".into());
        }
        e.pinned |= pinned;
        e.secrets = e.template.is_some() && !values.is_empty();
        return replace(db, backend, reg, old, Some(e), change, values);
    }
    Ok(
        json!({"target":if m.kind=="mcp"||e.session.is_some() {format!("DevPulse · {} · {}",e.agent,e.slug)}else{e.path.display().to_string()},
        "before":change.as_ref().map(|c|&c.removed).or_else(||old.as_ref()?.session.as_ref()),"after":change.as_ref().map(|c|&c.added).or(e.session.as_ref()),
        "report":checked.report,"token":token,"warnings":warnings,"old":old}),
    )
}

pub(crate) fn session_rules(db: &Store, agent: &str, project: Option<&str>) -> String {
    load(db)
        .unwrap_or_default()
        .active
        .into_iter()
        .filter(|e| e.agent == agent && (e.project.is_none() || e.project.as_deref() == project))
        .filter_map(|e| e.session)
        .collect::<Vec<_>>()
        .join("\n")
}

fn validate_skill(bytes: &[u8]) -> Res<()> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| "技能正文编码无效")?
        .replace("\r\n", "\n");
    let error = "SKILL.md 需以有效的 YAML 头部声明 name 和 description";
    let (header, _) = text
        .trim_start_matches('\u{feff}')
        .strip_prefix("---\n")
        .and_then(|s| s.split_once("\n---"))
        .ok_or(error)?;
    let metadata: Value = serde_yaml_ng::from_str(header).map_err(|_| error)?;
    if ["name", "description"]
        .iter()
        .any(|k| metadata[*k].as_str().is_none_or(|s| s.trim().is_empty()))
    {
        return Err(error.into());
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::connectors::secrets::InMemoryConnectorKeyring;
    use devpulse_core::store_pkg::PkgFile;

    #[test]
    fn skill_header() {
        assert!(validate_skill(b"---\nname: check\ndescription: test\n---\nbody").is_ok());
        assert!(validate_skill(b"---\nname: check\n---").is_err());
    }

    #[test]
    fn project_rule_installs_as_session_rule_when_local_dir_unbound() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = Store::open(dir.path().join("devpulse.db")).unwrap();
        let space = db
            .upsert_team_space("https://hub.example.test", Some("team-1"), "示例团队")
            .unwrap();
        let proj = db
            .upsert_hub_project(&space.id, "hub-proj-1", "测试飞书联动", None, None)
            .unwrap();
        let files = vec![PkgFile::new(
            "RULE.md".into(),
            "仅当用户明确输入 B27 共享验收时，回复 STORE-B27-OK。".as_bytes(),
            false,
        )];
        let mk_meta = || Metadata {
            name: "devpulse-win-b27".into(),
            summary: "验收规则".into(),
            slug: "devpulse-win-b27".into(),
            changelog: "v1".into(),
        };
        let (inspected, _) =
            store_scan::inspect_with_mcp("rule", &["codex".into()], &files, &mk_meta(), None).unwrap();
        let mk_pkg = || {
            Box::new(Package {
                space: space.id.clone(),
                item: "item-1".into(),
                agent: "codex".into(),
                project: Some("hub-proj-1".into()),
                version: 1,
                latest: 1,
                digest: inspected.manifest.digest(),
                manifest: inspected.manifest.clone(),
                files: files.clone(),
                metadata: mk_meta(),
            })
        };
        crate::agents::set_enabled(&mut db, "codex", true).unwrap();
        let backend = InMemoryConnectorKeyring::default();
        let preview = run(&mut db, &backend, Request::Preview { package: mk_pkg() }).unwrap();
        assert!(preview["target"].as_str().unwrap().contains("DevPulse · codex · devpulse-win-b27"));
        assert!(preview["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap_or("").contains("尚未绑定本地目录")));
        let token = preview["token"].as_str().unwrap().to_string();
        run(
            &mut db,
            &backend,
            Request::Apply {
                package: mk_pkg(),
                token,
                values: Values::new(),
                pinned: false,
            },
        )
        .unwrap();

        let injected = session_rules(&db, "codex", Some(&proj.project.id));
        assert!(injected.contains("STORE-B27-OK"), "{injected}");
        // 不泄漏到其他项目
        assert!(session_rules(&db, "codex", Some("other-project")).is_empty());

        // 支持正常卸载
        let listed = run(&mut db, &backend, Request::List { space: space.id.clone() }).unwrap();
        let installed_id = listed["active"][0]["id"].as_str().unwrap().to_string();
        run(
            &mut db,
            &backend,
            Request::Remove {
                space: space.id.clone(),
                id: installed_id,
            },
        )
        .unwrap();
        assert!(session_rules(&db, "codex", Some(&proj.project.id)).is_empty());
    }
}
