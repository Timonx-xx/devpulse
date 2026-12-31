use serde::{Deserialize, Serialize};

pub const MAX_DEVICE_MODEL_LEN: usize = 80;
pub const MAX_OS_VERSION_LEN: usize = 80;
pub const MAX_APP_VERSION_LEN: usize = 40;

/// 严格 4 字段上报载荷：`deny_unknown_fields` 从协议层保证绝不接收额外信息。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PingPayload {
    pub install_id: String,
    pub device_model: String,
    pub os_version: String,
    pub app_version: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedPing {
    pub install_id: String,
    pub device_model: String,
    pub os_version: String,
    pub os_family: &'static str,
    pub app_version: String,
}

impl PingPayload {
    pub fn validate(&self) -> Result<ValidatedPing, &'static str> {
        let install_id = self.install_id.trim().to_ascii_lowercase();
        if !is_valid_uuid_v4(&install_id) {
            return Err("invalid install_id");
        }

        let app_version = sanitize_text(&self.app_version, MAX_APP_VERSION_LEN);
        if app_version.is_empty()
            || !app_version
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
        {
            return Err("invalid app_version");
        }

        let os_version = sanitize_text(&self.os_version, MAX_OS_VERSION_LEN);
        if os_version.is_empty() {
            return Err("invalid os_version");
        }

        let device_model = sanitize_text(&self.device_model, MAX_DEVICE_MODEL_LEN);
        if device_model.is_empty() {
            return Err("invalid device_model");
        }

        let os_family = classify_os_family(&os_version);

        Ok(ValidatedPing {
            install_id,
            device_model,
            os_version,
            os_family,
            app_version,
        })
    }
}

/// 校验标准小写 UUIDv4（`8-4-4-4-12`，版本位 `4`，变体位 `8/9/a/b`）。
pub fn is_valid_uuid_v4(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    for (i, &c) in b.iter().enumerate() {
        match i {
            8 | 13 | 18 | 23 => {
                if c != b'-' {
                    return false;
                }
            }
            14 => {
                if c != b'4' {
                    return false;
                }
            }
            19 => {
                if !matches!(c, b'8' | b'9' | b'a' | b'b') {
                    return false;
                }
            }
            _ => {
                if !matches!(c, b'0'..=b'9' | b'a'..=b'f') {
                    return false;
                }
            }
        }
    }
    true
}

pub fn sanitize_text(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut prev_space = false;
    for ch in raw.trim().chars() {
        if ch.is_control() {
            continue;
        }
        if ch.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
        if out.chars().count() >= max_chars {
            break;
        }
    }
    out.trim().to_string()
}

pub fn classify_os_family(os_version: &str) -> &'static str {
    let lower = os_version.to_ascii_lowercase();
    if lower.contains("macos") || lower.contains("darwin") || lower.contains("os x") {
        "macOS"
    } else if lower.contains("windows") || lower.starts_with("win") {
        "Windows"
    } else if lower.contains("linux")
        || lower.contains("ubuntu")
        || lower.contains("debian")
        || lower.contains("fedora")
        || lower.contains("arch")
        || lower.contains("centos")
        || lower.contains("manjaro")
        || lower.contains("nixos")
    {
        "Linux"
    } else {
        "Other"
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakdownScope {
    All,
    Days30,
    Days7,
    Online,
}

impl BreakdownScope {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim) {
            Some("30d") => Self::Days30,
            Some("7d") => Self::Days7,
            Some("online") => Self::Online,
            _ => Self::All,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Days30 => "30d",
            Self::Days7 => "7d",
            Self::Online => "online",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct BucketCount {
    pub label: String,
    pub count: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct DailyPoint {
    pub day: String,
    pub new_installs: u64,
    pub active_installs: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReleaseDownloadRow {
    pub tag: String,
    pub published_at: String,
    pub desktop_downloads: u64,
    pub updater_downloads: u64,
    pub total_downloads: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct GithubDownloadStats {
    pub repo: String,
    pub fetched_at_ms: i64,
    pub stale: bool,
    pub error: Option<String>,
    pub desktop_total: u64,
    pub windows_x64: u64,
    pub macos_arm64: u64,
    pub macos_x64: u64,
    pub updater_total: u64,
    pub all_assets_total: u64,
    pub recent_releases: Vec<ReleaseDownloadRow>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SummaryResponse {
    pub generated_at_ms: i64,
    pub timezone: &'static str,
    pub scope: &'static str,
    pub online_window_minutes: u64,
    pub total_installs: u64,
    pub online_now: u64,
    pub active_1h: u64,
    pub dau: u64,
    pub wau: u64,
    pub mau: u64,
    pub new_today: u64,
    pub new_7d: u64,
    pub new_30d: u64,
    pub daily_series: Vec<DailyPoint>,
    pub os_families: Vec<BucketCount>,
    pub os_versions: Vec<BucketCount>,
    pub device_models: Vec<BucketCount>,
    pub app_versions: Vec<BucketCount>,
    pub github_downloads: Option<GithubDownloadStats>,
}
