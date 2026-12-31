//! 会话导出：脱敏后的文本先回到界面预览，保存时原样写入用户在系统对话框里选定的文件。

use std::path::Path;

use tauri_plugin_dialog::DialogExt;

/// 单次导出上限，防止超长日志拖垮界面。
const MAX_BYTES: usize = 4 * 1024 * 1024;

fn hide_path(text: &str, path: &str, label: &str) -> String {
    let path = path.trim_end_matches(['/', '\\']);
    // 盘符或根目录过短，替换会误伤正文
    if path.len() < 4 {
        return text.to_owned();
    }
    let mut out = text.to_owned();
    for form in [path.to_owned(), path.replace('\\', "/"), path.replace('\\', "\\\\")] {
        out = out.replace(&form, label);
    }
    out
}

/// 去掉本机绝对路径与凭据。先换工作区再换个人目录，长路径优先。
fn clean(text: &str, workspace: Option<&str>, project: Option<&str>, home: Option<&Path>) -> String {
    let mut out = text.to_owned();
    for (path, label) in [(workspace, "<工作区>"), (project, "<项目>")] {
        if let Some(p) = path {
            out = hide_path(&out, p, label);
        }
    }
    if let Some(h) = home {
        out = hide_path(&out, &h.to_string_lossy(), "~");
    }
    devpulse_core::sanitize::scan_and_redact_text(&out).redacted
}

#[tauri::command]
pub async fn export_preview(
    st: tauri::State<'_, crate::AppState>,
    text: String,
    workspace: Option<String>,
    project: Option<String>,
) -> Result<String, String> {
    if text.len() > MAX_BYTES {
        return Err("导出内容超过 4 MB，请取消勾选命令日志后重试".into());
    }
    let cleaned = tokio::task::spawn_blocking(move || {
        clean(&text, workspace.as_deref(), project.as_deref(), devpulse_runner::env::home_dir().as_deref())
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(st.engine.plugins().sanitize_outbound_share(None, &cleaned).await)
}

fn safe_name(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_control() || r#"\/:*?"<>|"#.contains(c) { '-' } else { c }).take(60).collect();
    let s = s.trim_matches(['.', ' ', '-']);
    if s.is_empty() { "会话".into() } else { s.into() }
}

/// 保存位置只来自系统对话框，界面不能指定路径。取消返回 `None`，成功返回文件名。
#[tauri::command]
pub async fn export_save(app: tauri::AppHandle, name: String, text: String) -> Result<Option<String>, String> {
    if text.len() > MAX_BYTES * 2 {
        return Err("导出内容过大".into());
    }
    tokio::task::spawn_blocking(move || {
        let Some(file) = app.dialog().file().add_filter("Markdown", &["md"]).set_file_name(format!("{}.md", safe_name(&name))).blocking_save_file() else {
            return Ok(None);
        };
        let path = file.into_path().map_err(|_| "请选择本地文件位置".to_string())?;
        std::fs::write(&path, text).map_err(|e| format!("保存失败：{e}"))?;
        Ok(Some(path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_local_paths_and_credentials() {
        let token = format!("ghp_{}", "a1B2".repeat(9));
        let text = format!("cd /Users/me/wt/1/src\n/Users/me/dev/pay\n/Users/me/.zshrc\nTOKEN={token}");
        let out = clean(&text, Some("/Users/me/wt/1"), Some("/Users/me/dev/pay/"), Some(Path::new("/Users/me")));
        assert!(out.starts_with("cd <工作区>/src\n<项目>\n~/.zshrc"), "{out}");
        assert!(!out.contains(&token) && !out.contains("/Users/me"));
    }

    #[test]
    fn hides_windows_paths_in_every_spelling() {
        let out = clean(r#"D:\work\p1\a.rs D:/work/p1/b.rs {"cwd":"D:\\work\\p1"}"#, Some(r"D:\work\p1"), None, None);
        assert_eq!(out, r#"<工作区>\a.rs <工作区>/b.rs {"cwd":"<工作区>"}"#);
        assert_eq!(hide_path("C:\\x", "C:\\", "~"), "C:\\x");
    }

    #[test]
    fn file_name_is_safe() {
        assert_eq!(safe_name("修复 a/b: <c>?"), "修复 a-b- -c");
        assert_eq!(safe_name("../.."), "会话");
    }
}
