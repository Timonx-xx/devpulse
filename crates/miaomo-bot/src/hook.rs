//! Claude Code / Codex 消息钩子：会话开始、提交提示词和准备结束时自动带入主人发来的新消息。
//! 只在安装时指定的目录内生效；由喵陌启动的会话（`MIAOMO_RUN=1`）不触发，避免自己叫醒自己。
use super::{Profile, Result, arg, has_flag};
use serde_json::{Value, json};
use std::{
    env,
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

const EVENTS: [&str; 3] = ["SessionStart", "UserPromptSubmit", "Stop"];
const TIMEOUT: Duration = Duration::from_secs(8);

fn home() -> Result<PathBuf> {
    env::var_os("HOME").or_else(|| env::var_os("USERPROFILE")).map(PathBuf::from).ok_or_else(|| "未找到用户目录".into())
}

fn config_path(client: &str) -> Result<PathBuf> {
    let at = |key: &str, dir: &str| -> Result<PathBuf> {
        match env::var_os(key).filter(|v| !v.is_empty()) {
            Some(v) => Ok(PathBuf::from(v)),
            None => Ok(home()?.join(dir)),
        }
    };
    match client {
        "claude" => Ok(at("CLAUDE_CONFIG_DIR", ".claude")?.join("settings.json")),
        "codex" => Ok(at("CODEX_HOME", ".codex")?.join("hooks.json")),
        _ => Err("用法：miaomo-bot hook claude|codex [--install | --uninstall] [--dir 目录]".into()),
    }
}

fn quote(s: &str) -> String {
    if cfg!(windows) { format!("\"{}\"", s.replace('"', "")) } else { format!("'{}'", s.replace('\'', r"'\''")) }
}

fn ours(command: &str, client: &str, dir: Option<&str>) -> bool {
    command.contains("-bot") && command.contains(&format!(" hook {client} ")) && dir.is_none_or(|d| command.contains(&format!("--dir {}", quote(d))))
}

/// 移除本工具写入的条目；其他工具的钩子原样保留。
fn strip(root: &mut Value, client: &str, dir: Option<&str>) -> bool {
    let mut changed = false;
    let Some(hooks) = root.get_mut("hooks").and_then(Value::as_object_mut) else { return false };
    for groups in hooks.values_mut().filter_map(Value::as_array_mut) {
        groups.retain_mut(|g| {
            let Some(list) = g.get_mut("hooks").and_then(Value::as_array_mut) else { return true };
            let before = list.len();
            list.retain(|h| !h["command"].as_str().is_some_and(|c| ours(c, client, dir)));
            changed |= list.len() != before;
            before == list.len() || !list.is_empty()
        });
    }
    if changed {
        hooks.retain(|_, v| v.as_array().is_none_or(|a| !a.is_empty()));
        if hooks.is_empty() {
            root.as_object_mut().map(|o| o.remove("hooks"));
        }
    }
    changed
}

fn edit(path: &Path, client: &str, dir: Option<&str>, command: Option<&str>) -> Result<bool> {
    // 配置常被软链到 dotfiles 仓库：写回真实文件，不替换链接
    let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let old = match std::fs::read_to_string(&real) {
        Ok(s) => Some(s),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("读取 {} 失败：{e}", path.display()).into()),
    };
    let mut root: Value = match old.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => serde_json::from_str(s).map_err(|e| format!("{} 不是有效的 JSON，未做改动：{e}", path.display()))?,
        None => json!({}),
    };
    if !root.is_object() || root.get("hooks").is_some_and(|h| !h.is_object()) {
        return Err(format!("{} 结构无法识别，未做改动", path.display()).into());
    }
    let mut changed = strip(&mut root, client, dir);
    if let Some(command) = command {
        for event in EVENTS {
            let slot = &mut root["hooks"][event];
            if slot.is_null() {
                *slot = json!([]);
            }
            slot.as_array_mut()
                .ok_or_else(|| format!("{} 的 {event} 结构无法识别，未做改动", path.display()))?
                .push(json!({"hooks": [{"type": "command", "command": command, "timeout": 15}]}));
        }
        changed = true;
    }
    if !changed {
        return Ok(false);
    }
    let parent = real.parent().ok_or("配置路径无效")?;
    std::fs::create_dir_all(parent)?;
    if let Some(old) = &old {
        super::write_private_file(&real.with_extension("json.miaomo-bak"), old.as_bytes())?;
    }
    let tmp = parent.join(format!(".miaomo-hook-{}", devpulse_core::ids::new_id()));
    let write = || -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(serde_json::to_string_pretty(&root)?.as_bytes())?;
        f.write_all(b"\n")?;
        f.sync_all()?;
        if let Ok(m) = std::fs::metadata(&real) {
            std::fs::set_permissions(&tmp, m.permissions())?;
        }
        std::fs::rename(&tmp, &real)
    };
    write().inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })?;
    Ok(true)
}

/// 处理安装与卸载；返回 `false` 表示这是一次钩子触发。
pub fn manage(client: &str) -> Result<bool> {
    let path = config_path(client)?;
    let dir = arg("--dir").map(|d| std::fs::canonicalize(&d).map_err(|e| format!("目录 {d} 无效：{e}"))).transpose()?;
    if has_flag("--uninstall") {
        let dir = dir.map(|d| d.to_string_lossy().into_owned());
        let removed = edit(&path, client, dir.as_deref(), None)?;
        println!("{}", json!({"removed": removed, "config": path}));
        return Ok(true);
    }
    if !has_flag("--install") {
        return Ok(false);
    }
    let dir = dir.map_or_else(|| env::current_dir().and_then(std::fs::canonicalize), Ok)?;
    let dir = dir.to_string_lossy().into_owned();
    let exe = env::current_exe()?;
    let mut command = format!("{} hook {client} --dir {}", quote(&exe.to_string_lossy()), quote(&dir));
    for key in ["--profile", "--store", "--as"] {
        if let Some(v) = arg(key) {
            command.push_str(&format!(" {key} {}", quote(&v)));
        }
    }
    edit(&path, client, Some(&dir), Some(&command))?;
    let note = if client == "codex" {
        "Codex 首次使用可能要求确认信任，请在 Codex 里输入 /hooks 查看；已打开的会话需重新启动"
    } else {
        "已打开的 Claude Code 会话需重新启动后生效"
    };
    println!("{}", json!({"installed": true, "config": path, "dir": dir, "events": EVENTS, "note": note}));
    Ok(true)
}

fn inside(cwd: &str, dir: &str) -> bool {
    let real = |p: &str| std::fs::canonicalize(p).unwrap_or_else(|_| PathBuf::from(p));
    real(cwd).starts_with(real(dir))
}

/// 触发条件：不在喵陌自己的会话里、目录匹配、没有在上一次拦截后继续。
fn wanted(input: &Value, dir: &str) -> Option<&'static str> {
    let event = EVENTS.into_iter().find(|e| input["hook_event_name"] == *e)?;
    (input["stop_hook_active"] != true && input["cwd"].as_str().is_some_and(|c| inside(c, dir))).then_some(event)
}

fn message(item: &Value) -> Option<String> {
    let body = if item["body"].is_object() { &item["body"] } else { item };
    let text = body["text"].as_str().or_else(|| body["prompt"].as_str()).map(str::trim).filter(|t| !t.is_empty())?;
    let turn = item["turn_id"].as_str().or_else(|| item["turn"].as_str());
    Some(match turn {
        Some(t) => format!("{text}\n（处理完后运行：miaomo-bot emit --turn {t} --kind completed --text '结果摘要'）"),
        None => text.to_string(),
    })
}

fn output(event: &str, messages: &[String]) -> Value {
    let text = format!("主人通过喵陌发来 {} 条新消息，请处理：\n\n{}", messages.len(), messages.join("\n\n"));
    if event == "Stop" {
        json!({"decision": "block", "reason": text})
    } else {
        json!({"hookSpecificOutput": {"hookEventName": event, "additionalContext": text}})
    }
}

/// 读取触发输入；不需要处理时返回 `None`，此时不碰凭据也不联网。
pub fn trigger() -> Option<&'static str> {
    if env::var_os("MIAOMO_RUN").is_some() {
        return None;
    }
    let mut raw = String::new();
    std::io::stdin().take(4 * 1024 * 1024).read_to_string(&mut raw).ok()?;
    wanted(&serde_json::from_str(&raw).ok()?, &arg("--dir")?)
}

/// 取信并输出；先输出再确认，确认失败时租约到期后会重新投递。任何网络错误都不影响会话。
pub async fn deliver(p: &mut Profile, event: &str) {
    let Ok(Ok(Value::Array(items))) = tokio::time::timeout(TIMEOUT, async { p.pull(0, false, true).await.map_err(|e| e.to_string()) }).await else {
        return;
    };
    let (mut seqs, mut skipped, mut messages) = (Vec::new(), Vec::new(), Vec::new());
    for item in &items {
        let Some(seq) = item["cmd_seq"].as_i64() else { continue };
        match message(item) {
            Some(m) => {
                seqs.push(seq);
                messages.push(m);
            }
            None => skipped.push(seq),
        }
    }
    if !skipped.is_empty() {
        // 取消、状态类通知没有正文：放回，留给 pull 处理
        let _ = tokio::time::timeout(TIMEOUT, p.nack_seqs(&skipped)).await;
    }
    if messages.is_empty() {
        return;
    }
    let mut out = std::io::stdout();
    if writeln!(out, "{}", output(event, &messages)).and_then(|()| out.flush()).is_ok() {
        let _ = tokio::time::timeout(TIMEOUT, p.ack_seqs(&seqs, "handled", Some("hook"))).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_merges_with_existing_hooks_and_uninstall_restores_them() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("settings.json");
        let before = json!({"model": "opus", "hooks": {"Stop": [{"matcher": "", "hooks": [{"type": "command", "command": "other-tool hook claude --x"}]}]}});
        std::fs::write(&path, before.to_string()).unwrap();
        let cmd = |d: &str| format!("'/usr/local/bin/miaomo-bot' hook claude --dir {}", quote(d));
        for _ in 0..2 {
            edit(&path, "claude", Some("/a b"), Some(&cmd("/a b"))).unwrap();
        }
        edit(&path, "claude", Some("/c"), Some(&cmd("/c"))).unwrap();
        let read = || serde_json::from_str::<Value>(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let v = read();
        assert_eq!(v["hooks"]["Stop"].as_array().unwrap().len(), 3, "重复安装不叠加，不同目录并存");
        assert_eq!(v["hooks"]["SessionStart"].as_array().unwrap().len(), 2);
        assert!(path.with_extension("json.miaomo-bak").is_file());
        assert!(edit(&path, "claude", Some("/c"), None).unwrap());
        assert_eq!(read()["hooks"]["Stop"].as_array().unwrap().len(), 2);
        assert!(edit(&path, "claude", None, None).unwrap());
        assert_eq!(read(), before);
        assert!(!edit(&path, "claude", None, None).unwrap());

        std::fs::write(&path, "{ // 注释\n}").unwrap();
        assert!(edit(&path, "claude", Some("/a"), Some(&cmd("/a"))).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ // 注释\n}");
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_config_keeps_its_link() {
        let tmp = tempfile::tempdir().unwrap();
        let (real, link) = (tmp.path().join("real.json"), tmp.path().join("hooks.json"));
        std::fs::write(&real, "{}").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        edit(&link, "codex", Some("/a"), Some("miaomo-bot hook codex --dir '/a'")).unwrap();
        assert!(link.is_symlink() && std::fs::read_to_string(&real).unwrap().contains("UserPromptSubmit"));
    }

    #[test]
    fn fires_only_in_scope_and_never_loops_on_stop() {
        let tmp = tempfile::tempdir().unwrap();
        let sub = tmp.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        let dir = tmp.path().to_string_lossy();
        let ev = |name: &str, cwd: &str, active: bool| json!({"hook_event_name": name, "cwd": cwd, "stop_hook_active": active});
        assert_eq!(wanted(&ev("Stop", &sub.to_string_lossy(), false), &dir), Some("Stop"));
        assert_eq!(wanted(&ev("Stop", &dir, true), &dir), None);
        assert_eq!(wanted(&ev("SessionStart", "/", false), &dir), None);
        assert_eq!(wanted(&ev("PreToolUse", &dir, false), &dir), None);

        let m = message(&json!({"cmd_seq": 1, "turn_id": "t1", "body": {"text": "看下报错"}})).unwrap();
        assert!(m.starts_with("看下报错") && m.contains("--turn t1"));
        assert!(message(&json!({"kind": "cancel", "body": {}})).is_none());
        assert_eq!(output("Stop", std::slice::from_ref(&m))["decision"], "block");
        assert_eq!(output("SessionStart", &[m])["hookSpecificOutput"]["hookEventName"], "SessionStart");
    }
}
