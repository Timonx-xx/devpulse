//! 多设备同步的 GitHub 私有仓传输层。
//!
//! 仓库只当“异步信箱”用，布局：
//! ```text
//! devices/<设备ID>/device.json            {format, name, last_push_at}
//! devices/<设备ID>/log/<首条seq 12位>.jsonl  只追加，每段至多 SEGMENT 条
//! ```
//! 每台设备只写自己的目录，git 层面不存在内容冲突；并发推送被拒时以远端为准重建后重试。
//! 本地克隆是可丢弃缓存：推送进度以远端自己目录的最后一条 seq 为真相，因此推送后崩溃、
//! 远端被清空重建都能自愈。登录完全交给系统 git，DevPulse 不接触。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use devpulse_core::ids::now_ms;
use devpulse_core::sync::{DeviceBatch, PeerDevice, SYNC_FORMAT, SyncRecord, valid_id};
use devpulse_core::{Store, StoreError};
use serde::{Deserialize, Serialize};

use crate::env::{find_tool, quiet_std, tool_path};
use crate::git::{self, GitError};

const PEER: &str = "github";
const REMOTE_REF: &str = "refs/remotes/origin/main";
const SEGMENT: usize = 500;
const MAX_FILE: u64 = 8 * 1024 * 1024;
const PUSH_ATTEMPTS: u32 = 5;
const META_NAME: &str = "sync_device_name";
const META_LAST_OK: &str = "sync_last_ok_at";
const META_LAST_ERROR: &str = "sync_last_error";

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
    pub last_ok_at: Option<i64>,
    pub last_error: Option<String>,
    pub devices: BTreeMap<String, PeerDevice>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SyncReport {
    pub pushed: usize,
    pub applied: usize,
    pub kept_local: usize,
    pub rejected: usize,
    /// 不影响其他设备的局部问题（某台设备格式过新、日志损坏等）。
    pub warnings: Vec<String>,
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
    cmd.args(["-c", "http.lowSpeedLimit=1", "-c", "http.lowSpeedTime=15", "ls-remote", "--quiet"])
        .arg(format!("https://github.com/{slug}.git"))
        .current_dir(&empty_home)
        .env("PATH", tool_path())
        .env("HOME", &empty_home)
        .env("USERPROFILE", &empty_home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", empty_home.join("none"))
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
        Self { store, dir: Mutex::new(data_dir.join("sync")), gate: Mutex::new(()) }
    }

    pub fn set_data_dir(&self, data_dir: &Path) {
        let _g = lock(&self.gate);
        *lock(&self.dir) = data_dir.join("sync");
    }

    pub fn status(&self) -> Result<SyncStatus> {
        let s = lock(&self.store);
        let peer = s.sync_peer(PEER)?;
        Ok(SyncStatus {
            enabled: peer.is_some(),
            target: peer.as_ref().map(|p| p.target.clone()),
            device_name: device_name(&s)?,
            last_ok_at: s.meta_get(META_LAST_OK)?.and_then(|v| v.parse().ok()),
            last_error: s.meta_get(META_LAST_ERROR)?,
            devices: peer.map(|p| p.devices).unwrap_or_default(),
        })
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
        }
        let dir = lock(&self.dir).clone();
        if dir.exists() {
            std::fs::remove_dir_all(&dir)?;
        }
        Ok(())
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
            let Some((count, head)) = self.write_own_log(&repo)? else { return Ok(report) };
            // 每次外发前复核，防止仓库中途被改为公开
            if let Ok(slug) = parse_target(target) {
                self.ensure_private(&slug, false)?;
            }
            match git::run(&repo, &["push", "--quiet", "origin", "HEAD:refs/heads/main"]) {
                Ok(_) => {
                    lock(&self.store).set_push_cursor(PEER, head)?;
                    report.pushed = count;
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
        report.kept_local += stats.kept_local;
        report.rejected += stats.rejected;
        Ok(())
    }

    /// 把本机新变更追加到自己的日志并提交；无新变更返回 `None`。
    fn write_own_log(&self, repo: &Path) -> Result<Option<(usize, i64)>> {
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
        Ok(Some((records.len(), new_head)))
    }
}

fn device_name(s: &Store) -> Result<String> {
    Ok(s.meta_get(META_NAME)?.unwrap_or_else(|| format!("设备 {}", short(s.device_id()))))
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

#[cfg(test)]
mod tests;
