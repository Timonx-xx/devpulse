use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use tokio::sync::Mutex;

use crate::model::{GithubDownloadStats, ReleaseDownloadRow};

const CACHE_TTL_MS: i64 = 10 * 60 * 1000;

pub struct GithubDownloadsCache {
    repo: String,
    token: Option<String>,
    http: reqwest::Client,
    cached: Mutex<Option<GithubDownloadStats>>,
}

#[derive(Debug, Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Debug, Deserialize)]
struct GhAsset {
    name: String,
    #[serde(default)]
    download_count: u64,
}

impl GithubDownloadsCache {
    pub fn new(repo: String, token: Option<String>) -> Self {
        let http = reqwest::Client::builder()
            .user_agent("miaomo-telemetry/1.0")
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(10))
            .build()
            .expect("github reqwest client");
        Self {
            repo,
            token: token.filter(|s| !s.trim().is_empty()),
            http,
            cached: Mutex::new(None),
        }
    }

    pub async fn get(&self) -> GithubDownloadStats {
        let now = now_ms();
        {
            let guard = self.cached.lock().await;
            if let Some(prev) = guard.as_ref()
                && now - prev.fetched_at_ms < CACHE_TTL_MS
                && !prev.stale
            {
                return prev.clone();
            }
        }

        match self.fetch_fresh(now).await {
            Ok(fresh) => {
                let mut guard = self.cached.lock().await;
                *guard = Some(fresh.clone());
                fresh
            }
            Err(err) => {
                let guard = self.cached.lock().await;
                if let Some(prev) = guard.as_ref() {
                    let mut stale = prev.clone();
                    stale.stale = true;
                    stale.error = Some(err);
                    return stale;
                }
                GithubDownloadStats {
                    repo: self.repo.clone(),
                    fetched_at_ms: now,
                    stale: true,
                    error: Some(err),
                    desktop_total: 0,
                    windows_x64: 0,
                    macos_arm64: 0,
                    macos_x64: 0,
                    updater_total: 0,
                    all_assets_total: 0,
                    recent_releases: Vec::new(),
                }
            }
        }
    }

    async fn fetch_fresh(&self, now: i64) -> Result<GithubDownloadStats, String> {
        let url = format!(
            "https://api.github.com/repos/{}/releases?per_page=100",
            self.repo
        );
        let mut req = self
            .http
            .get(&url)
            .header("Accept", "application/vnd.github+json");
        if let Some(tok) = &self.token {
            req = req.header("Authorization", format!("Bearer {}", tok.trim()));
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("GitHub API 请求失败：{e}"))?;
        if !resp.status().is_success() {
            return Err(format!("GitHub API 返回 HTTP {}", resp.status().as_u16()));
        }
        let releases: Vec<GhRelease> = resp
            .json()
            .await
            .map_err(|e| format!("GitHub API 解析失败：{e}"))?;

        let mut desktop_total = 0u64;
        let mut windows_x64 = 0u64;
        let mut macos_arm64 = 0u64;
        let mut macos_x64 = 0u64;
        let mut updater_total = 0u64;
        let mut all_assets_total = 0u64;
        let mut recent_releases = Vec::new();

        for rel in releases.into_iter().filter(|r| !r.draft) {
            let mut r_desktop = 0u64;
            let mut r_updater = 0u64;
            let mut r_total = 0u64;
            for asset in &rel.assets {
                let name = asset.name.to_ascii_lowercase();
                let n = asset.download_count;
                if name.ends_with(".sig") || name.ends_with(".sha256") || name == "latest.json" {
                    continue;
                }
                r_total += n;
                if name.ends_with("-setup.exe") || name.ends_with(".msi") {
                    r_desktop += n;
                    windows_x64 += n;
                } else if name.ends_with("_aarch64.dmg") || name.ends_with("_arm64.dmg") {
                    r_desktop += n;
                    macos_arm64 += n;
                } else if name.ends_with("_x64.dmg") || name.ends_with("_x86_64.dmg") {
                    r_desktop += n;
                    macos_x64 += n;
                } else if name.ends_with(".dmg") {
                    r_desktop += n;
                } else if name.ends_with(".app.tar.gz") {
                    r_updater += n;
                }
            }
            desktop_total += r_desktop;
            updater_total += r_updater;
            all_assets_total += r_total;

            if recent_releases.len() < 12 {
                recent_releases.push(ReleaseDownloadRow {
                    tag: rel.tag_name,
                    published_at: rel
                        .published_at
                        .as_deref()
                        .and_then(|s| s.get(..10))
                        .unwrap_or("")
                        .to_string(),
                    desktop_downloads: r_desktop,
                    updater_downloads: r_updater,
                    total_downloads: r_total,
                });
            }
        }

        Ok(GithubDownloadStats {
            repo: self.repo.clone(),
            fetched_at_ms: now,
            stale: false,
            error: None,
            desktop_total,
            windows_x64,
            macos_arm64,
            macos_x64,
            updater_total,
            all_assets_total,
            recent_releases,
        })
    }
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
