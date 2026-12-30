//! 从任务页打开项目目录、隔离工作区目录，或在项目根目录打开系统终端。
//! 前端只传任务 ID 与种类，路径一律在本机按任务记录解析，不接受任意路径。

use std::path::{Path, PathBuf};
use std::process::Command;

use devpulse_core::Store;
use devpulse_core::model::WorkspaceMode;
use serde::{Deserialize, Serialize};
use tauri::State;

use crate::{AppState, CmdResult, err, store};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    Project,
    Worktree,
}

/// 任务在本机可打开的位置；目录不存在时为 `None`，前端据此隐藏入口。
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct TaskPlaces {
    pub project: Option<PathBuf>,
    pub worktree: Option<PathBuf>,
    /// 没有绑定项目目录的会话（临时会话、空工作区）自己的目录，只用来打开终端
    pub session: Option<PathBuf>,
}

fn places(store: &Store, task_id: &str) -> CmdResult<TaskPlaces> {
    let task = store.get_task(task_id).map_err(err)?;
    let session = store.current_session(task_id).ok();
    let existing = |p: String| Some(PathBuf::from(p)).filter(|p| p.is_dir());
    let local = session.filter(|s| s.exec_device == store.device_id());
    let project = task
        .project_id
        .as_deref()
        .and_then(|id| store.get_project(id).ok())
        .and_then(|p| p.local_path)
        .and_then(existing);
    let cwd = local.and_then(|s| s.cwd.map(|cwd| (s.workspace_mode, cwd)));
    let (worktree, session) = match cwd {
        Some((WorkspaceMode::Worktree, cwd)) => (existing(cwd), None),
        Some((_, cwd)) if project.is_none() => (None, existing(cwd)),
        _ => (None, None),
    };
    Ok(TaskPlaces { project, worktree, session })
}

fn resolve(store: &Store, task_id: &str, place: Place) -> CmdResult<PathBuf> {
    let p = places(store, task_id)?;
    match place {
        Place::Project => p.project.ok_or_else(|| "这个任务没有绑定本机项目目录，或目录已被移动".into()),
        Place::Worktree => p.worktree.ok_or_else(|| "独立工作区已释放或不在本机，恢复会话后可再打开".into()),
    }
}

fn file_manager(dir: &Path) -> Command {
    let mut cmd = Command::new(if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    });
    cmd.arg(dir);
    cmd
}

/// 依次尝试的终端启动命令。目录通过工作目录传入而不拼进命令行，路径含空格、分号或中文都不受影响。
fn terminals(dir: &Path) -> Vec<Command> {
    #[cfg(target_os = "macos")]
    {
        let mut cmd = Command::new("open");
        cmd.args(["-a", "Terminal"]).arg(dir);
        vec![cmd]
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        let mut wt = Command::new("wt.exe");
        wt.args(["-d", "."]).current_dir(dir);
        // 旧版 Windows 10 没有 Windows Terminal，退回自带的 PowerShell 窗口，再退回命令提示符
        let mut ps = Command::new("powershell.exe");
        ps.args(["-NoExit", "-NoLogo"]).current_dir(dir).creation_flags(CREATE_NEW_CONSOLE);
        let mut cmd = Command::new("cmd.exe");
        cmd.arg("/K").current_dir(dir).creation_flags(CREATE_NEW_CONSOLE);
        vec![wt, ps, cmd]
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        ["x-terminal-emulator", "gnome-terminal", "konsole", "xterm"]
            .into_iter()
            .map(|bin| {
                let mut cmd = Command::new(bin);
                cmd.current_dir(dir);
                cmd
            })
            .collect()
    }
}

/// 启动第一个可用的命令。`open` 会立即返回结果，需要等它退出才知道是否成功。
fn launch(candidates: Vec<Command>) -> CmdResult<()> {
    let mut last = String::from("没有找到可用的终端程序");
    for mut cmd in candidates {
        match cmd.spawn() {
            Ok(mut child) => {
                if cfg!(target_os = "macos") {
                    let status = child.wait().map_err(err)?;
                    if !status.success() {
                        last = format!("系统没能打开（{status}）");
                        continue;
                    }
                } else {
                    std::thread::spawn(move || child.wait());
                }
                return Ok(());
            }
            Err(e) => last = e.to_string(),
        }
    }
    Err(last)
}

#[tauri::command]
pub fn task_places(st: State<'_, AppState>, task_id: String) -> CmdResult<TaskPlaces> {
    places(&store(&st), &task_id)
}

#[tauri::command]
pub async fn task_open_folder(st: State<'_, AppState>, task_id: String, place: Place) -> CmdResult<()> {
    let dir = resolve(&store(&st), &task_id, place)?;
    tauri::async_runtime::spawn_blocking(move || launch(vec![file_manager(&dir)])).await.map_err(err)?
}

/// 在项目根目录打开终端；没有绑定项目的会话使用会话目录。
#[tauri::command]
pub async fn task_open_terminal(st: State<'_, AppState>, task_id: String) -> CmdResult<()> {
    let p = places(&store(&st), &task_id)?;
    let dir = p.project.or(p.worktree).or(p.session).ok_or("这个任务没有可打开的本机目录")?;
    tauri::async_runtime::spawn_blocking(move || launch(terminals(&dir))).await.map_err(err)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use devpulse_core::model::NewTask;

    #[test]
    fn resolves_project_and_worktree_and_hides_missing_dirs() {
        let root = std::env::temp_dir().join(format!("dp open {}", devpulse_core::ids::new_id()));
        let (repo, wt) = (root.join("仓库; a"), root.join("wt"));
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&wt).unwrap();
        let mut s = Store::open_in_memory().unwrap();
        let project = s.add_project("demo", &repo.to_string_lossy(), None).unwrap().project.id;
        let d = s.create_task(&NewTask { project_id: Some(project), ..Default::default() }).unwrap();
        let id = d.task.id;
        assert_eq!(places(&s, &id).unwrap(), TaskPlaces { project: Some(repo.clone()), worktree: None, session: None });
        assert!(resolve(&s, &id, Place::Worktree).is_err());

        s.set_session_workspace_with_mode(&d.sessions[0].id, WorkspaceMode::Worktree, &wt.to_string_lossy(), None, None).unwrap();
        assert_eq!(resolve(&s, &id, Place::Worktree).unwrap(), wt);
        // 工作区被归档释放后入口应消失，而不是打开失败的目录
        std::fs::remove_dir_all(&wt).unwrap();
        assert_eq!(places(&s, &id).unwrap().worktree, None);

        for cmd in terminals(&repo).iter().chain([&file_manager(&repo)]) {
            let in_args = cmd.get_args().any(|a| Path::new(a) == repo);
            assert!(in_args || cmd.get_current_dir() == Some(repo.as_path()), "目录须作为独立参数或工作目录传入");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn launch_falls_back_to_next_candidate_and_reports_failure() {
        assert!(launch(vec![Command::new("dp-no-such-terminal")]).is_err());
        let ok = if cfg!(windows) { "whoami" } else { "true" };
        assert!(launch(vec![Command::new("dp-no-such-terminal"), Command::new(ok)]).is_ok());
    }
}
