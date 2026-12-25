//! Codex `config.toml` 类型诊断、schema 校验、原子备份回滚与一键修复。
//!
//! 约束：
//! - 仅在用户显式点击修复时写入 `~/.codex/config.toml`；
//! - 绝不向 UI 暴露配置文件原文或敏感内容，仅返回脱敏键路径、备份文件名与中文人话摘要；
//! - 写入前必须通过 TOML 语法与类型校验（存在本机 Codex 时同步用隔离 `CODEX_HOME` 执行 `codex features list` 校验）；
//! - 写入前先落盘 `.bak` 备份，写入后立即回读与复验，任一环节失败自动回滚原配置。

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use toml_edit::{DocumentMut, Item, TableLike, value};

const MANUAL: &str = "无法安全推断开关值。请打开 config.toml，按报错行手动检查 true / false。";
const IO: &str = "无法读写 Codex 配置，请检查目录权限和可用空间。";

const TOP_LEVEL_BOOL_KEYS: &[&str] = &[
    "check_for_update_on_startup",
    "hide_agent_reasoning",
    "show_raw_agent_reasoning",
    "disable_paste_burst",
    "suppress_unstable_features_warning",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodexConfigDiagnosis {
    pub config_path: String,
    pub config_dir: String,
    pub exists: bool,
    /// `ok` | `missing` | `wrong_bool` | `parse_error` | `other_error`
    pub status: String,
    pub issue_keys: Vec<String>,
    pub can_auto_repair: bool,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodexConfigRepairResult {
    pub config_path: String,
    pub config_dir: String,
    pub backup_file: String,
    pub fixed_keys: Vec<String>,
    pub message: String,
}

pub fn directory() -> Result<PathBuf, String> {
    std::env::var_os("CODEX_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| crate::env::home_dir().map(|p| p.join(".codex")))
        .filter(|p| p.is_absolute())
        .ok_or_else(|| "无法定位 Codex 配置目录".into())
}

#[derive(Debug, PartialEq, Eq)]
enum Check {
    Valid,
    WrongBool,
    Other,
}

// Validate with the installed version. In particular, newer Codex versions accept
// structured objects for some features. Do not flatten these based on key names.
async fn check_with_codex_cli(text: &str) -> Result<Option<Check>, String> {
    let Some(bin) = crate::codex::locate() else {
        return Ok(None);
    };
    let dir = tempfile::tempdir().map_err(|_| IO)?;
    let mut file = tempfile::Builder::new()
        .tempfile_in(dir.path())
        .map_err(|_| IO)?;
    file.write_all(text.as_bytes()).map_err(|_| IO)?;
    file.persist(dir.path().join("config.toml"))
        .map_err(|_| IO)?;
    let mut cmd = tokio::process::Command::new(&bin.path);
    crate::env::quiet_tokio(&mut cmd)
        .args(["features", "list"])
        .env("PATH", bin.path_env())
        .env("CODEX_HOME", dir.path())
        .current_dir(dir.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(8), cmd.output())
        .await
        .map_err(|_| "Codex 校验超时，未写入。".to_string())?
        .map_err(|_| "无法运行 Codex 校验，未写入。".to_string())?;
    let error = String::from_utf8_lossy(&out.stderr);
    Ok(Some(if out.status.success() {
        Check::Valid
    } else if error.contains("expected a boolean") || error.contains("expected boolean") {
        Check::WrongBool
    } else {
        Check::Other
    }))
}

fn boolean_from_misshaped_item(item: &Item) -> Option<bool> {
    if let Some(t) = item.as_table_like() {
        if t.len() != 1 {
            return None;
        }
        let v = t.get("enabled").or_else(|| t.get("value"))?;
        return v.as_bool().or_else(|| v.as_str()?.parse().ok());
    }
    item.as_str()?.parse().ok()
}

fn fix_switches(t: &mut dyn TableLike, prefix: &str, keys: &[&str], fixed: &mut Vec<String>) {
    for key in keys {
        if let Some(v) = t.get_mut(key)
            && let Some(b) = boolean_from_misshaped_item(v)
        {
            *v = value(b);
            let full = if prefix.is_empty() {
                (*key).to_string()
            } else {
                format!("{prefix}.{key}")
            };
            fixed.push(full);
        }
    }
}

fn collect_static_issues(doc: &DocumentMut) -> Vec<String> {
    let mut issues = Vec::new();
    for key in TOP_LEVEL_BOOL_KEYS {
        if let Some(v) = doc.get(key)
            && boolean_from_misshaped_item(v).is_some()
        {
            issues.push((*key).to_string());
        }
    }
    for section in ["mcp_servers", "plugins", "apps"] {
        if let Some(entries) = doc.get(section).and_then(Item::as_table_like) {
            let keys: &[&str] = if section == "mcp_servers" {
                &["enabled", "required"]
            } else {
                &["enabled"]
            };
            for (name, entry) in entries.iter() {
                if let Some(t) = entry.as_table_like() {
                    for k in keys {
                        if let Some(v) = t.get(k)
                            && boolean_from_misshaped_item(v).is_some()
                        {
                            issues.push(format!("{section}.{name}.{k}"));
                        }
                    }
                }
            }
        }
    }
    if let Some(skills) = doc
        .get("skills")
        .and_then(|s| s.get("config"))
        .and_then(Item::as_array_of_tables)
    {
        for (idx, skill) in skills.iter().enumerate() {
            if let Some(v) = skill.get("enabled")
                && boolean_from_misshaped_item(v).is_some()
            {
                issues.push(format!("skills.config[{idx}].enabled"));
            }
        }
    }
    if let Some(features) = doc.get("features").and_then(Item::as_table_like) {
        for (k, v) in features.iter() {
            if boolean_from_misshaped_item(v).is_some() {
                issues.push(format!("features.{k}"));
            }
        }
    }
    issues
}

fn fix_known(doc: &mut DocumentMut) -> Vec<String> {
    let mut fixed = Vec::new();
    fix_switches(doc.as_table_mut(), "", TOP_LEVEL_BOOL_KEYS, &mut fixed);
    for section in ["mcp_servers", "plugins", "apps"] {
        if let Some(entries) = doc.get_mut(section).and_then(Item::as_table_like_mut) {
            let keys: &[&str] = if section == "mcp_servers" {
                &["enabled", "required"]
            } else {
                &["enabled"]
            };
            let names: Vec<String> = entries.iter().map(|(k, _)| k.to_string()).collect();
            for name in names {
                if let Some(t) = entries.get_mut(&name).and_then(Item::as_table_like_mut) {
                    fix_switches(t, &format!("{section}.{name}"), keys, &mut fixed);
                }
            }
        }
    }
    if let Some(skills) = doc
        .get_mut("skills")
        .and_then(|s| s.get_mut("config"))
        .and_then(Item::as_array_of_tables_mut)
    {
        for (idx, skill) in skills.iter_mut().enumerate() {
            fix_switches(skill, &format!("skills.config[{idx}]"), &["enabled"], &mut fixed);
        }
    }
    fixed
}

/// 纯 Rust 离线修复（用于单元测试或未安装 Codex CLI 时按安全单键表规则修正）。
pub fn repair_document_offline(original: &str) -> Result<(String, Vec<String>), String> {
    let mut doc = original.parse::<DocumentMut>().map_err(|_| MANUAL.to_string())?;
    let mut fixed = fix_known(&mut doc);
    if let Some(features) = doc.get("features").and_then(Item::as_table_like) {
        let candidates: Vec<_> = features
            .iter()
            .filter_map(|(k, v)| Some((k.to_owned(), boolean_from_misshaped_item(v)?)))
            .collect();
        for (k, b) in candidates {
            doc["features"][&k] = value(b);
            fixed.push(format!("features.{k}"));
        }
    }
    let next = doc.to_string();
    let reparsed = next.parse::<DocumentMut>().map_err(|_| MANUAL.to_string())?;
    if !collect_static_issues(&reparsed).is_empty() {
        return Err(MANUAL.into());
    }
    Ok((next, fixed))
}

fn stage(dir: &Path, bytes: &[u8]) -> Result<NamedTempFile, String> {
    let mut f = NamedTempFile::new_in(dir).map_err(|_| IO)?;
    f.write_all(bytes)
        .and_then(|_| f.as_file().sync_all())
        .map_err(|_| IO)?;
    Ok(f)
}

/// 原子备份、写入、写后校验与失败自动回滚（统一写入保护入口）。
pub fn commit_with_backup_and_verify(
    path: &Path,
    old: &str,
    new: &str,
    verify: impl FnOnce(&Path) -> bool,
) -> Result<String, String> {
    if new.parse::<DocumentMut>().is_err() {
        return Err("新配置未通过 TOML 语法校验，已拒绝写入。".into());
    }
    let dir = path.parent().ok_or(IO)?;
    let next = stage(dir, new.as_bytes())?;
    let backup = dir.join(format!("config.toml.{}.bak", devpulse_core::ids::new_id()));
    stage(dir, old.as_bytes())?
        .persist_noclobber(&backup)
        .map_err(|_| IO)?;
    if !fs::symlink_metadata(path).is_ok_and(|s| s.is_file())
        || fs::read(path).ok().as_deref() != Some(old.as_bytes())
    {
        return Err("配置已被其他程序修改，已取消写入，请重新检查。".into());
    }
    next.persist(path).map_err(|_| IO)?;
    if !verify(path) {
        if fs::read(path).ok().as_deref() == Some(new.as_bytes())
            && let Ok(file) = stage(dir, old.as_bytes())
            && file.persist(path).is_ok()
        {
            return Err("写入后校验未通过，已自动回滚为原配置。".into());
        }
        return Err(format!(
            "写入校验失败且原文件已变更，未强行覆盖，请检查备份 {}",
            backup.display()
        ));
    }
    Ok(backup.file_name().unwrap().to_string_lossy().into_owned())
}

/// 只读诊断本机 Codex `config.toml`（绝不返回文件正文）。
pub async fn diagnose() -> Result<CodexConfigDiagnosis, String> {
    let dir = directory()?;
    let path = dir.join("config.toml");
    let config_dir = dir.to_string_lossy().into_owned();
    let config_path = path.to_string_lossy().into_owned();
    if !path.exists() {
        return Ok(CodexConfigDiagnosis {
            config_path,
            config_dir,
            exists: false,
            status: "missing".into(),
            issue_keys: Vec::new(),
            can_auto_repair: false,
            summary: "未找到用户级 config.toml（Codex 将使用默认设置）。".into(),
        });
    }
    let meta = fs::symlink_metadata(&path).map_err(|_| IO)?;
    if !meta.is_file() || meta.len() > 2 * 1024 * 1024 {
        return Ok(CodexConfigDiagnosis {
            config_path,
            config_dir,
            exists: true,
            status: "other_error".into(),
            issue_keys: Vec::new(),
            can_auto_repair: false,
            summary: "config.toml 不是常规小文件，无法自动检查，请手动查看。".into(),
        });
    }
    let original = fs::read_to_string(&path).map_err(|_| IO)?;
    let doc = match original.parse::<DocumentMut>() {
        Ok(d) => d,
        Err(_) => {
            return Ok(CodexConfigDiagnosis {
                config_path,
                config_dir,
                exists: true,
                status: "parse_error".into(),
                issue_keys: Vec::new(),
                can_auto_repair: false,
                summary: "config.toml 存在 TOML 语法错误，请打开配置目录手动修复。".into(),
            });
        }
    };
    let static_issues = collect_static_issues(&doc);
    match check_with_codex_cli(&original).await? {
        Some(Check::Valid) => Ok(CodexConfigDiagnosis {
            config_path,
            config_dir,
            exists: true,
            status: "ok".into(),
            issue_keys: Vec::new(),
            can_auto_repair: false,
            summary: "用户级 Codex config.toml 已通过校验。".into(),
        }),
        Some(Check::WrongBool) => Ok(CodexConfigDiagnosis {
            config_path,
            config_dir,
            exists: true,
            status: "wrong_bool".into(),
            can_auto_repair: !static_issues.is_empty(),
            summary: if static_issues.is_empty() {
                "检测到布尔开关类型错误（map/表被写在了布尔位置），请打开 config.toml 手动核对。".into()
            } else {
                format!(
                    "检测到 {} 处布尔开关类型错误（{}），可先自动备份后一键修复。",
                    static_issues.len(),
                    static_issues.join("、")
                )
            },
            issue_keys: static_issues,
        }),
        Some(Check::Other) => Ok(CodexConfigDiagnosis {
            config_path,
            config_dir,
            exists: true,
            status: "other_error".into(),
            issue_keys: static_issues,
            can_auto_repair: false,
            summary: "Codex 加载配置失败（非典型布尔类型错误），请打开配置目录手动检查。".into(),
        }),
        None => {
            if static_issues.is_empty() {
                Ok(CodexConfigDiagnosis {
                    config_path,
                    config_dir,
                    exists: true,
                    status: "ok".into(),
                    issue_keys: Vec::new(),
                    can_auto_repair: false,
                    summary: "未发现常见布尔类型错误（本机未检测到 codex CLI）。".into(),
                })
            } else {
                Ok(CodexConfigDiagnosis {
                    config_path,
                    config_dir,
                    exists: true,
                    status: "wrong_bool".into(),
                    can_auto_repair: true,
                    summary: format!(
                        "检测到 {} 处布尔开关类型错误（{}），可先自动备份后一键修复。",
                        static_issues.len(),
                        static_issues.join("、")
                    ),
                    issue_keys: static_issues,
                })
            }
        }
    }
}

/// 一键安全修复本机 Codex `config.toml`（先校验与备份，写后复验，失败自动回滚）。
pub async fn repair() -> Result<CodexConfigRepairResult, String> {
    static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = LOCK.try_lock().map_err(|_| "正在修复中，请勿重复操作。")?;
    let dir = directory()?;
    let path = dir.join("config.toml");
    let config_dir = dir.to_string_lossy().into_owned();
    let config_path = path.to_string_lossy().into_owned();
    let meta = fs::symlink_metadata(&path).map_err(|_| IO)?;
    if !meta.is_file() || meta.len() > 2 * 1024 * 1024 {
        return Err(MANUAL.into());
    }
    let original = fs::read_to_string(&path).map_err(|_| IO)?;
    let mut doc = original.parse::<DocumentMut>().map_err(|_| MANUAL)?;
    let cli_check = check_with_codex_cli(&original).await?;
    match cli_check {
        Some(Check::Valid) => {
            return Err(
                "用户配置已通过校验，请检查项目内 .codex/config.toml 或重启 Codex 后重试。".into(),
            );
        }
        Some(Check::Other) => return Err(MANUAL.into()),
        Some(Check::WrongBool) | None => {}
    }

    let mut fixed = fix_known(&mut doc);
    if let Some(features) = doc.get("features").and_then(Item::as_table_like) {
        let candidates: Vec<_> = features
            .iter()
            .filter_map(|(k, v)| Some((k.to_owned(), v.clone(), boolean_from_misshaped_item(v)?)))
            .collect();
        for (k, v, b) in candidates {
            let should_flatten = if cli_check.is_some() {
                let mut probe = DocumentMut::new();
                probe["features"][&k] = v;
                check_with_codex_cli(&probe.to_string()).await? == Some(Check::WrongBool)
            } else {
                true
            };
            if should_flatten {
                doc["features"][&k] = value(b);
                fixed.push(format!("features.{k}"));
            }
        }
    }
    let next = doc.to_string();
    if fixed.is_empty() || next.parse::<DocumentMut>().is_err() {
        return Err(MANUAL.into());
    }
    if cli_check.is_some() && check_with_codex_cli(&next).await? != Some(Check::Valid) {
        return Err(MANUAL.into());
    }
    let backup_file = commit_with_backup_and_verify(&path, &original, &next, |p| {
        fs::read_to_string(p).is_ok_and(|v| v == next && v.parse::<DocumentMut>().is_ok())
    })?;
    let message = format!(
        "已备份原配置为 {}，并修正 {} 处布尔类型项（{}）。",
        backup_file,
        fixed.len(),
        fixed.join("、")
    );
    Ok(CodexConfigRepairResult {
        config_path,
        config_dir,
        backup_file,
        fixed_keys: fixed,
        message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repairs_features_and_mcp_enabled_tables_while_preserving_structured_features() {
        let broken = r#"
# keep my comment
check_for_update_on_startup = "false"

[features]
shell_tool = { enabled = true }

[features.multi_agent]
enabled = true

[features.structured_obj]
enabled = true
mode = "strict"

[mcp_servers.docs]
command = "npx"
enabled = { enabled = false }
required = "true"
"#;
        let (fixed_text, fixed_keys) = repair_document_offline(broken).unwrap();
        assert!(fixed_text.contains("# keep my comment"));
        assert!(fixed_keys.contains(&"check_for_update_on_startup".to_string()));
        assert!(fixed_keys.contains(&"features.shell_tool".to_string()));
        assert!(fixed_keys.contains(&"features.multi_agent".to_string()));
        assert!(fixed_keys.contains(&"mcp_servers.docs.enabled".to_string()));
        assert!(fixed_keys.contains(&"mcp_servers.docs.required".to_string()));
        assert!(!fixed_keys.contains(&"features.structured_obj".to_string()), "多键结构化特性不得拍扁");

        let parsed = fixed_text.parse::<DocumentMut>().unwrap();
        assert_eq!(parsed["check_for_update_on_startup"].as_bool(), Some(false));
        assert_eq!(parsed["features"]["shell_tool"].as_bool(), Some(true));
        assert_eq!(parsed["features"]["multi_agent"].as_bool(), Some(true));
        assert!(parsed["features"]["structured_obj"].is_table_like());
        assert_eq!(parsed["mcp_servers"]["docs"]["enabled"].as_bool(), Some(false));
        assert_eq!(parsed["mcp_servers"]["docs"]["required"].as_bool(), Some(true));
    }

    #[test]
    fn commit_creates_backup_and_rolls_back_when_post_write_verification_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let original = "[features]\nmulti_agent = { enabled = true }\n";
        let repaired = "[features]\nmulti_agent = true\n";
        fs::write(&path, original).unwrap();

        // 校验失败时必须自动回滚原配置，且保留备份
        let err = commit_with_backup_and_verify(&path, original, repaired, |_| false).unwrap_err();
        assert!(err.contains("回滚"), "{err}");
        assert_eq!(fs::read_to_string(&path).unwrap(), original);

        // 校验通过时落盘新配置并返回备份文件名
        let bak = commit_with_backup_and_verify(&path, original, repaired, |p| {
            fs::read_to_string(p).is_ok_and(|s| s == repaired)
        })
        .unwrap();
        assert!(bak.starts_with("config.toml.") && bak.ends_with(".bak"));
        assert_eq!(fs::read_to_string(&path).unwrap(), repaired);
        assert_eq!(fs::read_to_string(dir.path().join(&bak)).unwrap(), original);
    }
}
