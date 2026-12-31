//! 用量页：台账查询、本人提交计数，以及长图的保存与复制。全部只在本机读写。

use std::collections::HashSet;
use std::path::PathBuf;

use devpulse_core::store::usage::{UsageQuery, UsageStats};
use devpulse_runner::git;
use serde::Serialize;
use tauri::{AppHandle, State};
use tauri_plugin_clipboard_manager::ClipboardExt;
use tauri_plugin_dialog::DialogExt;

use super::{AppState, CmdResult, err, store};

#[tauri::command]
pub async fn usage_stats(st: State<'_, AppState>, query: UsageQuery) -> CmdResult<UsageStats> {
    store(&st).usage_stats(&query).map_err(err)
}

#[derive(Debug, Default, PartialEq, Serialize)]
pub struct CommitCount {
    count: usize,
    /// 仓库过大只扫描了一部分，`count` 是下限。
    partial: bool,
    /// 读取失败的项目名。
    failed: Vec<String>,
}

/// 逐仓库统计 `[from, to)` 内本人的非合并提交；同一仓库只扫一次，同一哈希只计一次。
fn count_commits(repos: Vec<(String, PathBuf)>, from: i64, to: i64) -> CommitCount {
    let mut seen_repos = HashSet::new();
    let mut hashes = HashSet::new();
    let mut out = CommitCount::default();
    for (name, dir) in repos {
        if !git::is_repo(&dir) {
            continue;
        }
        let root = git::toplevel(&dir).unwrap_or(dir);
        if !seen_repos.insert(std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone())) {
            continue;
        }
        match git::local_commits_since(&root, from, usize::MAX) {
            Ok(report) => {
                out.partial |= report.truncated;
                hashes.extend(report.commits.into_iter().filter(|c| !c.is_merge && c.committed_at < to).map(|c| c.hash));
            }
            Err(_) => out.failed.push(name),
        }
    }
    out.count = hashes.len();
    out
}

/// `project` 为台账的项目分组键；空串表示无项目，没有可统计的仓库。
#[tauri::command]
pub async fn usage_commit_count(
    st: State<'_, AppState>,
    from: i64,
    to: i64,
    space: Option<String>,
    project: Option<String>,
) -> CmdResult<CommitCount> {
    let repos: Vec<(String, PathBuf)> = {
        let s = store(&st);
        let keys = s.usage_projects().map_err(err)?;
        s.list_projects()
            .map_err(err)?
            .into_iter()
            .filter(|p| space.as_ref().is_none_or(|id| *id == p.project.space_id))
            .filter(|p| project.as_ref().is_none_or(|key| keys.get(&p.project.id).is_some_and(|r| r.key == *key)))
            .filter_map(|p| {
                let path = p.local_path.filter(|x| !x.trim().is_empty())?;
                Some((p.project.name, PathBuf::from(path.trim())))
            })
            .collect()
    };
    tauri::async_runtime::spawn_blocking(move || count_commits(repos, from, to)).await.map_err(err)
}

fn png_body<'a>(request: &'a tauri::ipc::Request<'_>) -> CmdResult<&'a [u8]> {
    match request.body() {
        tauri::ipc::InvokeBody::Raw(bytes) if bytes.starts_with(b"\x89PNG\r\n\x1a\n") => Ok(bytes),
        _ => Err("图片数据无效".into()),
    }
}

/// 文件名来自界面（百分号编码），只保留各平台都允许的字符。
fn image_file_name(raw: &str) -> String {
    let name: String = url::form_urlencoded::parse(format!("n={}", raw.replace('+', "%2B")).as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control() && !r#"\/:*?"<>|"#.contains(*c))
        .take(120)
        .collect();
    let stem = name.trim_end_matches(".png").trim_matches(['.', ' ']);
    format!("{}.png", if stem.is_empty() { "Miaomo-用量" } else { stem })
}

/// 弹出保存对话框写入 PNG；用户取消时返回 `false`。
#[tauri::command]
pub async fn save_usage_image(app: AppHandle, request: tauri::ipc::Request<'_>) -> CmdResult<bool> {
    let bytes = png_body(&request)?.to_vec();
    let name = image_file_name(request.headers().get("x-file-name").and_then(|v| v.to_str().ok()).unwrap_or_default());
    tauri::async_runtime::spawn_blocking(move || {
        let Some(picked) = app.dialog().file().set_file_name(&name).add_filter("PNG 图片", &["png"]).blocking_save_file() else {
            return Ok(false);
        };
        let path = picked.into_path().map_err(|_| "请选择本地文件路径".to_string())?;
        std::fs::write(&path, bytes).map_err(|e| format!("保存图片失败：{e}"))?;
        Ok(true)
    })
    .await
    .map_err(err)?
}

/// 走系统剪贴板接口：网页剪贴板在 WebKit 中要求生成图片前就占用用户手势，长图来不及。
#[tauri::command]
pub async fn copy_usage_image(app: AppHandle, request: tauri::ipc::Request<'_>) -> CmdResult<()> {
    let bytes = png_body(&request)?.to_vec();
    tauri::async_runtime::spawn_blocking(move || {
        let image = tauri::image::Image::from_bytes(&bytes).map_err(err)?;
        app.clipboard().write_image(&image).map_err(|e| format!("写入剪贴板失败：{e}"))
    })
    .await
    .map_err(err)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::process::Command;

    fn run(dir: &Path, args: &[&str]) {
        let ok = Command::new("git").current_dir(dir).args(args).output().unwrap();
        assert!(ok.status.success(), "{args:?}: {}", String::from_utf8_lossy(&ok.stderr));
    }

    #[test]
    fn commits_are_deduplicated_and_exclude_merges_and_others() {
        let base = std::env::temp_dir().join(format!("devpulse-usage-{}", devpulse_core::ids::new_id()));
        let a = base.join("a");
        std::fs::create_dir_all(&a).unwrap();
        run(&a, &["init", "-qb", "main"]);
        run(&a, &["config", "user.name", "Me"]);
        run(&a, &["config", "user.email", "me@example.com"]);
        run(&a, &["config", "commit.gpgsign", "false"]);
        let commit = |msg: &str| run(&a, &["commit", "-q", "--allow-empty", "-m", msg]);
        commit("一");
        run(&a, &["checkout", "-qb", "feat"]);
        commit("二");
        run(&a, &["checkout", "-q", "main"]);
        commit("三");
        run(&a, &["merge", "-q", "--no-ff", "feat", "-m", "合并"]);
        run(&a, &["commit", "-q", "--allow-empty", "--author=Peer <peer@example.com>", "-m", "他人"]);
        let b = base.join("b");
        run(&base, &["clone", "-q", a.to_str().unwrap(), b.to_str().unwrap()]);
        run(&b, &["config", "user.name", "Me"]);
        run(&b, &["config", "user.email", "me@example.com"]);

        let repos = || vec![("a".into(), a.clone()), ("a2".into(), a.clone()), ("b".into(), b.clone()), ("none".into(), base.join("x"))];
        let all = count_commits(repos(), 0, i64::MAX);
        assert_eq!(all, CommitCount { count: 3, partial: false, failed: vec![] }, "克隆仓库的相同提交只计一次");
        assert_eq!(count_commits(repos(), 0, 1000).count, 0, "范围结束之后的提交不计");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn image_file_name_is_safe_on_every_platform() {
        assert_eq!(image_file_name("Miaomo-%E7%94%A8%E9%87%8F.png"), "Miaomo-用量.png");
        assert_eq!(image_file_name("..%2F..%5Ca%3Ab.png"), "ab.png");
        assert_eq!(image_file_name(""), "Miaomo-用量.png");
    }
}
