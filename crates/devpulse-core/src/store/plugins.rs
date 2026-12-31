//! 本机插件安装登记表（`local_plugin_installs_v1`）。
//!
//! 架构红线：
//! - 纯本机表，**绝不写入 `change_log`**，不随 GitHub 多设备同步外传；
//! - 首次安装钉住 `author_pubkey`（TOFU）：后续升级若作者签名公钥变更，硬拦截拒绝覆盖；
//! - 升级版本新增 `[permissions]` 时自动置 `enabled = 0`、`disabled_reason = 'pending_permissions'`，
//!   并将待确认新权限写入 `pending_permissions_json`，直至用户显式确认后才放行激活；
//! - 共享中心标记 `security_flag = 1` 或连续 3 次崩溃熔断时，立即置 `enabled = 0` 并记录原因。

use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Result, Store, StoreError};
use crate::ids::now_ms;
use crate::plugin_pkg::{
    PermissionDiff, PluginManifest, PluginPermissions, diff_permissions,
};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS local_plugin_installs_v1 (
  slug                     TEXT PRIMARY KEY,
  name                     TEXT NOT NULL,
  version                  TEXT NOT NULL,
  plugin_api_version       TEXT NOT NULL DEFAULT '1.0',
  summary                  TEXT NOT NULL DEFAULT '',
  author                   TEXT NOT NULL DEFAULT '',
  author_pubkey            TEXT,
  digest                   TEXT NOT NULL,
  source_kind              TEXT NOT NULL CHECK (source_kind IN ('mpkg','url','dev_link','hub_store')),
  source_ref               TEXT NOT NULL DEFAULT '',
  hub_space_id             TEXT,
  hub_item_id              TEXT,
  hub_version              INTEGER,
  install_dir              TEXT NOT NULL,
  manifest_json            TEXT NOT NULL,
  granted_permissions_json TEXT NOT NULL DEFAULT '{}',
  pending_permissions_json TEXT,
  project_scope            TEXT NOT NULL DEFAULT 'all' CHECK (project_scope IN ('all','selected')),
  enabled_project_ids_json TEXT NOT NULL DEFAULT '[]',
  config_json              TEXT NOT NULL DEFAULT '{}',
  enabled                  INTEGER NOT NULL DEFAULT 1,
  disabled_reason          TEXT,
  security_flagged         INTEGER NOT NULL DEFAULT 0,
  crash_count              INTEGER NOT NULL DEFAULT 0,
  last_error               TEXT,
  installed_at             INTEGER NOT NULL,
  updated_at               INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_local_plugins_hub_item ON local_plugin_installs_v1(hub_space_id, hub_item_id);
"#;

pub const PLUGIN_CIRCUIT_BREAKER_THRESHOLD: u32 = 3;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalPluginRecord {
    pub slug: String,
    pub name: String,
    pub version: String,
    pub plugin_api_version: String,
    pub summary: String,
    pub author: String,
    pub author_pubkey: Option<String>,
    pub digest: String,
    /// `mpkg` | `url` | `dev_link` | `hub_store`
    pub source_kind: String,
    pub source_ref: String,
    pub hub_space_id: Option<String>,
    pub hub_item_id: Option<String>,
    pub hub_version: Option<i64>,
    pub install_dir: String,
    pub manifest: PluginManifest,
    pub granted_permissions: PluginPermissions,
    pub pending_permissions: Option<PluginPermissions>,
    /// `all` | `selected`
    pub project_scope: String,
    pub enabled_project_ids: Vec<String>,
    pub config: Value,
    pub enabled: bool,
    pub disabled_reason: Option<String>,
    pub security_flagged: bool,
    pub crash_count: u32,
    pub last_error: Option<String>,
    pub installed_at: i64,
    pub updated_at: i64,
}

impl LocalPluginRecord {
    pub fn matches_project(&self, project_id: Option<&str>) -> bool {
        if !self.enabled || self.security_flagged || self.pending_permissions.is_some() {
            return false;
        }
        if self.project_scope == "selected" {
            let Some(pid) = project_id.map(str::trim).filter(|s| !s.is_empty()) else {
                return false;
            };
            self.enabled_project_ids.iter().any(|id| id == pid)
        } else {
            true
        }
    }

    pub fn pending_permission_diff(&self) -> Option<PermissionDiff> {
        self.pending_permissions
            .as_ref()
            .map(|pending| diff_permissions(&self.granted_permissions, pending))
    }
}

pub struct UpsertPluginInput {
    pub manifest: PluginManifest,
    pub digest: String,
    pub author_pubkey: Option<String>,
    pub source_kind: String,
    pub source_ref: String,
    pub hub_space_id: Option<String>,
    pub hub_item_id: Option<String>,
    pub hub_version: Option<i64>,
    pub install_dir: String,
    /// 安装时用户在预览弹窗中已显式点确认当前权限清单。
    pub permissions_confirmed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct PluginInstallOutcome {
    pub record: LocalPluginRecord,
    pub is_upgrade: bool,
    pub suspended_for_permissions: bool,
    pub suspended_for_api_version: bool,
    pub permission_diff: Option<PermissionDiff>,
}

fn map_plugin_row(r: &Row<'_>) -> rusqlite::Result<LocalPluginRecord> {
    let manifest_raw: String = r.get(14)?;
    let granted_raw: String = r.get(15)?;
    let pending_raw: Option<String> = r.get(16)?;
    let projects_raw: String = r.get(18)?;
    let config_raw: String = r.get(19)?;

    let manifest: PluginManifest = serde_json::from_str(&manifest_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(14, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let granted_permissions: PluginPermissions =
        serde_json::from_str(&granted_raw).unwrap_or_default();
    let pending_permissions: Option<PluginPermissions> = pending_raw
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok());
    let enabled_project_ids: Vec<String> =
        serde_json::from_str(&projects_raw).unwrap_or_default();
    let config: Value =
        serde_json::from_str(&config_raw).unwrap_or_else(|_| Value::Object(Default::default()));

    Ok(LocalPluginRecord {
        slug: r.get(0)?,
        name: r.get(1)?,
        version: r.get(2)?,
        plugin_api_version: r.get(3)?,
        summary: r.get(4)?,
        author: r.get(5)?,
        author_pubkey: r.get(6)?,
        digest: r.get(7)?,
        source_kind: r.get(8)?,
        source_ref: r.get(9)?,
        hub_space_id: r.get(10)?,
        hub_item_id: r.get(11)?,
        hub_version: r.get(12)?,
        install_dir: r.get(13)?,
        manifest,
        granted_permissions,
        pending_permissions,
        project_scope: r.get(17)?,
        enabled_project_ids,
        config,
        enabled: r.get::<_, i64>(20)? != 0,
        disabled_reason: r.get(21)?,
        security_flagged: r.get::<_, i64>(22)? != 0,
        crash_count: r.get::<_, i64>(23)?.max(0) as u32,
        last_error: r.get(24)?,
        installed_at: r.get(25)?,
        updated_at: r.get(26)?,
    })
}

const SELECT_COLS: &str = "
SELECT slug, name, version, plugin_api_version, summary, author, author_pubkey, digest,
       source_kind, source_ref, hub_space_id, hub_item_id, hub_version, install_dir,
       manifest_json, granted_permissions_json, pending_permissions_json,
       project_scope, enabled_project_ids_json, config_json,
       enabled, disabled_reason, security_flagged, crash_count, last_error,
       installed_at, updated_at
FROM local_plugin_installs_v1";

impl Store {
    pub fn list_plugins(&self) -> Result<Vec<LocalPluginRecord>> {
        let mut st = self
            .conn
            .prepare(&format!("{SELECT_COLS} ORDER BY installed_at ASC, slug ASC"))?;
        let rows = st
            .query_map([], map_plugin_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn get_plugin(&self, slug: &str) -> Result<Option<LocalPluginRecord>> {
        Ok(self
            .conn
            .query_row(
                &format!("{SELECT_COLS} WHERE slug = ?1"),
                params![slug],
                map_plugin_row,
            )
            .optional()?)
    }

    /// 安装或升级插件（纯本机写入，不写 `change_log`）。
    ///
    /// 安全门禁：
    /// 1. TOFU 公钥钉住：已记录 `author_pubkey` 时，若新版本公钥不同（或降级为无签名），硬拦截拒绝；
    /// 2. 主协议版本兼容：若 `plugin_api_version` 主版本 != 1，安装为挂起态（`enabled=0, disabled_reason='api_incompatible'`）；
    /// 3. 永不静默提权：升级时若新权限超出已授予权限且 `permissions_confirmed == false`，自动置为停用挂起。
    pub fn upsert_plugin_install(&mut self, input: UpsertPluginInput) -> Result<PluginInstallOutcome> {
        if !matches!(
            input.source_kind.as_str(),
            "mpkg" | "url" | "dev_link" | "hub_store"
        ) {
            return Err(StoreError::Invalid(format!(
                "无效的插件安装来源：{}",
                input.source_kind
            )));
        }
        let slug = input.manifest.slug.clone();
        let existing = self.get_plugin(&slug)?;
        let now = now_ms();

        // 1. TOFU 公钥钉住核验
        if let Some(prev) = &existing
            && let Some(pinned) = prev.author_pubkey.as_deref().map(str::trim).filter(|s| !s.is_empty())
        {
            let incoming = input
                .author_pubkey
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    StoreError::Invalid(
                        "ERR_PUBKEY_CHANGED: 已签名插件不允许被无签名版本覆盖".into(),
                    )
                })?;
            if incoming != pinned {
                return Err(StoreError::Invalid(
                    "ERR_PUBKEY_CHANGED: 作者签名密钥变更，疑似供应链篡改".into(),
                ));
            }
        }

        let api_ok = input.manifest.is_api_compatible();
        let is_upgrade = existing.is_some();

        let (granted, pending, diff_opt, mut enabled, mut disabled_reason) =
            if let Some(prev) = &existing {
                let diff = diff_permissions(&prev.granted_permissions, &input.manifest.permissions);
                if diff.has_escalation() && !input.permissions_confirmed {
                    (
                        prev.granted_permissions.clone(),
                        Some(input.manifest.permissions.clone()),
                        Some(diff),
                        false,
                        Some("pending_permissions".to_string()),
                    )
                } else {
                    (
                        input.manifest.permissions.clone(),
                        None,
                        diff.has_escalation().then_some(diff),
                        prev.enabled && !prev.security_flagged,
                        if prev.security_flagged {
                            prev.disabled_reason.clone()
                        } else {
                            None
                        },
                    )
                }
            } else if input.permissions_confirmed {
                (input.manifest.permissions.clone(), None, None, true, None)
            } else {
                (
                    PluginPermissions::default(),
                    Some(input.manifest.permissions.clone()),
                    Some(diff_permissions(
                        &PluginPermissions::default(),
                        &input.manifest.permissions,
                    )),
                    false,
                    Some("pending_permissions".to_string()),
                )
            };

        if !api_ok {
            enabled = false;
            disabled_reason = Some("api_incompatible".to_string());
        }

        // 用 schema default 初始化新增配置项，保留用户已填配置
        let mut config_map = existing
            .as_ref()
            .and_then(|e| e.config.as_object().cloned())
            .unwrap_or_default();
        for (k, prop) in &input.manifest.config_schema.properties {
            if !config_map.contains_key(k)
                && let Some(def) = &prop.default
            {
                config_map.insert(k.clone(), def.clone());
            }
        }

        let author_pubkey = input
            .author_pubkey
            .or_else(|| existing.as_ref().and_then(|e| e.author_pubkey.clone()));
        let project_scope = existing
            .as_ref()
            .map(|e| e.project_scope.clone())
            .unwrap_or_else(|| "all".to_string());
        let enabled_project_ids = existing
            .as_ref()
            .map(|e| e.enabled_project_ids.clone())
            .unwrap_or_default();
        let security_flagged = existing.as_ref().is_some_and(|e| e.security_flagged);
        if security_flagged {
            enabled = false;
        }
        let installed_at = existing.as_ref().map(|e| e.installed_at).unwrap_or(now);

        let manifest_json = serde_json::to_string(&input.manifest)?;
        let granted_json = serde_json::to_string(&granted)?;
        let pending_json = pending.as_ref().map(serde_json::to_string).transpose()?;
        let projects_json = serde_json::to_string(&enabled_project_ids)?;
        let config_json = serde_json::to_string(&Value::Object(config_map))?;

        self.conn.execute(
            "INSERT INTO local_plugin_installs_v1 (
               slug, name, version, plugin_api_version, summary, author, author_pubkey, digest,
               source_kind, source_ref, hub_space_id, hub_item_id, hub_version, install_dir,
               manifest_json, granted_permissions_json, pending_permissions_json,
               project_scope, enabled_project_ids_json, config_json,
               enabled, disabled_reason, security_flagged, crash_count, last_error,
               installed_at, updated_at
             ) VALUES (
               ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
               ?9, ?10, ?11, ?12, ?13, ?14,
               ?15, ?16, ?17,
               ?18, ?19, ?20,
               ?21, ?22, ?23, 0, NULL,
               ?24, ?25
             )
             ON CONFLICT(slug) DO UPDATE SET
               name=excluded.name,
               version=excluded.version,
               plugin_api_version=excluded.plugin_api_version,
               summary=excluded.summary,
               author=excluded.author,
               author_pubkey=excluded.author_pubkey,
               digest=excluded.digest,
               source_kind=excluded.source_kind,
               source_ref=excluded.source_ref,
               hub_space_id=excluded.hub_space_id,
               hub_item_id=excluded.hub_item_id,
               hub_version=excluded.hub_version,
               install_dir=excluded.install_dir,
               manifest_json=excluded.manifest_json,
               granted_permissions_json=excluded.granted_permissions_json,
               pending_permissions_json=excluded.pending_permissions_json,
               config_json=excluded.config_json,
               enabled=excluded.enabled,
               disabled_reason=excluded.disabled_reason,
               crash_count=0,
               last_error=NULL,
               updated_at=excluded.updated_at",
            params![
                slug,
                input.manifest.name,
                input.manifest.version,
                input.manifest.plugin_api_version,
                input.manifest.summary,
                input.manifest.author,
                author_pubkey,
                input.digest,
                input.source_kind,
                input.source_ref,
                input.hub_space_id,
                input.hub_item_id,
                input.hub_version,
                input.install_dir,
                manifest_json,
                granted_json,
                pending_json,
                project_scope,
                projects_json,
                config_json,
                i64::from(enabled),
                disabled_reason,
                i64::from(security_flagged),
                installed_at,
                now,
            ],
        )?;

        let record = self
            .get_plugin(&slug)?
            .ok_or_else(|| StoreError::NotFound(slug))?;
        Ok(PluginInstallOutcome {
            suspended_for_permissions: record.pending_permissions.is_some(),
            suspended_for_api_version: !api_ok,
            is_upgrade,
            permission_diff: diff_opt,
            record,
        })
    }

    /// 用户在差异预览弹窗确认新权限后激活插件。
    pub fn confirm_plugin_permissions(&mut self, slug: &str) -> Result<LocalPluginRecord> {
        let cur = self
            .get_plugin(slug)?
            .ok_or_else(|| StoreError::NotFound(slug.to_string()))?;
        if cur.security_flagged {
            return Err(StoreError::Invalid(
                "该插件已被团队共享中心标记安全问题，禁止启用".into(),
            ));
        }
        if !cur.manifest.is_api_compatible() {
            return Err(StoreError::Invalid(format!(
                "该插件要求的协议版本 {} 与当前客户端不兼容，请升级客户端",
                cur.plugin_api_version
            )));
        }
        let next_granted = cur
            .pending_permissions
            .unwrap_or(cur.manifest.permissions.clone());
        let granted_json = serde_json::to_string(&next_granted)?;
        self.conn.execute(
            "UPDATE local_plugin_installs_v1
             SET granted_permissions_json=?1, pending_permissions_json=NULL,
                 enabled=1, disabled_reason=NULL, crash_count=0, updated_at=?2
             WHERE slug=?3",
            params![granted_json, now_ms(), slug],
        )?;
        self.get_plugin(slug)?
            .ok_or_else(|| StoreError::NotFound(slug.to_string()))
    }

    pub fn set_plugin_enabled(&mut self, slug: &str, enabled: bool) -> Result<LocalPluginRecord> {
        let cur = self
            .get_plugin(slug)?
            .ok_or_else(|| StoreError::NotFound(slug.to_string()))?;
        if enabled {
            if cur.security_flagged {
                return Err(StoreError::Invalid(
                    "该插件已被共享中心标记安全问题，无法启用".into(),
                ));
            }
            if cur.pending_permissions.is_some() {
                return Err(StoreError::Invalid(
                    "该插件有新增权限待确认，请先核对并确认权限后再启用".into(),
                ));
            }
            if !cur.manifest.is_api_compatible() {
                return Err(StoreError::Invalid(format!(
                    "插件协议版本 {} 与当前宿主不兼容",
                    cur.plugin_api_version
                )));
            }
        }
        let reason = if enabled {
            None
        } else {
            Some("user_disabled")
        };
        self.conn.execute(
            "UPDATE local_plugin_installs_v1
             SET enabled=?1, disabled_reason=?2,
                 crash_count=CASE WHEN ?1=1 THEN 0 ELSE crash_count END,
                 last_error=CASE WHEN ?1=1 THEN NULL ELSE last_error END,
                 updated_at=?3
             WHERE slug=?4",
            params![i64::from(enabled), reason, now_ms(), slug],
        )?;
        self.get_plugin(slug)?
            .ok_or_else(|| StoreError::NotFound(slug.to_string()))
    }

    pub fn save_plugin_settings(
        &mut self,
        slug: &str,
        project_scope: &str,
        enabled_project_ids: &[String],
        config: &Value,
    ) -> Result<LocalPluginRecord> {
        if !matches!(project_scope, "all" | "selected") {
            return Err(StoreError::Invalid("project_scope 只能是 all 或 selected".into()));
        }
        if !config.is_object() {
            return Err(StoreError::Invalid("插件配置必须为 JSON 对象".into()));
        }
        let cur = self
            .get_plugin(slug)?
            .ok_or_else(|| StoreError::NotFound(slug.to_string()))?;
        // 拒绝往 config_json 存入已在 permissions.secrets 声明的密钥槽位
        let secret_keys: std::collections::HashSet<&str> = cur
            .manifest
            .permissions
            .secrets
            .iter()
            .map(|s| s.key.as_str())
            .collect();
        if let Some(obj) = config.as_object() {
            for k in obj.keys() {
                if secret_keys.contains(k.as_str()) {
                    return Err(StoreError::Invalid(format!(
                        "凭据字段 {k} 只能写入系统凭据库，禁止写入 SQLite config_json"
                    )));
                }
            }
        }
        let projects_json = serde_json::to_string(enabled_project_ids)?;
        let config_json = serde_json::to_string(config)?;
        self.conn.execute(
            "UPDATE local_plugin_installs_v1
             SET project_scope=?1, enabled_project_ids_json=?2, config_json=?3, updated_at=?4
             WHERE slug=?5",
            params![project_scope, projects_json, config_json, now_ms(), slug],
        )?;
        self.get_plugin(slug)?
            .ok_or_else(|| StoreError::NotFound(slug.to_string()))
    }

    /// 记录一次插件子进程超时或异常退出；连续达到 3 次时自动停用熔断，返回 `(record, tripped_breaker)`。
    pub fn record_plugin_failure(
        &mut self,
        slug: &str,
        redacted_error: &str,
    ) -> Result<(LocalPluginRecord, bool)> {
        let cur = self
            .get_plugin(slug)?
            .ok_or_else(|| StoreError::NotFound(slug.to_string()))?;
        let next_crashes = cur.crash_count.saturating_add(1);
        let tripped = cur.enabled && next_crashes >= PLUGIN_CIRCUIT_BREAKER_THRESHOLD;
        let next_enabled = if tripped { false } else { cur.enabled };
        let next_reason = if tripped {
            Some("circuit_breaker_tripped".to_string())
        } else {
            cur.disabled_reason.clone()
        };
        let clean_err: String = crate::sanitize::scan_and_redact_text(redacted_error)
            .redacted
            .chars()
            .take(500)
            .collect();
        self.conn.execute(
            "UPDATE local_plugin_installs_v1
             SET crash_count=?1, last_error=?2, enabled=?3, disabled_reason=?4, updated_at=?5
             WHERE slug=?6",
            params![
                i64::from(next_crashes),
                clean_err,
                i64::from(next_enabled),
                next_reason,
                now_ms(),
                slug,
            ],
        )?;
        let updated = self
            .get_plugin(slug)?
            .ok_or_else(|| StoreError::NotFound(slug.to_string()))?;
        Ok((updated, tripped))
    }

    pub fn record_plugin_healthy(&mut self, slug: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE local_plugin_installs_v1
             SET crash_count=0, last_error=NULL, updated_at=?1
             WHERE slug=?2 AND (crash_count > 0 OR last_error IS NOT NULL)",
            params![now_ms(), slug],
        )?;
        Ok(())
    }

    /// 共享中心管理员勾选 `security_flag = 1` 时，自动停用所有关联该条目的本机插件（保留数据目录不物理删盘）。
    /// 返回本次被新停用的插件列表（用于终止子进程并弹窗提示）。
    pub fn apply_hub_plugin_security_flag(
        &mut self,
        hub_space_id: &str,
        hub_item_id: &str,
        security_flagged: bool,
        reason: Option<&str>,
    ) -> Result<Vec<LocalPluginRecord>> {
        let matched: Vec<LocalPluginRecord> = self
            .list_plugins()?
            .into_iter()
            .filter(|p| {
                p.hub_space_id.as_deref() == Some(hub_space_id)
                    && p.hub_item_id.as_deref() == Some(hub_item_id)
            })
            .collect();
        if matched.is_empty() {
            return Ok(Vec::new());
        }
        let mut newly_disabled = Vec::new();
        let now = now_ms();
        let clean_reason = reason
            .map(|r| crate::sanitize::scan_and_redact_text(r).redacted)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "团队共享中心标记该插件存在安全问题，已自动停用".into());
        for p in matched {
            if security_flagged {
                let was_active_or_unflagged = p.enabled || !p.security_flagged;
                self.conn.execute(
                    "UPDATE local_plugin_installs_v1
                     SET enabled=0, security_flagged=1, disabled_reason='hub_security_flag',
                         last_error=?1, updated_at=?2
                     WHERE slug=?3",
                    params![clean_reason, now, p.slug],
                )?;
                if was_active_or_unflagged
                    && let Some(rec) = self.get_plugin(&p.slug)?
                {
                    newly_disabled.push(rec);
                }
            } else if p.security_flagged {
                // 管理员恢复上架并解除安全标记时，仅解除锁定，不自动重新开启运行
                self.conn.execute(
                    "UPDATE local_plugin_installs_v1
                     SET security_flagged=0, disabled_reason='user_disabled', updated_at=?1
                     WHERE slug=?2",
                    params![now, p.slug],
                )?;
            }
        }
        Ok(newly_disabled)
    }

    pub fn remove_plugin(&mut self, slug: &str) -> Result<Option<LocalPluginRecord>> {
        let prev = self.get_plugin(slug)?;
        if prev.is_some() {
            self.conn.execute(
                "DELETE FROM local_plugin_installs_v1 WHERE slug=?1",
                params![slug],
            )?;
        }
        Ok(prev)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin_pkg::parse_and_validate_manifest;
    use serde_json::json;

    const V1_TOML: &str = r#"
schema_version = 1
slug = "demo-kb"
name = "示例知识源"
version = "0.1.0"
plugin_api_version = "1.0"
author = "timonx"

[permissions]
fs = ["plugin_data"]
net = ["https://docs.example.com:443"]

[[permissions.secrets]]
key = "DEMO_TOKEN"
label = "访问令牌"
required = true

[permissions.process]
runtime = "node"
entrypoint = "index.mjs"

[[contributes.kb_sources]]
id = "demo"
title = "示例文档"

[config_schema.properties.repo]
type = "string"
title = "仓库路径"
default = "team/main"
"#;

    #[test]
    fn plugin_table_never_writes_change_log_and_enforces_tofu_escalation_and_breaker() {
        let mut store = Store::open_in_memory().unwrap();
        let seq_before: i64 = store
            .conn
            .query_row("SELECT COALESCE(MAX(seq), 0) FROM change_log", [], |r| {
                r.get(0)
            })
            .unwrap();

        let m1 = parse_and_validate_manifest(V1_TOML).unwrap();
        let out1 = store
            .upsert_plugin_install(UpsertPluginInput {
                manifest: m1.clone(),
                digest: "digest-v1".into(),
                author_pubkey: Some("pubkey-A".into()),
                source_kind: "hub_store".into(),
                source_ref: "item-1".into(),
                hub_space_id: Some("space-team".into()),
                hub_item_id: Some("item-1".into()),
                hub_version: Some(1),
                install_dir: "/tmp/plugins/demo-kb".into(),
                permissions_confirmed: true,
            })
            .unwrap();
        assert!(out1.record.enabled);
        assert_eq!(out1.record.config["repo"], json!("team/main"));

        // 1. 升级同权限 v0.1.1 -> 保持启用
        let mut m1_patch = m1.clone();
        m1_patch.version = "0.1.1".into();
        let out_patch = store
            .upsert_plugin_install(UpsertPluginInput {
                manifest: m1_patch.clone(),
                digest: "digest-v1.1".into(),
                author_pubkey: Some("pubkey-A".into()),
                source_kind: "hub_store".into(),
                source_ref: "item-1".into(),
                hub_space_id: Some("space-team".into()),
                hub_item_id: Some("item-1".into()),
                hub_version: Some(2),
                install_dir: "/tmp/plugins/demo-kb".into(),
                permissions_confirmed: false,
            })
            .unwrap();
        assert!(out_patch.record.enabled);
        assert!(!out_patch.suspended_for_permissions);

        // 2. 换公钥更新 -> TOFU 硬拦截
        let err_key = store
            .upsert_plugin_install(UpsertPluginInput {
                manifest: m1_patch,
                digest: "digest-evil".into(),
                author_pubkey: Some("pubkey-EVIL".into()),
                source_kind: "hub_store".into(),
                source_ref: "item-1".into(),
                hub_space_id: Some("space-team".into()),
                hub_item_id: Some("item-1".into()),
                hub_version: Some(3),
                install_dir: "/tmp/plugins/demo-kb".into(),
                permissions_confirmed: true,
            })
            .unwrap_err();
        assert!(err_key.to_string().contains("ERR_PUBKEY_CHANGED"));

        // 3. 升级 v0.2.0 新增 workspace_read 权限但未确认 -> 自动挂起停用
        let mut m2 = m1.clone();
        m2.version = "0.2.0".into();
        m2.permissions.fs.push("workspace_read".into());
        let out2 = store
            .upsert_plugin_install(UpsertPluginInput {
                manifest: m2,
                digest: "digest-v2".into(),
                author_pubkey: Some("pubkey-A".into()),
                source_kind: "hub_store".into(),
                source_ref: "item-1".into(),
                hub_space_id: Some("space-team".into()),
                hub_item_id: Some("item-1".into()),
                hub_version: Some(4),
                install_dir: "/tmp/plugins/demo-kb".into(),
                permissions_confirmed: false,
            })
            .unwrap();
        assert!(!out2.record.enabled);
        assert!(out2.suspended_for_permissions);
        assert!(store.set_plugin_enabled("demo-kb", true).is_err());

        // 用户确认新增权限后恢复启用
        let confirmed = store.confirm_plugin_permissions("demo-kb").unwrap();
        assert!(confirmed.enabled);
        assert!(
            confirmed
                .granted_permissions
                .fs
                .contains(&"workspace_read".to_string())
        );

        // 4. 禁止把 secret 槽位塞进 SQLite config_json
        assert!(
            store
                .save_plugin_settings("demo-kb", "all", &[], &json!({"DEMO_TOKEN": "secret"}))
                .is_err()
        );

        // 5. 连续 3 次崩溃触发熔断自动停用
        assert!(!store.record_plugin_failure("demo-kb", "timeout 1").unwrap().1);
        assert!(!store.record_plugin_failure("demo-kb", "timeout 2").unwrap().1);
        let (tripped_rec, tripped) = store.record_plugin_failure("demo-kb", "timeout 3").unwrap();
        assert!(tripped);
        assert!(!tripped_rec.enabled);
        assert_eq!(
            tripped_rec.disabled_reason.as_deref(),
            Some("circuit_breaker_tripped")
        );

        // 手动重新开启后，共享中心下发 security_flag = 1 立即停用且不可再开启
        store.set_plugin_enabled("demo-kb", true).unwrap();
        let disabled_by_hub = store
            .apply_hub_plugin_security_flag("space-team", "item-1", true, Some("发现恶意外连"))
            .unwrap();
        assert_eq!(disabled_by_hub.len(), 1);
        assert!(!disabled_by_hub[0].enabled);
        assert!(disabled_by_hub[0].security_flagged);
        assert!(store.set_plugin_enabled("demo-kb", true).is_err());

        // 全程 change_log 零新增，确保纯本机隔离
        let seq_after: i64 = store
            .conn
            .query_row("SELECT COALESCE(MAX(seq), 0) FROM change_log", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(seq_before, seq_after);
    }
}
