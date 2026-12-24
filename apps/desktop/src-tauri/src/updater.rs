//! App 内更新：检查 GitHub Release、匹配平台安装包、流式下载并校验 SHA-256、一键触发安装更新。

use std::cmp::Ordering;
use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use devpulse_core::Store;
use devpulse_core::ids::now_ms;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{Emitter, State};
use tokio::sync::Mutex;
use url::Url;

use crate::AppState;

pub const DEFAULT_UPDATE_REPO: &str = "Timonx-xx/devpulse";
const META_REPO: &str = "update_repo";
const META_PRERELEASE: &str = "update_include_prerelease";
const META_DISMISSED_TAG: &str = "update_dismissed_tag";
const API_BASE: &str = "https://api.github.com";

type CmdResult<T> = Result<T, String>;

/// 更新器运行时状态（防止并发重复下载安装）。
pub struct UpdaterState {
    http: reqwest::Client,
    install_lock: Arc<Mutex<()>>,
}

impl UpdaterState {
    pub fn new() -> Self {
        let http = build_http_client(false).expect("updater http client");
        Self {
            http,
            install_lock: Arc::new(Mutex::new(())),
        }
    }
}

fn build_http_client(allow_loopback: bool) -> Result<reqwest::Client, reqwest::Error> {
    let policy = reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error("重定向次数过多");
        }
        if !is_allowed_url(attempt.url(), allow_loopback) {
            return attempt.error("拒绝跳转到非受信下载域名");
        }
        attempt.follow()
    });
    reqwest::Client::builder()
        .user_agent(format!("DevPulse/{}", env!("DEVPULSE_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .redirect(policy)
        .build()
}

pub fn build_commit() -> Option<&'static str> {
    option_env!("DEVPULSE_BUILD_SHA").filter(|s| !s.is_empty())
}

pub fn build_tag() -> Option<&'static str> {
    option_env!("DEVPULSE_BUILD_TAG").filter(|s| !s.is_empty())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateConfig {
    pub repo: String,
    pub default_repo: String,
    pub include_prerelease: bool,
    pub dismissed_tag: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SaveUpdateConfig {
    pub repo: String,
    #[serde(default)]
    pub include_prerelease: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateAsset {
    pub name: String,
    pub size: u64,
    pub download_url: String,
    pub content_type: Option<String>,
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub version: String,
    pub name: String,
    pub body: String,
    pub html_url: String,
    pub published_at: Option<String>,
    pub prerelease: bool,
    pub asset: Option<UpdateAsset>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub current_tag: Option<String>,
    pub current_commit: Option<String>,
    pub repo: String,
    pub include_prerelease: bool,
    pub has_update: bool,
    pub dismissed: bool,
    pub checked_at: i64,
    pub latest: Option<ReleaseInfo>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateProgress {
    pub stage: String,
    pub downloaded: u64,
    pub total: Option<u64>,
    pub percent: Option<f64>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstallUpdateResult {
    pub tag_name: String,
    pub file_path: String,
    pub sha256: String,
    pub verified: bool,
    pub action: String,
    pub message: String,
    pub should_exit: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Debug, Clone, Deserialize)]
struct GhAsset {
    name: String,
    size: u64,
    browser_download_url: String,
    #[serde(default)]
    content_type: Option<String>,
    #[serde(default)]
    digest: Option<String>,
}

fn default_repo() -> String {
    std::env::var("DEVPULSE_UPDATE_REPO")
        .ok()
        .and_then(|raw| normalize_repo(&raw).ok())
        .unwrap_or_else(|| DEFAULT_UPDATE_REPO.to_string())
}

pub fn load_config(store: &Store) -> UpdateConfig {
    let fallback = default_repo();
    let repo = store
        .meta_get(META_REPO)
        .ok()
        .flatten()
        .and_then(|r| normalize_repo(&r).ok())
        .unwrap_or_else(|| fallback.clone());
    let include_prerelease = store
        .meta_get(META_PRERELEASE)
        .ok()
        .flatten()
        .map(|v| v != "0" && !v.eq_ignore_ascii_case("false"))
        .unwrap_or(true);
    let dismissed_tag = store
        .meta_get(META_DISMISSED_TAG)
        .ok()
        .flatten()
        .filter(|s| !s.trim().is_empty());
    UpdateConfig {
        repo,
        default_repo: fallback,
        include_prerelease,
        dismissed_tag,
    }
}

/// 将用户输入的 `owner/repo`、HTTPS 或 SSH GitHub 地址规范为 `owner/repo`。
pub fn normalize_repo(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(DEFAULT_UPDATE_REPO.to_string());
    }
    let path = if let Some(rest) = trimmed.strip_prefix("git@github.com:") {
        rest.to_string()
    } else if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        let parsed = Url::parse(trimmed).map_err(|_| "仓库地址格式无效，请输入 owner/repo 或 GitHub 仓库链接".to_string())?;
        let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
        if host != "github.com" && host != "www.github.com" {
            return Err("仅支持 GitHub 仓库（github.com）或 owner/repo 格式".into());
        }
        parsed.path().trim_start_matches('/').to_string()
    } else if let Some(rest) = trimmed
        .strip_prefix("github.com/")
        .or_else(|| trimmed.strip_prefix("www.github.com/"))
    {
        rest.to_string()
    } else {
        trimmed.trim_start_matches('/').to_string()
    };

    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() < 2 {
        return Err("仓库地址需包含 owner/repo，例如 Timonx-xx/devpulse".into());
    }
    let owner = parts[0];
    let repo = parts[1].strip_suffix(".git").unwrap_or(parts[1]);
    if !is_valid_gh_segment(owner) || !is_valid_gh_segment(repo) {
        return Err("仓库名称包含非法字符，仅允许字母、数字、点、横线与下划线".into());
    }
    Ok(format!("{owner}/{repo}"))
}

fn is_valid_gh_segment(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn is_allowed_url(url: &Url, allow_loopback: bool) -> bool {
    let scheme = url.scheme();
    let Some(host) = url.host_str().map(|h| h.to_ascii_lowercase()) else {
        return false;
    };
    if allow_loopback && (scheme == "http" || scheme == "https") && (host == "127.0.0.1" || host == "localhost") {
        return true;
    }
    if scheme != "https" {
        return false;
    }
    host == "github.com"
        || host == "api.github.com"
        || host.ends_with(".github.com")
        || host.ends_with(".githubusercontent.com")
}

// ---------------------------------------------------------------- 版本解析与比较

#[derive(Debug, Clone, PartialEq, Eq)]
enum PreIdent {
    Num(u64),
    Alpha(String),
}

impl Ord for PreIdent {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (PreIdent::Num(a), PreIdent::Num(b)) => a.cmp(b),
            (PreIdent::Num(_), PreIdent::Alpha(_)) => Ordering::Less,
            (PreIdent::Alpha(_), PreIdent::Num(_)) => Ordering::Greater,
            (PreIdent::Alpha(a), PreIdent::Alpha(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreIdent {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    prerelease: Vec<PreIdent>,
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.prerelease.is_empty(), other.prerelease.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => self.prerelease.cmp(&other.prerelease),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// 解析 `v?major.minor.patch(-prerelease)?(+build)?`。忽略 `v1-pds-final` 等非三段式标签。
pub fn parse_semver(raw: &str) -> Option<SemVer> {
    let s = raw.trim().strip_prefix('v').or_else(|| raw.trim().strip_prefix('V')).unwrap_or(raw.trim());
    let without_build = s.split('+').next()?;
    let (core, pre_str) = match without_build.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (without_build, None),
    };
    let mut nums = core.split('.');
    let major = nums.next()?.parse::<u64>().ok()?;
    let minor = nums.next()?.parse::<u64>().ok()?;
    let patch = nums.next()?.parse::<u64>().ok()?;
    if nums.next().is_some() {
        return None;
    }
    let prerelease = match pre_str {
        None => Vec::new(),
        Some(p) if p.is_empty() => return None,
        Some(p) => p
            .split('.')
            .map(|seg| {
                if !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_digit()) {
                    seg.parse::<u64>().map(PreIdent::Num).unwrap_or_else(|_| PreIdent::Alpha(seg.to_string()))
                } else {
                    PreIdent::Alpha(seg.to_ascii_lowercase())
                }
            })
            .collect(),
    };
    Some(SemVer {
        major,
        minor,
        patch,
        prerelease,
    })
}

fn tag_matches_commit(tag: &str, commit: &str) -> bool {
    let c = commit.trim().to_ascii_lowercase();
    if c.len() < 7 || !c.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    tag.to_ascii_lowercase()
        .split(['.', '-', '_', '+'])
        .any(|tok| tok.len() >= 7 && tok.bytes().all(|b| b.is_ascii_hexdigit()) && (tok.starts_with(&c) || c.starts_with(tok)))
}

/// 判断远端 Release 标签是否比当前运行版本更新。
pub fn is_newer_release(
    current_version: &str,
    current_tag: Option<&str>,
    current_commit: Option<&str>,
    release_tag: &str,
) -> bool {
    if let Some(ct) = current_tag
        && ct.trim().eq_ignore_ascii_case(release_tag.trim())
    {
        return false;
    }
    if let Some(commit) = current_commit
        && tag_matches_commit(release_tag, commit)
    {
        return false;
    }
    let Some(rel_ver) = parse_semver(release_tag) else {
        return false;
    };
    let cur_from_pkg = parse_semver(current_version);
    let cur_from_tag = current_tag.and_then(parse_semver);
    let current = match (cur_from_pkg, cur_from_tag) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) | (None, Some(a)) => Some(a),
        (None, None) => None,
    };
    match current {
        Some(cur) => rel_ver > cur,
        None => true,
    }
}

fn pick_latest_release(releases: &[GhRelease], include_prerelease: bool) -> Option<GhRelease> {
    let candidates: Vec<&GhRelease> = releases
        .iter()
        .filter(|r| !r.draft && (include_prerelease || !r.prerelease))
        .collect();
    if candidates.is_empty() {
        return None;
    }
    let mut semver_list: Vec<(SemVer, &GhRelease)> = candidates
        .iter()
        .filter_map(|r| parse_semver(&r.tag_name).map(|v| (v, *r)))
        .collect();
    if !semver_list.is_empty() {
        semver_list.sort_by(|(va, ra), (vb, rb)| {
            vb.cmp(va).then_with(|| rb.published_at.cmp(&ra.published_at))
        });
        return Some(semver_list[0].1.clone());
    }
    Some(candidates[0].clone())
}

// ---------------------------------------------------------------- 平台安装包匹配与校验值解析

fn normalize_sha256(raw: &str) -> Option<String> {
    let s = raw
        .trim()
        .strip_prefix("sha256:")
        .or_else(|| raw.trim().strip_prefix("SHA256:"))
        .unwrap_or(raw.trim())
        .trim()
        .trim_matches('`');
    if s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(s.to_ascii_lowercase())
    } else {
        None
    }
}

fn extract_sha256_from_body(body: &str, asset_name: &str, single_asset: bool) -> Option<String> {
    let lower_name = asset_name.to_ascii_lowercase();
    for line in body.lines() {
        let lower_line = line.to_ascii_lowercase();
        if lower_line.contains(&lower_name) {
            for tok in line.split(|c: char| c.is_whitespace() || matches!(c, '`' | ':' | ',' | '(' | ')')) {
                if let Some(h) = normalize_sha256(tok) {
                    return Some(h);
                }
            }
        }
    }
    if !single_asset {
        return None;
    }
    let lines: Vec<&str> = body.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("sha-256") || lower.contains("sha256") {
            for tok in line.split(|c: char| c.is_whitespace() || matches!(c, '`' | ':' | ',' | '(' | ')')) {
                if let Some(h) = normalize_sha256(tok) {
                    return Some(h);
                }
            }
            for next in lines.iter().skip(idx + 1).take(2) {
                for tok in next.split(|c: char| c.is_whitespace() || matches!(c, '`' | ':' | ',' | '(' | ')')) {
                    if let Some(h) = normalize_sha256(tok) {
                        return Some(h);
                    }
                }
            }
        }
    }
    None
}

fn is_ignored_asset(lower: &str) -> bool {
    [
        ".sig", ".asc", ".sha256", ".sha256sum", ".sha512", ".txt", ".json",
        ".blockmap", ".yml", ".yaml", ".md", ".pdb",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

fn score_asset(name: &str, os: &str, arch: &str) -> Option<i32> {
    let lower = name.to_ascii_lowercase();
    if is_ignored_asset(&lower) {
        return None;
    }

    let is_arm64 = lower.contains("arm64") || lower.contains("aarch64") || lower.contains("apple-silicon");
    let is_x64 = lower.contains("x64") || lower.contains("x86_64") || lower.contains("amd64") || lower.contains("intel");
    let is_universal = lower.contains("universal");
    let is_x86_only = !is_x64 && (lower.contains("x86") || lower.contains("i686") || lower.contains("win32"));

    // 排除架构明确不匹配的包
    if !is_universal {
        if arch == "x86_64" && (is_arm64 || is_x86_only) {
            return None;
        }
        if arch == "aarch64" && (is_x64 || is_x86_only) {
            return None;
        }
    }

    let base = match os {
        "windows" => {
            if lower.ends_with("-setup.exe") || (lower.contains("setup") && lower.ends_with(".exe")) {
                100
            } else if lower.ends_with(".msi") {
                85
            } else if lower.ends_with(".exe") {
                70
            } else if lower.ends_with(".zip") && (lower.contains("win") || lower.contains("windows")) {
                40
            } else {
                return None;
            }
        }
        "macos" => {
            if lower.ends_with(".dmg") {
                100
            } else if lower.ends_with(".pkg") {
                85
            } else if lower.ends_with(".app.tar.gz") {
                75
            } else if lower.ends_with(".zip")
                && (lower.contains("mac") || lower.contains("darwin") || lower.contains("osx") || lower.contains("universal") || is_arm64)
            {
                50
            } else {
                return None;
            }
        }
        "linux" => {
            if lower.ends_with(".appimage") {
                100
            } else if lower.ends_with(".deb") {
                85
            } else if lower.ends_with(".rpm") {
                75
            } else if lower.ends_with(".tar.gz") && lower.contains("linux") {
                50
            } else {
                return None;
            }
        }
        _ => return None,
    };

    let arch_bonus = if (arch == "x86_64" && is_x64) || (arch == "aarch64" && is_arm64) {
        20
    } else if os == "macos" && is_universal {
        15
    } else if !is_x64 && !is_arm64 && !is_universal {
        5
    } else {
        0
    };

    Some(base + arch_bonus)
}

fn select_platform_asset(assets: &[GhAsset], os: &str, arch: &str, release_body: &str) -> Option<UpdateAsset> {
    let single_asset = assets.iter().filter(|a| !is_ignored_asset(&a.name.to_ascii_lowercase())).count() == 1;
    let best = assets
        .iter()
        .filter_map(|a| score_asset(&a.name, os, arch).map(|score| (score, a)))
        .max_by_key(|(score, _)| *score)
        .map(|(_, a)| a)?;
    let sha256 = best
        .digest
        .as_deref()
        .and_then(normalize_sha256)
        .or_else(|| extract_sha256_from_body(release_body, &best.name, single_asset));
    Some(UpdateAsset {
        name: best.name.clone(),
        size: best.size,
        download_url: best.browser_download_url.clone(),
        content_type: best.content_type.clone(),
        sha256,
    })
}

fn safe_filename(raw: &str) -> Result<String, String> {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." || cleaned.starts_with('.') {
        return Err(format!("非法文件名：{raw}"));
    }
    Ok(cleaned)
}

fn file_sha256(path: &Path) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| format!("读取安装包失败：{e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("读取安装包失败：{e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

// ---------------------------------------------------------------- 核心检查与下载逻辑

async fn fetch_releases(http: &reqwest::Client, api_base: &str, repo: &str) -> CmdResult<Vec<GhRelease>> {
    let url = format!("{}/repos/{}/releases?per_page=20", api_base.trim_end_matches('/'), repo);
    let resp = http
        .get(&url)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| format!("连接 GitHub 失败：{e}"))?;

    let status = resp.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Err(format!("未找到仓库 {repo} 或该仓库尚未发布 Release"));
    }
    if status == reqwest::StatusCode::FORBIDDEN || status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return Err("GitHub API 请求受限，请稍后再试".into());
    }
    if !status.is_success() {
        return Err(format!("GitHub 返回错误状态 {status}"));
    }
    resp.json::<Vec<GhRelease>>()
        .await
        .map_err(|e| format!("解析 GitHub Release 数据失败：{e}"))
}

async fn check_updates_inner(
    http: &reqwest::Client,
    api_base: &str,
    cfg: &UpdateConfig,
    current_version: &str,
    current_tag: Option<&str>,
    current_commit: Option<&str>,
    os: &str,
    arch: &str,
) -> CmdResult<UpdateCheckResult> {
    let releases = fetch_releases(http, api_base, &cfg.repo).await?;
    let latest = pick_latest_release(&releases, cfg.include_prerelease).map(|r| {
        let body = r.body.unwrap_or_default();
        let asset = select_platform_asset(&r.assets, os, arch, &body);
        let version = r.tag_name.trim_start_matches(['v', 'V']).to_string();
        let name = r.name.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| r.tag_name.clone());
        ReleaseInfo {
            tag_name: r.tag_name,
            version,
            name,
            body,
            html_url: r.html_url,
            published_at: r.published_at,
            prerelease: r.prerelease,
            asset,
        }
    });

    let has_update = latest
        .as_ref()
        .is_some_and(|rel| is_newer_release(current_version, current_tag, current_commit, &rel.tag_name));
    let dismissed = has_update
        && latest
            .as_ref()
            .zip(cfg.dismissed_tag.as_deref())
            .is_some_and(|(rel, dis)| rel.tag_name.eq_ignore_ascii_case(dis));

    Ok(UpdateCheckResult {
        current_version: current_version.to_string(),
        current_tag: current_tag.map(str::to_string),
        current_commit: current_commit.map(str::to_string),
        repo: cfg.repo.clone(),
        include_prerelease: cfg.include_prerelease,
        has_update,
        dismissed,
        checked_at: now_ms(),
        latest,
    })
}

async fn download_asset(
    http: &reqwest::Client,
    data_dir: &Path,
    tag_name: &str,
    asset: &UpdateAsset,
    allow_loopback: bool,
    mut on_progress: impl FnMut(UpdateProgress),
) -> CmdResult<(PathBuf, String, bool)> {
    let parsed = Url::parse(&asset.download_url).map_err(|_| "安装包下载地址无效".to_string())?;
    if !is_allowed_url(&parsed, allow_loopback) {
        return Err("拒绝从非 GitHub HTTPS 地址下载安装包".into());
    }

    let safe_tag = safe_filename(tag_name)?;
    let safe_name = safe_filename(&asset.name)?;
    let dir = data_dir.join("updates").join(safe_tag);
    fs::create_dir_all(&dir).map_err(|e| format!("创建更新目录失败：{e}"))?;

    let final_path = dir.join(&safe_name);
    if final_path.is_file()
        && let Some(expected) = asset.sha256.as_deref()
        && let Ok(existing_hash) = file_sha256(&final_path)
        && existing_hash.eq_ignore_ascii_case(expected)
    {
        on_progress(UpdateProgress {
            stage: "verifying".into(),
            downloaded: asset.size,
            total: Some(asset.size),
            percent: Some(100.0),
            message: format!("已复用本地已校验的安装包 {}", asset.name),
        });
        return Ok((final_path, existing_hash, true));
    }

    let part_path = dir.join(format!("{safe_name}.part"));
    let _ = fs::remove_file(&part_path);

    on_progress(UpdateProgress {
        stage: "downloading".into(),
        downloaded: 0,
        total: (asset.size > 0).then_some(asset.size),
        percent: Some(0.0),
        message: format!("正在下载 {}…", asset.name),
    });

    let mut resp = http
        .get(parsed)
        .timeout(Duration::from_secs(600))
        .send()
        .await
        .map_err(|e| format!("下载安装包失败：{e}"))?;

    if !resp.status().is_success() {
        return Err(format!("下载安装包失败，服务器返回 {}", resp.status()));
    }

    let total = resp.content_length().or_else(|| (asset.size > 0).then_some(asset.size));
    let file = File::create(&part_path).map_err(|e| format!("创建临时安装包失败：{e}"))?;
    let mut writer = BufWriter::new(file);
    let mut hasher = Sha256::new();
    let mut downloaded: u64 = 0;
    let mut last_emit = Instant::now();

    let write_res: CmdResult<()> = async {
        while let Some(chunk) = resp.chunk().await.map_err(|e| format!("下载中断：{e}"))? {
            writer.write_all(&chunk).map_err(|e| format!("写入安装包失败：{e}"))?;
            hasher.update(&chunk);
            downloaded += chunk.len() as u64;
            if last_emit.elapsed() >= Duration::from_millis(120) {
                last_emit = Instant::now();
                let percent = total.filter(|&t| t > 0).map(|t| ((downloaded as f64 / t as f64) * 100.0).min(100.0));
                on_progress(UpdateProgress {
                    stage: "downloading".into(),
                    downloaded,
                    total,
                    percent,
                    message: format!("正在下载 {}…", asset.name),
                });
            }
        }
        writer.flush().map_err(|e| format!("刷新安装包缓存失败：{e}"))?;
        Ok(())
    }
    .await;

    if let Err(e) = write_res {
        drop(writer);
        let _ = fs::remove_file(&part_path);
        return Err(e);
    }
    drop(writer);

    let actual_sha = hex::encode(hasher.finalize());
    let verified = if let Some(expected) = asset.sha256.as_deref() {
        on_progress(UpdateProgress {
            stage: "verifying".into(),
            downloaded,
            total: total.or(Some(downloaded)),
            percent: Some(100.0),
            message: "正在校验安装包 SHA-256 完整性…".into(),
        });
        if !actual_sha.eq_ignore_ascii_case(expected) {
            let _ = fs::remove_file(&part_path);
            return Err("安装包 SHA-256 校验不匹配，已中止安装".into());
        }
        true
    } else {
        on_progress(UpdateProgress {
            stage: "verifying".into(),
            downloaded,
            total: total.or(Some(downloaded)),
            percent: Some(100.0),
            message: "该安装包未提供 SHA-256 校验值，已跳过完整性校验".into(),
        });
        false
    };

    if final_path.exists() {
        let _ = fs::remove_file(&final_path);
    }
    fs::rename(&part_path, &final_path).map_err(|e| {
        let _ = fs::remove_file(&part_path);
        format!("保存安装包失败：{e}")
    })?;

    Ok((final_path, actual_sha, verified))
}

// ---------------------------------------------------------------- 各平台一键安装

struct LaunchOutcome {
    action: &'static str,
    message: String,
    should_exit: bool,
}

fn launch_installer(path: &Path) -> CmdResult<LaunchOutcome> {
    #[cfg(target_os = "windows")]
    {
        return launch_windows(path);
    }
    #[cfg(target_os = "macos")]
    {
        return launch_macos(path);
    }
    #[cfg(target_os = "linux")]
    {
        return launch_linux(path);
    }
    #[allow(unreachable_code)]
    Err("当前平台暂不支持自动安装，请手动运行已下载的安装包".into())
}

#[cfg(target_os = "windows")]
fn launch_windows(path: &Path) -> CmdResult<LaunchOutcome> {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    if lower.ends_with(".msi") {
        std::process::Command::new("msiexec")
            .arg("/i")
            .arg(path)
            .spawn()
            .map_err(|e| format!("启动 MSI 安装程序失败：{e}"))?;
    } else if lower.ends_with(".exe") {
        std::process::Command::new(path)
            .spawn()
            .map_err(|e| format!("启动安装程序失败：{e}"))?;
    } else {
        std::process::Command::new("explorer")
            .arg(path)
            .spawn()
            .map_err(|e| format!("打开更新文件失败：{e}"))?;
        return Ok(LaunchOutcome {
            action: "opened",
            message: "已打开更新文件，请按提示完成安装".into(),
            should_exit: false,
        });
    }
    Ok(LaunchOutcome {
        action: "installer_launched",
        message: "安装程序已启动，DevPulse 即将关闭以完成升级".into(),
        should_exit: true,
    })
}

#[cfg(target_os = "macos")]
fn current_macos_app_bundle() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    // 期望结构：<dir>/DevPulse.app/Contents/MacOS/<bin>
    let macos_dir = exe.parent()?;
    if macos_dir.file_name()?.to_str()? != "MacOS" {
        return None;
    }
    let contents_dir = macos_dir.parent()?;
    if contents_dir.file_name()?.to_str()? != "Contents" {
        return None;
    }
    let app_bundle = contents_dir.parent()?;
    if app_bundle.extension()?.to_str()? != "app" {
        return None;
    }
    Some(app_bundle.to_path_buf())
}

#[cfg(target_os = "macos")]
fn parse_hdiutil_mount_point(plist_xml: &str) -> Option<PathBuf> {
    let marker = "<key>mount-point</key>";
    let idx = plist_xml.find(marker)?;
    let rest = &plist_xml[idx + marker.len()..];
    let start = rest.find("<string>")? + "<string>".len();
    let end = rest[start..].find("</string>")?;
    let mount = rest[start..start + end].trim();
    if mount.is_empty() {
        None
    } else {
        Some(PathBuf::from(mount))
    }
}

#[cfg(target_os = "macos")]
fn parse_hdiutil_dev_entry(plist_xml: &str) -> Option<String> {
    let marker = "<key>dev-entry</key>";
    let idx = plist_xml.find(marker)?;
    let rest = &plist_xml[idx + marker.len()..];
    let start = rest.find("<string>")? + "<string>".len();
    let end = rest[start..].find("</string>")?;
    let dev = rest[start..start + end].trim();
    if dev.is_empty() { None } else { Some(dev.to_string()) }
}

#[cfg(target_os = "macos")]
fn detach_hdiutil(target: &std::ffi::OsStr) {
    let ok = std::process::Command::new("hdiutil")
        .args(["detach", "-quiet"])
        .arg(target)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        let _ = std::process::Command::new("hdiutil")
            .args(["detach", "-force", "-quiet"])
            .arg(target)
            .status();
    }
}

#[cfg(target_os = "macos")]
fn try_replace_macos_dmg(dmg_path: &Path) -> Result<Option<LaunchOutcome>, String> {
    let Some(target_app) = current_macos_app_bundle() else {
        return Ok(None);
    };
    let Some(parent_dir) = target_app.parent() else {
        return Ok(None);
    };
    // 测试目标目录是否可写，不可写则回退打开 DMG 交由用户拖入
    let probe = parent_dir.join(format!(".devpulse-write-probe-{}", std::process::id()));
    if File::create(&probe).is_err() {
        return Ok(None);
    }
    let _ = fs::remove_file(&probe);

    // 注意：绝不能传 `-quiet`，否则 hdiutil 会抑制 `-plist` 输出为空导致挂载点解析失败。
    let out = std::process::Command::new("hdiutil")
        .args(["attach", "-nobrowse", "-plist"])
        .arg(dmg_path)
        .output()
        .map_err(|e| format!("挂载 DMG 失败：{e}"))?;
    if !out.status.success() {
        return Ok(None);
    }
    let plist = String::from_utf8_lossy(&out.stdout);
    let Some(mount_point) = parse_hdiutil_mount_point(&plist) else {
        if let Some(dev) = parse_hdiutil_dev_entry(&plist) {
            detach_hdiutil(std::ffi::OsStr::new(&dev));
        }
        return Ok(None);
    };

    let source_app = fs::read_dir(&mount_point)
        .ok()
        .and_then(|entries| {
            entries
                .flatten()
                .map(|e| e.path())
                .find(|p| p.extension().and_then(|e| e.to_str()) == Some("app"))
        });
    let Some(source_app) = source_app else {
        detach_hdiutil(mount_point.as_os_str());
        return Ok(None);
    };

    let staged_app = parent_dir.join(format!(".DevPulse-update-{}.app", std::process::id()));
    let _ = fs::remove_dir_all(&staged_app);
    let copy_status = match std::process::Command::new("ditto")
        .arg(&source_app)
        .arg(&staged_app)
        .status()
    {
        Ok(s) => s,
        Err(e) => {
            let _ = fs::remove_dir_all(&staged_app);
            detach_hdiutil(mount_point.as_os_str());
            return Err(format!("复制新版本应用失败：{e}"));
        }
    };
    if !copy_status.success() {
        let _ = fs::remove_dir_all(&staged_app);
        detach_hdiutil(mount_point.as_os_str());
        return Ok(None);
    }

    let pid = std::process::id().to_string();
    let script = r#"
PID="$1"
TARGET="$2"
STAGED="$3"
MOUNT="$4"
BACKUP="${TARGET}.bak.${PID}"
for _ in $(seq 1 60); do
  kill -0 "$PID" 2>/dev/null || break
  sleep 0.25
done
rm -rf "$BACKUP"
if mv "$TARGET" "$BACKUP"; then
  if mv "$STAGED" "$TARGET"; then
    rm -rf "$BACKUP"
  else
    mv "$BACKUP" "$TARGET"
  fi
fi
hdiutil detach -quiet "$MOUNT" >/dev/null 2>&1 || hdiutil detach -force -quiet "$MOUNT" >/dev/null 2>&1 || true
open -a "$TARGET" >/dev/null 2>&1 || true
"#;
    if let Err(e) = std::process::Command::new("/bin/sh")
        .args(["-c", script, "devpulse-updater"])
        .arg(&pid)
        .arg(&target_app)
        .arg(&staged_app)
        .arg(&mount_point)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        let _ = fs::remove_dir_all(&staged_app);
        detach_hdiutil(mount_point.as_os_str());
        return Err(format!("启动更新替换脚本失败：{e}"));
    }

    Ok(Some(LaunchOutcome {
        action: "relaunching",
        message: "正在替换应用并自动重启 DevPulse…".into(),
        should_exit: true,
    }))
}

#[cfg(target_os = "macos")]
fn launch_macos(path: &Path) -> CmdResult<LaunchOutcome> {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    if lower.ends_with(".dmg")
        && let Ok(Some(outcome)) = try_replace_macos_dmg(path)
    {
        return Ok(outcome);
    }
    let status = std::process::Command::new("open")
        .arg(path)
        .status()
        .map_err(|e| format!("打开安装包失败：{e}"))?;
    if !status.success() {
        return Err("无法打开已下载的安装包".into());
    }
    Ok(LaunchOutcome {
        action: "opened",
        message: "已打开安装包，请按提示完成升级并重启应用".into(),
        should_exit: false,
    })
}

#[cfg(target_os = "linux")]
fn launch_linux(path: &Path) -> CmdResult<LaunchOutcome> {
    use std::os::unix::fs::PermissionsExt;
    let lower = path.to_string_lossy().to_ascii_lowercase();
    if lower.ends_with(".appimage") {
        let mut perms = fs::metadata(path).map_err(|e| e.to_string())?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(path, perms).map_err(|e| e.to_string())?;
        if let Ok(current) = std::env::var("APPIMAGE") {
            let target = PathBuf::from(&current);
            if target.exists() {
                let pid = std::process::id().to_string();
                let script = r#"
PID="$1"; TARGET="$2"; SRC="$3"
for _ in $(seq 1 60); do kill -0 "$PID" 2>/dev/null || break; sleep 0.25; done
mv -f "$SRC" "$TARGET" && chmod +x "$TARGET" && "$TARGET" >/dev/null 2>&1 &
"#;
                std::process::Command::new("/bin/sh")
                    .args(["-c", script, "devpulse-updater"])
                    .arg(&pid)
                    .arg(&target)
                    .arg(path)
                    .spawn()
                    .map_err(|e| format!("启动更新替换脚本失败：{e}"))?;
                return Ok(LaunchOutcome {
                    action: "relaunching",
                    message: "正在替换 AppImage 并重启 DevPulse…".into(),
                    should_exit: true,
                });
            }
        }
    }
    std::process::Command::new("xdg-open")
        .arg(path)
        .spawn()
        .map_err(|e| format!("打开安装包失败：{e}"))?;
    Ok(LaunchOutcome {
        action: "opened",
        message: "已打开安装包，请按提示完成升级".into(),
        should_exit: false,
    })
}

// ---------------------------------------------------------------- Tauri 命令层

#[tauri::command]
pub fn update_config(st: State<'_, AppState>) -> UpdateConfig {
    let s = st.engine.store().lock().unwrap_or_else(|e| e.into_inner());
    load_config(&s)
}

#[tauri::command]
pub fn update_save_config(st: State<'_, AppState>, req: SaveUpdateConfig) -> CmdResult<UpdateConfig> {
    let normalized = normalize_repo(&req.repo)?;
    let mut s = st.engine.store().lock().unwrap_or_else(|e| e.into_inner());
    let fallback = default_repo();
    if normalized == fallback {
        s.meta_set(META_REPO, None).map_err(|e| e.to_string())?;
    } else {
        s.meta_set(META_REPO, Some(&normalized)).map_err(|e| e.to_string())?;
    }
    if let Some(inc) = req.include_prerelease {
        s.meta_set(META_PRERELEASE, Some(if inc { "1" } else { "0" }))
            .map_err(|e| e.to_string())?;
    }
    // 切换仓库后清掉旧的忽略标记，避免漏报新仓库的更新
    s.meta_set(META_DISMISSED_TAG, None).map_err(|e| e.to_string())?;
    Ok(load_config(&s))
}

#[tauri::command]
pub fn update_dismiss(st: State<'_, AppState>, tag: Option<String>) -> CmdResult<()> {
    let mut s = st.engine.store().lock().unwrap_or_else(|e| e.into_inner());
    let clean = tag.as_deref().map(str::trim).filter(|t| !t.is_empty());
    s.meta_set(META_DISMISSED_TAG, clean).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn update_check(st: State<'_, AppState>, updater: State<'_, UpdaterState>) -> CmdResult<UpdateCheckResult> {
    let cfg = {
        let s = st.engine.store().lock().unwrap_or_else(|e| e.into_inner());
        load_config(&s)
    };
    check_updates_inner(
        &updater.http,
        API_BASE,
        &cfg,
        env!("DEVPULSE_VERSION"),
        build_tag(),
        build_commit(),
        std::env::consts::OS,
        std::env::consts::ARCH,
    )
    .await
}

#[tauri::command]
pub async fn update_download_install(
    app: tauri::AppHandle,
    st: State<'_, AppState>,
    updater: State<'_, UpdaterState>,
    allow_unverified: Option<bool>,
) -> CmdResult<InstallUpdateResult> {
    let _guard = updater
        .install_lock
        .try_lock()
        .map_err(|_| "更新正在进行中，请稍候".to_string())?;

    let cfg = {
        let s = st.engine.store().lock().unwrap_or_else(|e| e.into_inner());
        load_config(&s)
    };

    let emit_progress = |p: UpdateProgress| {
        let _ = app.emit("dp-update-progress", p);
    };

    emit_progress(UpdateProgress {
        stage: "checking".into(),
        downloaded: 0,
        total: None,
        percent: None,
        message: "正在获取最新版本信息…".into(),
    });

    let check = check_updates_inner(
        &updater.http,
        API_BASE,
        &cfg,
        env!("DEVPULSE_VERSION"),
        build_tag(),
        build_commit(),
        std::env::consts::OS,
        std::env::consts::ARCH,
    )
    .await?;

    let latest = check.latest.ok_or_else(|| "未找到可下载的 Release".to_string())?;
    let asset = latest.asset.ok_or_else(|| {
        format!(
            "版本 {} 暂未提供当前系统（{}/{}）的安装包，请前往 GitHub Release 页面查看",
            latest.tag_name,
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    })?;

    if asset.sha256.is_none() && !allow_unverified.unwrap_or(false) {
        return Err("该安装包未提供 SHA-256 校验值，无法校验文件完整性；请先确认后再安装".into());
    }

    let data_dir = st.engine.data_dir();
    let (file_path, sha256, verified) = match download_asset(&updater.http, &data_dir, &latest.tag_name, &asset, false, emit_progress).await {
        Ok(v) => v,
        Err(e) => {
            emit_progress(UpdateProgress {
                stage: "error".into(),
                downloaded: 0,
                total: None,
                percent: None,
                message: e.clone(),
            });
            return Err(e);
        }
    };

    emit_progress(UpdateProgress {
        stage: "installing".into(),
        downloaded: asset.size,
        total: Some(asset.size),
        percent: Some(100.0),
        message: "正在启动安装程序…".into(),
    });

    let path_for_launch = file_path.clone();
    let outcome = tauri::async_runtime::spawn_blocking(move || launch_installer(&path_for_launch))
        .await
        .map_err(|e| e.to_string())??;

    emit_progress(UpdateProgress {
        stage: "ready".into(),
        downloaded: asset.size,
        total: Some(asset.size),
        percent: Some(100.0),
        message: outcome.message.clone(),
    });

    if outcome.should_exit {
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(700)).await;
            handle.exit(0);
        });
    }

    Ok(InstallUpdateResult {
        tag_name: latest.tag_name,
        file_path: file_path.to_string_lossy().into_owned(),
        sha256,
        verified,
        action: outcome.action.to_string(),
        message: outcome.message,
        should_exit: outcome.should_exit,
    })
}

// ---------------------------------------------------------------- 单元测试

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn normalizes_repo_inputs() {
        assert_eq!(normalize_repo("").unwrap(), DEFAULT_UPDATE_REPO);
        assert_eq!(normalize_repo("Timonx-xx/devpulse").unwrap(), "Timonx-xx/devpulse");
        assert_eq!(normalize_repo("https://github.com/Timonx-xx/devpulse").unwrap(), "Timonx-xx/devpulse");
        assert_eq!(normalize_repo("https://github.com/Timonx-xx/devpulse.git").unwrap(), "Timonx-xx/devpulse");
        assert_eq!(normalize_repo("https://github.com/Timonx-xx/devpulse/releases/latest").unwrap(), "Timonx-xx/devpulse");
        assert_eq!(normalize_repo("git@github.com:Timonx-xx/devpulse.git").unwrap(), "Timonx-xx/devpulse");
        assert_eq!(normalize_repo("github.com/org-1/app_2/").unwrap(), "org-1/app_2");
        assert!(normalize_repo("https://evil.example.com/a/b").is_err());
        assert!(normalize_repo("only-owner").is_err());
        assert!(normalize_repo("../etc/passwd").is_err());
    }

    #[test]
    fn injected_version_tracks_release_tag_or_package() {
        let expected = build_tag().filter(|tag| parse_semver(tag).is_some())
            .map(|tag| tag.trim_start_matches(['v', 'V']))
            .unwrap_or(env!("CARGO_PKG_VERSION"));
        assert_eq!(env!("DEVPULSE_VERSION"), expected);
    }

    #[test]
    fn compares_semver_and_commit_tags() {
        assert!(is_newer_release("0.2.0", None, None, "v0.2.10-v2-rust.c85fcb3"));
        assert!(!is_newer_release("0.2.0", None, Some("c85fcb3"), "v0.2.10-v2-rust.c85fcb3"));
        assert!(!is_newer_release("0.2.0", Some("v0.2.10-v2-rust.c85fcb3"), None, "v0.2.10-v2-rust.c85fcb3"));
        assert!(is_newer_release("0.2.0", Some("v0.2.9-v2-rust.206efea"), Some("206efea"), "v0.2.10-v2-rust.c85fcb3"));
        assert!(is_newer_release("0.2.0", Some("v0.2.10-v2-rust.c85fcb3"), None, "v0.2.10"));
        assert!(!is_newer_release("0.2.10", None, None, "v0.2.10-v2-rust.c85fcb3"));
        assert!(is_newer_release("0.2.10", None, None, "v0.3.0"));
        // 非三段式 tag（如 v1-pds-final）不应触发误报
        assert!(!is_newer_release("0.2.0", None, None, "v1-pds-final"));
    }

    #[test]
    fn selects_platform_assets_and_extracts_sha256() {
        let assets = vec![
            GhAsset {
                name: "DevPulse_0.2.0_x64-setup.exe".into(),
                size: 4_100_223,
                browser_download_url: "https://github.com/Timonx-xx/devpulse/releases/download/v0.2.10-v2-rust.c85fcb3/DevPulse_0.2.0_x64-setup.exe".into(),
                content_type: Some("application/x-msdownload".into()),
                digest: Some("sha256:1fe10333b7c235415ca5bc4a48c3abe1f393a73c0ea470652d909e286f690b42".into()),
            },
            GhAsset {
                name: "DevPulse_0.2.0_aarch64.dmg".into(),
                size: 5_000_000,
                browser_download_url: "https://github.com/Timonx-xx/devpulse/releases/download/v0.2.10-v2-rust.c85fcb3/DevPulse_0.2.0_aarch64.dmg".into(),
                content_type: None,
                digest: None,
            },
            GhAsset {
                name: "DevPulse_0.2.0_x64.dmg".into(),
                size: 5_100_000,
                browser_download_url: "https://github.com/Timonx-xx/devpulse/releases/download/v0.2.10-v2-rust.c85fcb3/DevPulse_0.2.0_x64.dmg".into(),
                content_type: None,
                digest: None,
            },
        ];
        let body = "SHA-256\nDevPulse_0.2.0_aarch64.dmg: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

        let win = select_platform_asset(&assets, "windows", "x86_64", body).unwrap();
        assert_eq!(win.name, "DevPulse_0.2.0_x64-setup.exe");
        assert_eq!(win.sha256.as_deref(), Some("1fe10333b7c235415ca5bc4a48c3abe1f393a73c0ea470652d909e286f690b42"));

        let mac_arm = select_platform_asset(&assets, "macos", "aarch64", body).unwrap();
        assert_eq!(mac_arm.name, "DevPulse_0.2.0_aarch64.dmg");
        assert_eq!(mac_arm.sha256.as_deref(), Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"));

        let mac_x64 = select_platform_asset(&assets, "macos", "x86_64", body).unwrap();
        assert_eq!(mac_x64.name, "DevPulse_0.2.0_x64.dmg");
        assert!(mac_x64.sha256.is_none());

        assert!(select_platform_asset(&assets, "linux", "x86_64", body).is_none());
    }

    #[test]
    fn picks_highest_non_draft_release() {
        let releases = vec![
            GhRelease {
                tag_name: "v0.3.0".into(),
                name: Some("Draft".into()),
                body: None,
                html_url: "https://github.com/Timonx-xx/devpulse/releases/tag/v0.3.0".into(),
                draft: true,
                prerelease: false,
                published_at: None,
                assets: vec![],
            },
            GhRelease {
                tag_name: "v0.2.10-v2-rust.c85fcb3".into(),
                name: Some("Pre".into()),
                body: None,
                html_url: "https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.10-v2-rust.c85fcb3".into(),
                draft: false,
                prerelease: true,
                published_at: Some("2026-12-23T05:53:23Z".into()),
                assets: vec![],
            },
            GhRelease {
                tag_name: "v0.2.9".into(),
                name: Some("Stable".into()),
                body: None,
                html_url: "https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.9".into(),
                draft: false,
                prerelease: false,
                published_at: Some("2026-12-22T05:53:23Z".into()),
                assets: vec![],
            },
        ];

        assert_eq!(pick_latest_release(&releases, true).unwrap().tag_name, "v0.2.10-v2-rust.c85fcb3");
        assert_eq!(pick_latest_release(&releases, false).unwrap().tag_name, "v0.2.9");
    }

    #[tokio::test]
    async fn check_and_download_verify_roundtrip() {
        let payload = b"devpulse-installer-binary-payload-v0.2.11".to_vec();
        let expected_sha = hex::encode(Sha256::digest(&payload));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let download_url = format!("http://{addr}/download/DevPulse_0.2.11_x64-setup.exe");

        let releases_json = serde_json::json!([
            {
                "tag_name": "v0.2.11-v2-rust.1234567",
                "name": "DevPulse 0.2.11",
                "body": format!("修复更新体验\n\nSHA-256\n{expected_sha}"),
                "html_url": "https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.11-v2-rust.1234567",
                "draft": false,
                "prerelease": true,
                "published_at": "2026-12-23T07:00:00Z",
                "assets": [
                    {
                        "name": "DevPulse_0.2.11_x64-setup.exe",
                        "size": payload.len(),
                        "browser_download_url": download_url,
                        "content_type": "application/x-msdownload",
                        "digest": format!("sha256:{expected_sha}")
                    }
                ]
            }
        ])
        .to_string();

        let srv_payload = payload.clone();
        let srv_json = releases_json.clone();
        let server = tokio::spawn(async move {
            for _ in 0..4 {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.starts_with("GET /repos/Timonx-xx/devpulse/releases") {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        srv_json.len(),
                        srv_json
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else if req.starts_with("GET /download/") {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        srv_payload.len()
                    );
                    let _ = sock.write_all(header.as_bytes()).await;
                    let _ = sock.write_all(&srv_payload).await;
                }
            }
        });

        let http = build_http_client(true).unwrap();
        let cfg = UpdateConfig {
            repo: DEFAULT_UPDATE_REPO.into(),
            default_repo: DEFAULT_UPDATE_REPO.into(),
            include_prerelease: true,
            dismissed_tag: None,
        };
        let checked = check_updates_inner(
            &http,
            &format!("http://{addr}"),
            &cfg,
            "0.2.0",
            Some("v0.2.10-v2-rust.c85fcb3"),
            Some("c85fcb3"),
            "windows",
            "x86_64",
        )
        .await
        .unwrap();

        assert!(checked.has_update);
        let rel = checked.latest.unwrap();
        assert_eq!(rel.tag_name, "v0.2.11-v2-rust.1234567");
        let asset = rel.asset.unwrap();
        assert_eq!(asset.sha256.as_deref(), Some(expected_sha.as_str()));

        let tmp = std::env::temp_dir().join(format!("devpulse-updater-test-{}", now_ms()));
        let mut stages = Vec::new();
        let (path, sha, verified) = download_asset(&http, &tmp, &rel.tag_name, &asset, true, |p| {
            stages.push(p.stage);
        })
        .await
        .unwrap();
        assert!(verified);
        assert_eq!(sha, expected_sha);
        assert_eq!(fs::read(&path).unwrap(), payload);
        assert!(stages.contains(&"downloading".to_string()));
        assert!(stages.contains(&"verifying".to_string()));

        // 验证错误 SHA-256 会拦截并删除临时文件
        let mut bad_asset = asset.clone();
        bad_asset.name = "DevPulse_bad_x64-setup.exe".into();
        bad_asset.sha256 = Some("0".repeat(64));
        let err = download_asset(&http, &tmp, &rel.tag_name, &bad_asset, true, |_| {}).await;
        assert!(err.is_err());

        // 验证缺失 SHA-256 时不输出“正在校验完整性”误导文案且 verified=false
        let mut unverified_asset = asset.clone();
        unverified_asset.name = "DevPulse_noshacheck_x64-setup.exe".into();
        unverified_asset.sha256 = None;
        let mut msgs = Vec::new();
        let (_, _, verified_flag) = download_asset(&http, &tmp, &rel.tag_name, &unverified_asset, true, |p| {
            msgs.push(p.message);
        })
        .await
        .unwrap();
        assert!(!verified_flag);
        assert!(msgs.iter().any(|m| m.contains("未提供 SHA-256")));
        assert!(!msgs.iter().any(|m| m.contains("正在校验安装包 SHA-256")));

        let _ = fs::remove_dir_all(&tmp);
        server.abort();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn parses_hdiutil_plist_mount_and_dev_entry() {
        let plist = r#"<plist><dict><key>system-entities</key><array><dict><key>dev-entry</key><string>/dev/disk5s1</string><key>mount-point</key><string>/Volumes/DevPulse 0.2.16</string></dict></array></dict></plist>"#;
        assert_eq!(parse_hdiutil_mount_point(plist), Some(PathBuf::from("/Volumes/DevPulse 0.2.16")));
        assert_eq!(parse_hdiutil_dev_entry(plist).as_deref(), Some("/dev/disk5s1"));
    }
}
