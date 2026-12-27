//! 多设备同步的 GitHub 私有仓传输层。
//!
//! 仓库只当“异步信箱”用，布局：
//! ```text
//! devices/<设备ID>/device.json            {format, name, last_push_at}
//! devices/<设备ID>/log/<首条seq 12位>.jsonl  只追加，每段至多 SEGMENT 条
//! ```
//! 每台设备只写自己的目录，git 层面不存在内容冲突；并发推送被拒时以远端为准重建后重试。
//! 历史提交超过阈值且满足周期间隔时，自动将窗口之前的旧同步提交 squash 为单一基线提交，
//! 保留最近窗口提交逐条可读，并用 `--force-with-lease` 安全原子推送，绝不覆盖并发写入。
//! 本地克隆是可丢弃缓存：推送进度以远端自己目录的最后一条 seq 为真相，因此推送后崩溃、
//! 远端被清空重建或历史压缩后都能自愈。登录完全交给系统 git，DevPulse 不接触。

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};

use devpulse_core::ids::now_ms;
use devpulse_core::sync::{
    ConflictResolution, DeviceBatch, PeerDevice, SYNC_FORMAT, SyncConflict, SyncRecord, valid_id,
};
use devpulse_core::{Store, StoreError};
use serde::{Deserialize, Serialize};

use crate::env::{find_tool, quiet_std, tool_path};
use crate::git::{self, GitError};

const PEER: &str = "github";
const REMOTE_REF: &str = "refs/remotes/origin/main";
const SEGMENT: usize = 500;
const MAX_FILE: u64 = 8 * 1024 * 1024;
const PUSH_ATTEMPTS: u32 = 5;
const COMPACT_ATTEMPTS: u32 = 3;
const META_NAME: &str = "sync_device_name";
const META_LAST_OK: &str = "sync_last_ok_at";
const META_LAST_ERROR: &str = "sync_last_error";
const META_LAST_COMPACT: &str = "sync_last_compact_at";
const META_HISTORY_COMMITS: &str = "sync_history_commits";

/// 同步仓历史压缩策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactionPolicy {
    /// 保留最近多少个同步提交不压缩（默认 50）。
    pub keep_recent: usize,
    /// 提交总数达到多少时触发定期自动压缩（默认 200）。
    pub trigger_commits: usize,
    /// 自动压缩最小时间间隔（毫秒，默认 24 小时）。
    pub min_interval_ms: i64,
}

impl Default for CompactionPolicy {
    fn default() -> Self {
        Self {
            keep_recent: 50,
            trigger_commits: 200,
            min_interval_ms: 24 * 60 * 60 * 1000,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    #[error("{0}")]
    Git(#[from] GitError),
    #[error("{0}")]
    Store(#[from] StoreError),
    #[error("读写同步目录失败：{0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Invalid(String),
}

type Result<T> = std::result::Result<T, SyncError>;

#[derive(Debug, Clone, Default, Serialize)]
pub struct SyncStatus {
    pub enabled: bool,
    pub target: Option<String>,
    pub device_name: String,
    pub share_task_titles: bool,
    pub last_ok_at: Option<i64>,
    pub last_error: Option<String>,
    pub last_compact_at: Option<i64>,
    pub history_commits: Option<usize>,
    pub keep_recent_commits: usize,
    pub compact_trigger_commits: usize,
    pub devices: BTreeMap<String, PeerDevice>,
    pub conflicts: Vec<SyncConflict>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SyncReport {
    pub pushed: usize,
    pub applied: usize,
    pub auto_merged: usize,
    pub conflicts: usize,
    pub projects_merged: usize,
    pub kept_local: usize,
    pub rejected: usize,
    pub compacted_commits: usize,
    /// 不影响其他设备的局部问题（某台设备格式过新、日志损坏等）。
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct CompactReport {
    pub before_commits: usize,
    pub after_commits: usize,
    pub squashed_commits: usize,
}

#[derive(Serialize, Deserialize)]
struct DeviceFile {
    format: i64,
    name: String,
    last_push_at: i64,
}

pub struct GithubSync {
    store: Arc<Mutex<Store>>,
    dir: Mutex<PathBuf>,
    policy: Mutex<CompactionPolicy>,
    /// 同一时刻只允许一次同步操作本地克隆。
    gate: Mutex<()>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// 只接受两种规范写法：`https://github.com/<owner>/<repo>` 与 `git@github.com:<owner>/<repo>`（可带 `.git`）。
/// 返回 `owner/repo`。错误信息不回显输入。
fn parse_target(url: &str) -> Result<String> {
    let bad = || {
        SyncError::Invalid(
            "仓库地址只支持 https://github.com/<owner>/<repo>.git 或 git@github.com:<owner>/<repo>.git，且不能附带登录信息".into(),
        )
    };
    let path = url
        .strip_prefix("https://github.com/")
        .or_else(|| url.strip_prefix("git@github.com:"))
        .ok_or_else(bad)?;
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, repo) = path.split_once('/').ok_or_else(bad)?;
    let ok = |s: &str| {
        !s.is_empty()
            && !s.starts_with(['.', '-'])
            && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    if ok(owner) && ok(repo) { Ok(format!("{owner}/{repo}")) } else { Err(bad()) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PublicProbe {
    Public,
    PrivateOrAuthRequired,
    Unreachable(String),
}

fn classify_probe_output(success: bool, stderr: &str) -> PublicProbe {
    if success {
        return PublicProbe::Public;
    }
    let low = stderr.to_ascii_lowercase();
    let auth_denied = [
        "authentication failed",
        "could not read username",
        "terminal prompts disabled",
        "repository not found",
        "not found",
        "returned error: 401",
        "returned error: 403",
        "returned error: 404",
        "access denied",
        "invalid username",
        "support for password authentication was removed",
    ]
    .iter()
    .any(|kw| low.contains(kw));
    if auth_denied {
        PublicProbe::PrivateOrAuthRequired
    } else {
        PublicProbe::Unreachable(stderr.trim().chars().take(240).collect())
    }
}

/// 用不带任何用户配置的匿名 git 探测仓库，区分公开仓、私有鉴权拒绝与网络不通。
fn probe_public(dir: &Path, slug: &str) -> PublicProbe {
    let Some(bin) = find_tool("git") else {
        return PublicProbe::Unreachable("未找到 git".into());
    };
    let empty_home = dir.join("anonymous-home");
    let _ = std::fs::create_dir_all(&empty_home);
    let mut cmd = std::process::Command::new(bin);
    #[cfg(windows)]
    cmd.args(["-c", "core.longpaths=true"]);
    #[cfg(windows)]
    let clean_home = crate::storage::clean_path(&empty_home);
    #[cfg(not(windows))]
    let clean_home = empty_home.clone();
    cmd.args(["-c", "http.lowSpeedLimit=1", "-c", "http.lowSpeedTime=15", "ls-remote", "--quiet"])
        .arg(format!("https://github.com/{slug}.git"))
        .current_dir(&clean_home)
        .env("PATH", tool_path())
        .env("HOME", &clean_home)
        .env("USERPROFILE", &clean_home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", clean_home.join("none"))
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS", "")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    match quiet_std(&mut cmd).output() {
        Ok(out) => classify_probe_output(out.status.success(), &String::from_utf8_lossy(&out.stderr)),
        Err(e) => PublicProbe::Unreachable(e.to_string()),
    }
}

impl GithubSync {
    pub fn new(store: Arc<Mutex<Store>>, data_dir: &Path) -> Self {
        Self {
            store,
            dir: Mutex::new(data_dir.join("sync")),
            policy: Mutex::new(CompactionPolicy::default()),
            gate: Mutex::new(()),
        }
    }

    pub fn set_compaction_policy(&self, policy: CompactionPolicy) {
        *lock(&self.policy) = policy;
    }

    pub fn set_data_dir(&self, data_dir: &Path) {
        let _g = lock(&self.gate);
        *lock(&self.dir) = data_dir.join("sync");
    }

    pub fn status(&self) -> Result<SyncStatus> {
        let s = lock(&self.store);
        let peer = s.sync_peer(PEER)?;
        let policy = *lock(&self.policy);
        Ok(SyncStatus {
            enabled: peer.is_some(),
            target: peer.as_ref().map(|p| p.target.clone()),
            device_name: device_name(&s)?,
            share_task_titles: s.sync_share_task_titles()?,
            last_ok_at: s.meta_get(META_LAST_OK)?.and_then(|v| v.parse().ok()),
            last_error: s.meta_get(META_LAST_ERROR)?,
            last_compact_at: s.meta_get(META_LAST_COMPACT)?.and_then(|v| v.parse().ok()),
            history_commits: s.meta_get(META_HISTORY_COMMITS)?.and_then(|v| v.parse().ok()),
            keep_recent_commits: policy.keep_recent,
            compact_trigger_commits: policy.trigger_commits,
            devices: peer.map(|p| p.devices).unwrap_or_default(),
            conflicts: s.list_sync_conflicts()?,
        })
    }

    /// 切换「共享任务标题」开关（默认不共享）。
    pub fn set_share_task_titles(&self, enabled: bool) -> Result<usize> {
        let _g = lock(&self.gate);
        Ok(lock(&self.store).set_sync_share_task_titles(enabled)?)
    }

    /// 列出所有待人工选择的同步冲突。
    pub fn list_conflicts(&self) -> Result<Vec<SyncConflict>> {
        Ok(lock(&self.store).list_sync_conflicts()?)
    }

    /// 按人工选择解决一条同步冲突（写入变更日志，下轮同步自动推送收敛）。
    pub fn resolve_conflict(&self, conflict_id: &str, resolution: ConflictResolution) -> Result<()> {
        let _g = lock(&self.gate);
        Ok(lock(&self.store).resolve_sync_conflict(conflict_id, resolution)?)
    }

    /// 校验地址与私有性、确认系统 git 可访问后启用。首次启用要求匿名 HTTPS 探测明确返回鉴权拒绝。
    pub fn configure(&self, url: &str, name: &str) -> Result<()> {
        let url = url.trim();
        let slug = parse_target(url)?;
        let _g = lock(&self.gate);
        self.ensure_private(&slug, true)?;
        git::run(&self.scratch_dir()?, &["ls-remote", "--quiet", url])?;
        self.enable(url, name)
    }

    fn enable(&self, url: &str, name: &str) -> Result<()> {
        let name: String = name.trim().chars().filter(|c| !c.is_control()).take(40).collect();
        let mut s = lock(&self.store);
        s.set_sync_target(PEER, url)?;
        s.meta_set(META_NAME, (!name.is_empty()).then_some(name.as_str()))?;
        s.meta_set(META_LAST_ERROR, None)?;
        Ok(())
    }

    /// 停用并清理本地克隆；远端仓库与已同步到本机的状态保留。
    pub fn disable(&self) -> Result<()> {
        let _g = lock(&self.gate);
        {
            let mut s = lock(&self.store);
            s.remove_sync_peer(PEER)?;
            s.meta_set(META_LAST_ERROR, None)?;
            s.meta_set(META_HISTORY_COMMITS, None)?;
        }
        let dir = lock(&self.dir).clone();
        if dir.exists() {
            std::fs::remove_dir_all(&dir)?;
        }
        Ok(())
    }

    /// 手动立即压缩同步仓历史（忽略触发提交数阈值与周期冷却，只要旧提交大于保留窗口即压缩）。
    pub fn compact_now(&self) -> Result<CompactReport> {
        let _g = lock(&self.gate);
        let Some(peer) = lock(&self.store).sync_peer(PEER)? else {
            return Err(SyncError::Invalid("尚未启用多设备同步".into()));
        };
        let policy = *lock(&self.policy);
        let repo = self.prepare_clone(&peer.target)?;
        if let Ok(slug) = parse_target(&peer.target) {
            self.ensure_private(&slug, false)?;
        }
        for attempt in 0..COMPACT_ATTEMPTS {
            let Some(old_head) = remote_head(&repo) else {
                return Ok(CompactReport::default());
            };
            let commits = list_commits_chronological(&repo, &old_head)?;
            let before = commits.len();
            let squash_count = before.saturating_sub(policy.keep_recent);
            if squash_count <= 1 {
                let mut s = lock(&self.store);
                s.meta_set(META_HISTORY_COMMITS, Some(&before.to_string()))?;
                return Ok(CompactReport { before_commits: before, after_commits: before, squashed_commits: 0 });
            }
            let new_head = build_compacted_history(&repo, &commits, squash_count, policy.keep_recent)?;
            let lease = format!("--force-with-lease=refs/heads/main:{old_head}");
            let refspec = format!("{new_head}:refs/heads/main");
            match git::run(&repo, &["push", "--quiet", &lease, "origin", &refspec]) {
                Ok(_) => {
                    let after = 1 + policy.keep_recent;
                    git::run(&repo, &["update-ref", REMOTE_REF, &new_head])?;
                    let _ = git::run(&repo, &["reset", "--quiet", "--hard", REMOTE_REF]);
                    let _ = git::run(&repo, &["gc", "--prune=now", "--quiet"]);
                    let mut s = lock(&self.store);
                    s.meta_set(META_LAST_COMPACT, Some(&now_ms().to_string()))?;
                    s.meta_set(META_HISTORY_COMMITS, Some(&after.to_string()))?;
                    return Ok(CompactReport {
                        before_commits: before,
                        after_commits: after,
                        squashed_commits: squash_count,
                    });
                }
                Err(e) => {
                    git::run(&repo, &["fetch", "--quiet", "--prune", "origin"])?;
                    if remote_head(&repo).as_deref() == Some(old_head.as_str()) {
                        return Err(e.into());
                    }
                    std::thread::sleep(std::time::Duration::from_millis(200 << attempt));
                }
            }
        }
        Err(SyncError::Invalid("其他设备正在同时推送，历史压缩已让步，请稍后重试".into()))
    }

    /// 执行一轮同步（阻塞）。未启用时返回 `None`。
    pub fn sync_now(&self) -> Result<Option<SyncReport>> {
        let _g = lock(&self.gate);
        let Some(peer) = lock(&self.store).sync_peer(PEER)? else { return Ok(None) };
        let result = self.run_once(&peer.target);
        let mut s = lock(&self.store);
        match &result {
            Ok(_) => {
                s.meta_set(META_LAST_OK, Some(&now_ms().to_string()))?;
                s.meta_set(META_LAST_ERROR, None)?;
            }
            Err(e) => s.meta_set(META_LAST_ERROR, Some(&e.to_string()))?,
        }
        result.map(Some)
    }

    fn run_once(&self, target: &str) -> Result<SyncReport> {
        let repo = self.prepare_clone(target)?;
        let mut report = SyncReport::default();
        for attempt in 0..PUSH_ATTEMPTS {
            let base = checkout_remote(&repo)?;
            report.warnings.clear();
            self.pull(&repo, &mut report)?;
            let Some((records, head)) = self.write_own_log(&repo)? else {
                report.compacted_commits = self.maybe_auto_compact(&repo, target)?;
                return Ok(report);
            };
            // 每次外发前复核，防止仓库中途被改为公开
            if let Ok(slug) = parse_target(target) {
                self.ensure_private(&slug, false)?;
            }
            match git::run(&repo, &["push", "--quiet", "origin", "HEAD:refs/heads/main"]) {
                Ok(_) => {
                    let pushed_head = git::run(&repo, &["rev-parse", "HEAD"])?;
                    let _ = git::run(&repo, &["update-ref", REMOTE_REF, &pushed_head]);
                    {
                        let mut s = lock(&self.store);
                        s.mark_records_pushed(&records)?;
                        s.set_push_cursor(PEER, head)?;
                    }
                    report.pushed = records.len();
                    report.compacted_commits = self.maybe_auto_compact(&repo, target)?;
                    return Ok(report);
                }
                Err(e) => {
                    // 远端前进了 = 与其他设备并发推送，重建后重试；否则是真实错误
                    git::run(&repo, &["fetch", "--quiet", "--prune", "origin"])?;
                    if remote_head(&repo) == base {
                        return Err(e.into());
                    }
                    std::thread::sleep(std::time::Duration::from_millis(200 << attempt));
                }
            }
        }
        Err(SyncError::Invalid("多台设备同时推送，本轮多次重试未成功，稍后会自动再试".into()))
    }

    /// 检查并执行定期历史压缩（仅在提交数达到阈值且超过冷却期时触发；并发冲突时自动让步不影响本轮同步）。
    fn maybe_auto_compact(&self, repo: &Path, target: &str) -> Result<usize> {
        let Some(old_head) = remote_head(repo) else {
            lock(&self.store).meta_set(META_HISTORY_COMMITS, Some("0"))?;
            return Ok(0);
        };
        let count_s = git::run(repo, &["rev-list", "--count", &old_head])?;
        let total: usize = count_s.trim().parse().unwrap_or(0);
        let policy = *lock(&self.policy);
        let last_compact = {
            let mut s = lock(&self.store);
            s.meta_set(META_HISTORY_COMMITS, Some(&total.to_string()))?;
            s.meta_get(META_LAST_COMPACT)?.and_then(|v| v.parse::<i64>().ok())
        };
        let squash_count = total.saturating_sub(policy.keep_recent);
        let interval_ok = last_compact
            .map(|ts| now_ms().saturating_sub(ts) >= policy.min_interval_ms)
            .unwrap_or(true);
        if total < policy.trigger_commits || squash_count <= 1 || !interval_ok {
            return Ok(0);
        }
        if let Ok(slug) = parse_target(target) {
            self.ensure_private(&slug, false)?;
        }
        let commits = list_commits_chronological(repo, &old_head)?;
        let actual_squash = commits.len().saturating_sub(policy.keep_recent);
        if actual_squash <= 1 {
            return Ok(0);
        }
        let new_head = build_compacted_history(repo, &commits, actual_squash, policy.keep_recent)?;
        let lease = format!("--force-with-lease=refs/heads/main:{old_head}");
        let refspec = format!("{new_head}:refs/heads/main");
        match git::run(repo, &["push", "--quiet", &lease, "origin", &refspec]) {
            Ok(_) => {
                let after = 1 + policy.keep_recent;
                let _ = git::run(repo, &["update-ref", REMOTE_REF, &new_head]);
                let _ = git::run(repo, &["reset", "--quiet", "--hard", REMOTE_REF]);
                let _ = git::run(repo, &["gc", "--prune=now", "--quiet"]);
                let mut s = lock(&self.store);
                s.meta_set(META_LAST_COMPACT, Some(&now_ms().to_string()))?;
                s.meta_set(META_HISTORY_COMMITS, Some(&after.to_string()))?;
                Ok(actual_squash)
            }
            Err(_) => {
                // 并发推送导致 lease 失败：安静让步，等下一轮空闲再压缩
                let _ = git::run(repo, &["fetch", "--quiet", "--prune", "origin"]);
                Ok(0)
            }
        }
    }

    fn ensure_private(&self, slug: &str, strict: bool) -> Result<()> {
        match probe_public(&self.scratch_dir()?, slug) {
            PublicProbe::Public => Err(SyncError::Invalid("该 GitHub 仓库是公开的，已拒绝同步；请改为 Private 后重试".into())),
            PublicProbe::PrivateOrAuthRequired => Ok(()),
            PublicProbe::Unreachable(reason) => {
                if strict {
                    let detail = if reason.is_empty() { String::new() } else { format!("（{reason}）") };
                    Err(SyncError::Invalid(format!(
                        "无法通过匿名 HTTPS 校验该仓库是否为私有仓{detail}，为避免误推到公开仓已暂停启用，请检查 HTTPS 网络连接后重试"
                    )))
                } else {
                    Ok(())
                }
            }
        }
    }

    fn scratch_dir(&self) -> Result<PathBuf> {
        let dir = lock(&self.dir).clone();
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    fn prepare_clone(&self, target: &str) -> Result<PathBuf> {
        let repo = self.scratch_dir()?.join("repo");
        if !repo.join(".git").exists() {
            std::fs::create_dir_all(&repo)?;
            git::run(&repo, &["init", "--quiet"])?;
        }
        git::run(&repo, &["symbolic-ref", "HEAD", "refs/heads/main"])?;
        let mut config = vec![
            ("remote.origin.url", target),
            ("remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*"),
            // 固定署名，不把本机 git 姓名与邮箱写进提交
            ("user.name", "DevPulse Sync"),
            ("user.email", "sync@devpulse.invalid"),
            ("commit.gpgsign", "false"),
            ("core.autocrlf", "false"),
            ("core.longpaths", "true"),
            // 仓库内容来自其他设备：不还原符号链接、不跑钩子
            ("core.symlinks", "false"),
            ("core.hooksPath", ".git/no-hooks"),
            ("http.lowSpeedLimit", "1"),
            ("http.lowSpeedTime", "30"),
        ];
        // 后台同步不能卡在交互提示；用户自定义过 ssh 命令则尊重
        if git::run(&repo, &["config", "--get", "core.sshCommand"]).is_err() {
            config.push(("core.sshCommand", "ssh -o BatchMode=yes -o ConnectTimeout=15"));
        }
        for (k, v) in config {
            git::run(&repo, &["config", "--local", k, v])?;
        }
        git::run(&repo, &["fetch", "--quiet", "--prune", "origin"])?;
        Ok(repo)
    }

    fn pull(&self, repo: &Path, report: &mut SyncReport) -> Result<()> {
        let (me, known) = {
            let s = lock(&self.store);
            (s.device_id().to_string(), s.sync_peer(PEER)?.unwrap_or_default().devices)
        };
        let mut batches = Vec::new();
        for id in list(&repo.join("devices"), true)? {
            if id == me || !valid_id(&id) {
                continue;
            }
            let after = known.get(&id).map_or(0, |d| d.seq);
            match read_device(&repo.join("devices").join(&id), &id, after) {
                Ok((batch, warning)) => {
                    report.warnings.extend(warning);
                    batches.push(batch);
                }
                Err(e) => report.warnings.push(format!("设备 {}：{e}", short(&id))),
            }
        }
        let stats = lock(&self.store).import_batches(PEER, &batches)?;
        report.applied += stats.applied;
        report.auto_merged += stats.auto_merged;
        report.conflicts += stats.conflicts;
        report.projects_merged += stats.projects_merged;
        report.kept_local += stats.kept_local;
        report.rejected += stats.rejected;
        Ok(())
    }

    /// 把本机新变更追加到自己的日志并提交；无新变更返回 `None`。
    fn write_own_log(&self, repo: &Path) -> Result<Option<(Vec<SyncRecord>, i64)>> {
        let s = lock(&self.store);
        let me = s.device_id().to_string();
        let name = device_name(&s)?;
        let dir = repo.join("devices").join(&me);
        let log = dir.join("log");
        let segments = list(&log, false)?;
        let mut tail: Vec<String> = Vec::new();
        let mut head = 0;
        if let Some(last) = segments.last() {
            tail = read_limited(&log.join(last))?.lines().map(str::to_string).collect();
            let rec: Option<SyncRecord> = tail.last().and_then(|l| serde_json::from_str(l).ok());
            let rec = rec.ok_or_else(|| SyncError::Invalid("远端本机日志损坏，请按教程“重置本机目录”处理".into()))?;
            // 同一 seq 必须指向同一实体，否则是数据库被复制到另一台机器或回滚到旧备份
            if s.change_entity_at(rec.seq)?.as_deref() != Some(rec.id.as_str()) {
                return Err(SyncError::Invalid(
                    "远端已有同一设备 ID 的另一份日志：数据目录可能被复制到了别的机器或恢复自旧备份，请按教程处理".into(),
                ));
            }
            head = rec.seq;
        }
        let records = s.export_since(head)?;
        drop(s);
        let Some(new_head) = records.last().map(|r| r.seq) else { return Ok(None) };

        std::fs::create_dir_all(&log)?;
        let mut current = segments.last().cloned();
        for r in &records {
            if current.is_none() || tail.len() >= SEGMENT {
                if let Some(f) = &current {
                    write_lines(&log.join(f), &tail)?;
                }
                tail.clear();
                current = Some(format!("{:012}.jsonl", r.seq));
            }
            tail.push(serde_json::to_string(r).map_err(StoreError::from)?);
        }
        if let Some(f) = &current {
            write_lines(&log.join(f), &tail)?;
        }
        let meta = DeviceFile { format: SYNC_FORMAT, name, last_push_at: now_ms() };
        std::fs::write(dir.join("device.json"), serde_json::to_string_pretty(&meta).map_err(StoreError::from)? + "\n")?;
        // -f：用户的全局 gitignore 常含 log/
        git::run(repo, &["add", "-A", "-f", "--", &format!("devices/{me}")])?;
        git::run(repo, &["commit", "--quiet", "-m", &format!("sync: {} #{new_head}", short(&me))])?;
        Ok(Some((records, new_head)))
    }
}

fn list_commits_chronological(repo: &Path, tip: &str) -> Result<Vec<String>> {
    let raw = git::run(repo, &["rev-list", "--reverse", tip])?;
    Ok(raw.lines().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect())
}

/// 将 `commits[0..squash_count]` 压缩为单一根提交，并逐个重放 `commits[squash_count..]` 保留最近窗口。
/// 保证压缩前后树对象完全一致（不丢失任何设备目录与日志行）。
fn build_compacted_history(
    repo: &Path,
    commits: &[String],
    squash_count: usize,
    keep_recent: usize,
) -> Result<String> {
    let cut = &commits[squash_count - 1];
    let cut_tree = git::run(repo, &["rev-parse", &format!("{cut}^{{tree}}")])?;
    let cut_date = git::run(repo, &["log", "-1", "--format=%cI", cut])?;
    let base_msg = format!("sync: compact {squash_count} commits (keep recent {keep_recent})");
    let mut parent = git_commit_tree(repo, &cut_tree, None, &base_msg, &cut_date)?;

    for sha in &commits[squash_count..] {
        let tree = git::run(repo, &["rev-parse", &format!("{sha}^{{tree}}")])?;
        let date = git::run(repo, &["log", "-1", "--format=%cI", sha])?;
        let msg = git::run(repo, &["log", "-1", "--format=%B", sha])?;
        let msg = if msg.trim().is_empty() { "sync".to_string() } else { msg };
        parent = git_commit_tree(repo, &tree, Some(&parent), &msg, &date)?;
    }

    // 强不变式校验：压缩后最新提交的树对象必须与原 HEAD 完全一致
    let orig_tip = commits.last().ok_or_else(|| SyncError::Invalid("提交列表为空".into()))?;
    let orig_tree = git::run(repo, &["rev-parse", &format!("{orig_tip}^{{tree}}")])?;
    let new_tree = git::run(repo, &["rev-parse", &format!("{parent}^{{tree}}")])?;
    if orig_tree != new_tree {
        return Err(SyncError::Invalid("历史压缩一致性校验失败，已中止推送".into()));
    }
    Ok(parent)
}

fn git_commit_tree(
    repo: &Path,
    tree: &str,
    parent: Option<&str>,
    message: &str,
    date: &str,
) -> Result<String> {
    let bin = find_tool("git").ok_or(GitError::NotFound)?;
    let mut cmd = std::process::Command::new(bin);
    #[cfg(windows)]
    cmd.args(["-c", "core.longpaths=true"]);
    #[cfg(windows)]
    let clean_repo = crate::storage::clean_path(repo);
    #[cfg(not(windows))]
    let clean_repo = repo;
    cmd.args(["-c", "commit.gpgsign=false", "commit-tree", tree]);
    if let Some(p) = parent {
        cmd.args(["-p", p]);
    }
    cmd.current_dir(clean_repo)
        .env("PATH", tool_path())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .env("GIT_AUTHOR_NAME", "DevPulse Sync")
        .env("GIT_AUTHOR_EMAIL", "sync@devpulse.invalid")
        .env("GIT_COMMITTER_NAME", "DevPulse Sync")
        .env("GIT_COMMITTER_EMAIL", "sync@devpulse.invalid")
        .env("GIT_AUTHOR_DATE", date)
        .env("GIT_COMMITTER_DATE", date)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = quiet_std(&mut cmd).spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(message.as_bytes())?;
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Err(GitError::Failed {
            args: "commit-tree".into(),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        }
        .into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn device_name(s: &Store) -> Result<String> {
    if let Some(custom) = s.meta_get(META_NAME)? {
        let clean = clean_machine_name(&custom);
        if !clean.is_empty() && !is_bare_device_placeholder(&clean) {
            return Ok(clean);
        }
    }
    Ok(local_machine_name().unwrap_or_else(|| "本机".into()))
}

/// 获取本机可读机器名（带进程级缓存），用于概览与同步默认名；探测失败返回 `None`。
pub fn local_machine_name() -> Option<String> {
    static CACHED: OnceLock<Option<String>> = OnceLock::new();
    CACHED.get_or_init(detect_local_machine_name).clone()
}

fn detect_local_machine_name() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        for args in [&["--get", "ComputerName"][..], &["--get", "LocalHostName"][..]] {
            if let Some(name) = run_name_cmd("scutil", args) {
                return Some(name);
            }
        }
        if let Some(name) = std::env::var("HOSTNAME").ok().and_then(|v| normalize_hostname(&v)) {
            return Some(name);
        }
        run_name_cmd("hostname", &[])
    }
    #[cfg(target_os = "windows")]
    {
        for key in ["COMPUTERNAME", "HOSTNAME"] {
            if let Some(name) = std::env::var(key).ok().and_then(|v| normalize_hostname(&v)) {
                return Some(name);
            }
        }
        None
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        if let Some(name) = std::fs::read_to_string("/etc/hostname").ok().and_then(|v| normalize_hostname(&v)) {
            return Some(name);
        }
        if let Some(name) = std::env::var("HOSTNAME").ok().and_then(|v| normalize_hostname(&v)) {
            return Some(name);
        }
        run_name_cmd("hostname", &[])
    }
}

#[cfg(not(target_os = "windows"))]
fn run_name_cmd(bin: &str, args: &[&str]) -> Option<String> {
    let mut cmd = std::process::Command::new(bin);
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::null());
    let out = quiet_std(&mut cmd).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    normalize_hostname(&raw)
}

fn clean_machine_name(raw: &str) -> String {
    raw.trim().chars().filter(|c| !c.is_control()).take(40).collect::<String>().trim().to_string()
}

fn normalize_hostname(raw: &str) -> Option<String> {
    let cleaned = clean_machine_name(raw);
    let stripped = cleaned
        .strip_suffix(".local")
        .or_else(|| cleaned.strip_suffix(".LOCAL"))
        .or_else(|| cleaned.strip_suffix(".localdomain"))
        .unwrap_or(&cleaned)
        .trim();
    if stripped.is_empty() || stripped.eq_ignore_ascii_case("localhost") {
        return None;
    }
    Some(stripped.to_string())
}

fn is_bare_device_placeholder(name: &str) -> bool {
    let trimmed = name.trim();
    let suffix = trimmed
        .strip_prefix("设备 ")
        .or_else(|| trimmed.strip_prefix("设备"))
        .map(str::trim);
    suffix.is_some_and(|rest| rest.len() >= 4 && rest.chars().all(|c| c.is_ascii_hexdigit()))
}

/// UUIDv7 前缀是时间，取末 6 位区分设备。
fn short(id: &str) -> &str {
    id.get(id.len().saturating_sub(6)..).unwrap_or(id)
}

fn remote_head(repo: &Path) -> Option<String> {
    git::run(repo, &["rev-parse", "--verify", "--quiet", REMOTE_REF]).ok()
}

/// 让本地克隆与远端完全一致（未推送的提交可由 change_log 重新生成，直接丢弃）。
fn checkout_remote(repo: &Path) -> Result<Option<String>> {
    let head = remote_head(repo);
    if head.is_some() {
        git::run(repo, &["reset", "--quiet", "--hard", REMOTE_REF])?;
    } else {
        // 空仓库，或远端被清空
        if git::run(repo, &["rev-parse", "--verify", "--quiet", "refs/heads/main"]).is_ok() {
            git::run(repo, &["update-ref", "-d", "refs/heads/main"])?;
        }
        git::run(repo, &["read-tree", "--empty"])?;
    }
    git::run(repo, &["clean", "-ffdxq"])?;
    Ok(head)
}

/// 目录下的条目名（已排序）；目录不存在视为空，忽略符号链接。
fn list(dir: &Path, dirs: bool) -> Result<Vec<String>> {
    let mut out = Vec::new();
    match std::fs::read_dir(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e.into()),
        Ok(rd) => {
            for e in rd {
                let e = e?;
                let t = e.file_type()?;
                let name = e.file_name().to_string_lossy().into_owned();
                if (dirs && t.is_dir()) || (!dirs && t.is_file() && segment_start(&name).is_some()) {
                    out.push(name);
                }
            }
        }
    }
    out.sort();
    Ok(out)
}

fn segment_start(name: &str) -> Option<i64> {
    name.strip_suffix(".jsonl").filter(|s| s.len() == 12)?.parse().ok()
}

fn read_limited(path: &Path) -> Result<String> {
    if std::fs::metadata(path)?.len() > MAX_FILE {
        return Err(SyncError::Invalid("日志段超过大小上限".into()));
    }
    Ok(std::fs::read_to_string(path)?)
}

fn write_lines(path: &Path, lines: &[String]) -> Result<()> {
    Ok(std::fs::write(path, lines.join("\n") + "\n")?)
}

/// 读取一台设备 `after` 之后的记录。遇到坏行停在其前面，游标不越过，修复后可续传。
fn read_device(dir: &Path, id: &str, after: i64) -> Result<(DeviceBatch, Option<String>)> {
    let meta: DeviceFile = serde_json::from_str(&read_limited(&dir.join("device.json"))?)
        .map_err(|_| SyncError::Invalid("device.json 无法解析".into()))?;
    if meta.format > SYNC_FORMAT {
        return Err(SyncError::Invalid("由更新版本的 DevPulse 写出，请升级本机后再同步".into()));
    }
    let mut batch = DeviceBatch {
        device_id: id.into(),
        name: meta.name.chars().filter(|c| !c.is_control()).take(40).collect(),
        last_push_at: meta.last_push_at,
        records: Vec::new(),
    };
    let log = dir.join("log");
    let segments = list(&log, false)?;
    for (i, name) in segments.iter().enumerate() {
        // 下一段的首条仍不超过游标 + 1，则本段已全部处理
        if segments.get(i + 1).and_then(|n| segment_start(n)).is_some_and(|s| s <= after + 1) {
            continue;
        }
        for line in read_limited(&log.join(name))?.lines() {
            match serde_json::from_str::<SyncRecord>(line) {
                Ok(r) if r.seq > after => batch.records.push(r),
                Ok(_) => {}
                Err(_) => {
                    let w = format!("设备 {}：日志 {name} 有无法解析的记录，已停在其之前", short(id));
                    return Ok((batch, Some(w)));
                }
            }
        }
    }
    Ok((batch, None))
}

impl GithubSync {
    /// 个人多设备同步二期（复用 `devpulse_core::replica::transport` 加密 CAS 与签名事件内核）：
    /// 使用 `PersonalSyncKey` 将任务标题、个人草稿胶囊、规则片段与兼容 v1 记录端到端加密后写入私有仓 `v2-replica/`，
    /// 远端仓全程零明文。
    pub fn push_personal_v2_encrypted(
        &self,
        repo_dir: &Path,
        personal_space_id: &str,
        personal_key: &devpulse_core::replica::PersonalSyncKey,
        device_kp: &devpulse_core::crypto::DeviceKeyPair,
        payload: &devpulse_core::replica::PersonalSyncPayload,
        prev_hashes: Vec<String>,
        lamport_ts: u64,
    ) -> Result<(devpulse_core::replica::SignedReplicaEvent, devpulse_core::crypto::EncryptedCasBlob)> {
        let device_id = lock(&self.store).device_id().to_string();
        let engine = devpulse_core::replica::PersonalSyncEngine::new(
            personal_space_id.to_string(),
            device_id,
            personal_key.clone(),
            device_kp.clone(),
        );
        let mut transport = devpulse_core::replica::GitEncryptedRepoTransport::new(repo_dir);
        engine
            .seal_and_push(&mut transport, prev_hashes, lamport_ts, payload)
            .map_err(|e| SyncError::Invalid(format!("个人二期加密推送失败：{e}")))
    }

    /// 个人多设备同步二期拉取与验签解密（同时支持从同仓兼容读取一期 `SYNC_FORMAT=1` 设备日志）。
    pub fn pull_personal_v2_encrypted(
        &self,
        repo_dir: &Path,
        personal_space_id: &str,
        personal_key: &devpulse_core::replica::PersonalSyncKey,
        device_kp: &devpulse_core::crypto::DeviceKeyPair,
        after_index: usize,
        trusted_device_pubkeys: &std::collections::HashMap<String, String>,
    ) -> Result<(
        Vec<(devpulse_core::replica::SignedReplicaEvent, devpulse_core::replica::PersonalSyncPayload)>,
        Vec<(String, Vec<SyncRecord>)>,
    )> {
        let device_id = lock(&self.store).device_id().to_string();
        let engine = devpulse_core::replica::PersonalSyncEngine::new(
            personal_space_id.to_string(),
            device_id,
            personal_key.clone(),
            device_kp.clone(),
        );
        let transport = devpulse_core::replica::GitEncryptedRepoTransport::new(repo_dir);
        let v2 = engine
            .pull_and_open(&transport, after_index, trusted_device_pubkeys)
            .map_err(|e| SyncError::Invalid(format!("个人二期加密拉取失败：{e}")))?;
        let legacy_v1 = transport
            .read_legacy_v1_records()
            .map_err(|e| SyncError::Invalid(format!("读取兼容一期记录失败：{e}")))?;
        Ok((v2, legacy_v1))
    }
}

#[cfg(test)]
mod tests;
