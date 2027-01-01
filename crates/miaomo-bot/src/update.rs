//! 自升级：从 GitHub 正式版下载，校验 SHA-256 并试运行后原地替换。设置 `MIAOMO_BOT_AUTO_UPDATE=0` 可关闭自动升级。
use super::env_non_empty;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, SystemTime},
};

pub const VERSION: &str = env!("MIAOMO_BOT_VERSION");
const RELEASES: &str = "https://github.com/Timonx-xx/miaomo/releases";
pub const CHECK_EVERY: Duration = Duration::from_secs(24 * 3600);
const MAX_BYTES: usize = 100 * 1024 * 1024;

type Ver = (u64, u64, u64);
// 桌面端在多线程运行时里调用，错误需可跨线程
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn parse(v: &str) -> Option<Ver> {
    let mut it = v.trim().trim_start_matches('v').split('.').map(|p| p.parse().ok());
    let out = (it.next()??, it.next()??, it.next()??);
    it.next().is_none().then_some(out)
}

fn asset() -> Option<&'static str> {
    Some(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "miaomo-bot-macos-aarch64",
        ("macos", "x86_64") => "miaomo-bot-macos-x86_64",
        ("linux", "aarch64") => "miaomo-bot-linux-aarch64-musl",
        ("linux", "x86_64") => "miaomo-bot-linux-x86_64-musl",
        ("windows", "x86_64") => "miaomo-bot-windows-x86_64.exe",
        _ => return None,
    })
}

/// 正式版且未关闭时才自动升级。
pub fn auto_enabled() -> bool {
    parse(VERSION).is_some()
        && !env_non_empty(&["MIAOMO_BOT_AUTO_UPDATE"])
            .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"))
}

async fn latest() -> Result<String> {
    let resp = super::http_client(15).map_err(|e| e.to_string())?.get(format!("{RELEASES}/latest")).send().await?;
    let tag = resp
        .headers()
        .get("location")
        .and_then(|l| l.to_str().ok())
        .and_then(|l| l.rsplit_once("/tag/"))
        .map(|(_, t)| t.to_owned())
        .filter(|t| parse(t).is_some());
    tag.ok_or_else(|| "无法读取最新版本号".into())
}

fn verify_sum(bytes: &[u8], sums: &str) -> Result<()> {
    let want = sums.split_whitespace().next().unwrap_or("");
    if want.len() != 64 || !want.eq_ignore_ascii_case(&devpulse_core::bot::sha256_hex(bytes)) {
        return Err("SHA-256 校验不一致，已放弃升级".into());
    }
    Ok(())
}

/// 读取某个已安装程序的版本；旧版没有 `--version`，返回 `None`。
/// 附带不存在的 profile，旧版会直接退出，不会弹出钥匙串授权或改动真实凭据。
fn version_of(exe: &Path) -> std::io::Result<Option<String>> {
    let out = Command::new(exe)
        .args(["--version", "--profile", "__version_probe"])
        .env("MIAOMO_BOT_AUTO_UPDATE", "0")
        .stdin(Stdio::null())
        .output()?;
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(out.status.success().then(|| text.trim().strip_prefix("miaomo-bot ").map(str::to_owned)).flatten())
}

fn install(target: &Path, bytes: &[u8], version: &str) -> Result<()> {
    let dir = target.parent().ok_or("安装路径无效")?;
    let id = devpulse_core::ids::new_id();
    let ext = if cfg!(windows) { ".exe" } else { "" };
    let tmp = dir.join(format!(".miaomo-bot-new-{id}{ext}"));
    let done = (|| -> Result<()> {
        std::fs::write(&tmp, bytes).map_err(|e| format!("无法写入 {}：{e}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
        }
        if version_of(&tmp)?.and_then(|v| parse(&v)) != parse(version) {
            return Err("新版本无法在本机运行，已保留当前版本".into());
        }
        if cfg!(windows) && target.exists() {
            // 运行中的 exe 不能覆盖，但可以改名；旧文件下次升级时清理
            let old = dir.join(format!(".miaomo-bot-old-{id}.exe"));
            std::fs::rename(target, &old)?;
            if let Err(e) = std::fs::rename(&tmp, target) {
                let _ = std::fs::rename(&old, target);
                return Err(e.into());
            }
            return Ok(());
        }
        Ok(std::fs::rename(&tmp, target)?)
    })();
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done
}

fn clean_old(target: &Path) {
    for f in target.parent().and_then(|d| std::fs::read_dir(d).ok()).into_iter().flatten().flatten() {
        if f.file_name().to_string_lossy().starts_with(".miaomo-bot-old-") {
            let _ = std::fs::remove_file(f.path());
        }
    }
}

/// 把 `target` 升级到最新正式版；`current` 为 `None` 表示没有版本号的旧版，必定升级。
async fn upgrade(target: &Path, current: Option<&str>, check_only: bool) -> Result<Value> {
    clean_old(target);
    let tag = latest().await?;
    let version = tag.trim_start_matches('v');
    if current.and_then(parse).is_some_and(|c| Some(c) >= parse(version)) {
        return Ok(json!({"updated": false, "version": current, "latest": version}));
    }
    if check_only {
        return Ok(json!({"updated": false, "available": true, "version": current, "latest": version}));
    }
    let name = asset().ok_or("当前系统没有预编译版本，请自行构建")?;
    let http = reqwest::Client::builder().https_only(true).timeout(Duration::from_secs(300)).build()?;
    let base = format!("{RELEASES}/download/{tag}/{name}");
    let sums = http.get(format!("{base}.sha256")).send().await?.error_for_status()?.text().await?;
    let resp = http.get(&base).send().await?.error_for_status()?;
    if resp.content_length().is_some_and(|n| n > MAX_BYTES as u64) {
        return Err("下载文件大小异常".into());
    }
    let bytes = resp.bytes().await?;
    verify_sum(&bytes, &sums)?;
    install(target, &bytes, version)?;
    Ok(json!({"updated": true, "from": current, "version": version, "path": target}))
}

fn own_path() -> Result<PathBuf> {
    Ok(std::fs::canonicalize(std::env::current_exe()?)?)
}

/// `miaomo-bot update [--check]`
pub async fn command(check_only: bool) -> std::result::Result<Value, String> {
    if parse(VERSION).is_none() {
        return Ok(json!({"updated": false, "version": VERSION, "note": "本地构建不支持自动升级"}));
    }
    let path = own_path().map_err(|e| e.to_string())?;
    upgrade(&path, Some(VERSION), check_only).await.map_err(|e| format!("升级失败：{e}"))
}

/// 守护进程用：升级成功后返回新程序路径。
pub async fn for_daemon() -> Result<Option<PathBuf>> {
    let path = own_path()?;
    Ok((upgrade(&path, Some(VERSION), false).await?["updated"] == true).then_some(path))
}

/// 每天最多一次，在后台独立进程里升级，不拖慢当前命令。
pub fn spawn_daily(config_dir: &Path) {
    let stamp = config_dir.join("update-check");
    let fresh = std::fs::metadata(&stamp)
        .and_then(|m| m.modified())
        .is_ok_and(|t| SystemTime::now().duration_since(t).is_ok_and(|d| d < CHECK_EVERY));
    if !auto_enabled() || fresh || std::fs::write(&stamp, b"").is_err() {
        return;
    }
    let Ok(exe) = own_path() else { return };
    let mut cmd = Command::new(exe);
    cmd.arg("update").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000 | 0x0000_0200); // 无窗口、独立进程组
    let _ = cmd.spawn();
}

/// 供桌面端调用：升级安装脚本放在默认位置的 `miaomo-bot`；未安装或已最新时返回 `None`。
pub async fn upgrade_installed() -> std::result::Result<Option<String>, String> {
    let path = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("miaomo-bot").join("miaomo-bot.exe"))
    } else {
        std::env::var_os("HOME").map(|d| PathBuf::from(d).join(".local/bin/miaomo-bot"))
    };
    let Some(path) = path.and_then(|p| std::fs::canonicalize(p).ok()) else { return Ok(None) };
    let probe = path.clone();
    let current = tokio::task::spawn_blocking(move || version_of(&probe))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    if current.as_deref() == Some("dev") {
        return Ok(None);
    }
    let v = upgrade(&path, current.as_deref(), false).await.map_err(|e| e.to_string())?;
    Ok((v["updated"] == true).then(|| v["version"].as_str().unwrap_or_default().to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions_numerically() {
        assert!(parse("v0.2.172") > parse("0.2.99"));
        assert!(parse("0.3.0") > parse("0.2.999"));
        assert_eq!(parse("dev"), None);
        assert_eq!(parse("1.2.3-rc.1"), None);
        assert!(!auto_enabled(), "本地构建不能自动升级");
    }

    #[test]
    fn rejects_wrong_or_missing_checksum() {
        let good = devpulse_core::bot::sha256_hex(b"bin");
        assert!(verify_sum(b"bin", &format!("{good}  miaomo-bot\n")).is_ok());
        assert!(verify_sum(b"bad", &good).is_err());
        assert!(verify_sum(b"bin", "").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn install_replaces_only_when_new_binary_runs() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("miaomo-bot");
        std::fs::write(&target, "old").unwrap();
        // 不能运行或版本不符：保留旧版，不留临时文件
        assert!(install(&target, b"#!/bin/sh\nexit 3\n", "9.9.9").is_err());
        assert!(install(&target, b"#!/bin/sh\necho 'miaomo-bot 1.0.0'\n", "9.9.9").is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"old");
        install(&target, b"#!/bin/sh\necho 'miaomo-bot 9.9.9'\n", "9.9.9").unwrap();
        assert_eq!(version_of(&target).unwrap().as_deref(), Some("9.9.9"));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
