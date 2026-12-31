//! 双轨 Git `pre-commit` 钩子安装、卸载与状态查询（`.githooks` + `core.hooksPath`）。
//!
//! 关键保证：
//! - **绝不覆盖用户已有钩子**：
//!   - 若仓库原有自定义 `core.hooksPath`（如 `.husky`），记录到本机 `git config --local devpulse.hookPrevPath`，
//!     在 `.githooks/pre-commit` 中先链式调用原 `pre-commit`，并为原目录内其他钩子生成透传包装脚本；
//!   - 若 `.git/hooks/` 下已有可执行钩子，同样链式调用并透传其他钩子；
//!   - 若 `.githooks/pre-commit` 已有非 DevPulse 托管脚本，无损迁移为 `.githooks/pre-commit.user` 并链式调用，卸载时原样还原。
//! - **跨平台兼容**：钩子脚本严格使用 POSIX `sh` 与 LF 换行符，兼容 macOS / Linux / Windows Git Bash。
//! - **生成失败不阻断提交**：仅原有用户钩子失败会阻断提交；DevPulse 变更记录生成失败仅在 stderr 报警并返回 0。

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::git;

pub const MANAGED_MARKER: &str = "# DEVPULSE_MANAGED_PRE_COMMIT_V1";
pub const MANAGED_COMMIT_MSG_MARKER: &str = "# DEVPULSE_MANAGED_COMMIT_MSG_V1";
pub const CHAIN_WRAPPER_MARKER: &str = "# DEVPULSE_CHAIN_WRAPPER_V1";
pub const CFG_ENABLED: &str = "devpulse.hookEnabled";
pub const CFG_PREV_PATH: &str = "devpulse.hookPrevPath";
pub const CFG_BIN: &str = "devpulse.hookBin";

const ORIGINAL: &str = "devpulse.hookOriginalPath";
const HOOKS_DIR_REL: &str = ".githooks";

#[derive(Debug, Clone, Serialize)]
pub struct HookStatus {
    pub installed: bool,
    pub enabled: bool,
    pub hooks_path: Option<String>,
    pub prev_hooks_path: Option<String>,
    pub chained_user_hook: bool,
    pub chained_targets: Vec<String>,
    pub binary_path: Option<String>,
    pub enforced_by_team: bool,
    pub can_disable: bool,
    pub message: String,
}

fn git_config_local_get(repo: &Path, key: &str) -> Option<String> {
    git::run(repo, &["config", "--local", "--get", key])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn git_config_local_set(repo: &Path, key: &str, val: &str) -> Result<(), String> {
    git::run(repo, &["config", "--local", key, val])
        .map(|_| ())
        .map_err(|e| format!("写入本地 git 配置 {key} 失败：{e}"))
}

fn git_config_local_unset(repo: &Path, key: &str) {
    let _ = git::run(repo, &["config", "--local", "--unset-all", key]);
}

fn git_common_hooks_dir(repo: &Path) -> Option<PathBuf> {
    let raw = git::run(repo, &["rev-parse", "--git-common-dir"]).ok()?;
    let p = PathBuf::from(raw.trim());
    let abs = if p.is_absolute() { p } else { repo.join(p) };
    Some(abs.join("hooks"))
}

fn resolve_rel_or_abs(repo: &Path, raw: &str) -> PathBuf {
    let p = PathBuf::from(raw);
    if p.is_absolute() { p } else { repo.join(p) }
}

fn is_active_hook_file(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if name.is_empty()
        || name.starts_with('.')
        || name.ends_with(".sample")
        || name.ends_with(".user")
        || name.ends_with(".bak")
    {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path) {
            return (meta.permissions().mode() & 0o111) != 0;
        }
    }
    true
}

fn set_executable(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path)
            .map_err(|e| format!("读取钩子文件权限失败：{e}"))?
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms)
            .map_err(|e| format!("设置钩子可执行权限失败：{e}"))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

/// 查找最适合钩子调用的可执行文件：优先同目录 `devpulse-hook(.exe)`，其次 PATH 中 `devpulse-hook`，
/// 最后回退到传入的桌面端可执行文件（配合 `--git-hook pre-commit`）。
pub fn resolve_hook_binary(binary_hint: Option<&Path>) -> Option<String> {
    let hook_names: &[&str] = if cfg!(windows) {
        &["miaomo-hook.exe", "miaomo-hook", "devpulse-hook.exe", "devpulse-hook"]
    } else {
        &["miaomo-hook", "devpulse-hook"]
    };

    if let Some(hint) = binary_hint {
        if let Some(parent) = hint.parent() {
            for name in hook_names {
                let sibling = parent.join(name);
                if sibling.is_file() {
                    return Some(to_posix_path(&sibling));
                }
            }
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        for name in hook_names {
            let sibling = parent.join(name);
            if sibling.is_file() {
                return Some(to_posix_path(&sibling));
            }
        }
    }
    if let Some(found) = crate::env::find_tool("miaomo-hook").or_else(|| crate::env::find_tool("devpulse-hook")) {
        return Some(to_posix_path(&found));
    }
    if let Some(hint) = binary_hint
        && hint.is_file()
    {
        return Some(to_posix_path(hint));
    }
    if let Ok(exe) = std::env::current_exe()
        && exe.is_file()
    {
        return Some(to_posix_path(&exe));
    }
    None
}

fn to_posix_path(p: &Path) -> String {
    let raw = p.to_string_lossy().replace('\\', "/");
    raw.strip_prefix("//?/").unwrap_or(&raw).to_string()
}

fn render_pre_commit_script() -> String {
    format!(
        "#!/usr/bin/env sh\n\
{MANAGED_MARKER}\n\
# 由 DevPulse 自动安装：链式调用原有钩子并在任意提交入口自动生成按端变更记录。\n\
# 兼容 macOS / Linux / Windows Git Bash（纯 POSIX sh + LF）。\n\
\n\
REPO_ROOT=\"$(git rev-parse --show-toplevel 2>/dev/null || pwd)\"\n\
GIT_COMMON_DIR=\"$(git rev-parse --git-common-dir 2>/dev/null || echo \".git\")\"\n\
case \"$GIT_COMMON_DIR\" in\n\
  /*|[A-Za-z]:/*|[A-Za-z]:\\\\*) ;;\n\
  *) GIT_COMMON_DIR=\"$REPO_ROOT/$GIT_COMMON_DIR\" ;;\n\
esac\n\
\n\
run_chained_hook() {{\n\
  _hook=\"$1\"\n\
  shift\n\
  if [ -f \"$_hook\" ]; then\n\
    if [ -x \"$_hook\" ]; then\n\
      \"$_hook\" \"$@\"\n\
      _rc=$?\n\
    else\n\
      sh \"$_hook\" \"$@\"\n\
      _rc=$?\n\
    fi\n\
    if [ \"$_rc\" -ne 0 ]; then\n\
      exit \"$_rc\"\n\
    fi\n\
  fi\n\
}}\n\
\n\
# 1. 链式调用用户原有 pre-commit 钩子（保留原退出码，绝不覆盖）\n\
if [ -f \"$REPO_ROOT/.githooks/pre-commit.user\" ]; then\n\
  run_chained_hook \"$REPO_ROOT/.githooks/pre-commit.user\" \"$@\"\n\
fi\n\
\n\
PREV_HOOKS_PATH=\"$(git config --local --get {CFG_PREV_PATH} 2>/dev/null || true)\"\n\
if [ -n \"$PREV_HOOKS_PATH\" ] && [ \"$PREV_HOOKS_PATH\" != \".githooks\" ]; then\n\
  case \"$PREV_HOOKS_PATH\" in\n\
    /*|[A-Za-z]:/*|[A-Za-z]:\\\\*) _prev_dir=\"$PREV_HOOKS_PATH\" ;;\n\
    *) _prev_dir=\"$REPO_ROOT/$PREV_HOOKS_PATH\" ;;\n\
  esac\n\
  run_chained_hook \"$_prev_dir/pre-commit\" \"$@\"\n\
elif [ -f \"$GIT_COMMON_DIR/hooks/pre-commit\" ]; then\n\
  run_chained_hook \"$GIT_COMMON_DIR/hooks/pre-commit\" \"$@\"\n\
fi\n\
\n\
# 2. Miaomo（兼容 DevPulse）双轨自动变更记录（与一键提交共用逻辑；失败只报警、绝不阻断提交）\n\
if [ \"${{MIAOMO_CHANGELOG_WRITTEN:-${{DEVPULSE_CHANGELOG_WRITTEN:-}}}}\" = \"1\" ] || [ \"${{MIAOMO_ONE_CLICK_COMMIT:-${{DEVPULSE_ONE_CLICK_COMMIT:-}}}}\" = \"1\" ]; then\n\
  exit 0\n\
fi\n\
\n\
HOOK_ENABLED=\"$(git config --local --get {CFG_ENABLED} 2>/dev/null || echo \"true\")\"\n\
if [ \"$HOOK_ENABLED\" = \"false\" ]; then\n\
  exit 0\n\
fi\n\
\n\
HOOK_BIN=\"${{MIAOMO_HOOK_BIN:-${{DEVPULSE_HOOK_BIN:-}}}}\"\n\
if [ -z \"$HOOK_BIN\" ]; then\n\
  HOOK_BIN=\"$(git config --local --get {CFG_BIN} 2>/dev/null || true)\"\n\
fi\n\
if [ -n \"$HOOK_BIN\" ] && [ ! -f \"$HOOK_BIN\" ] && [ -f \"${{HOOK_BIN}}.exe\" ]; then\n\
  HOOK_BIN=\"${{HOOK_BIN}}.exe\"\n\
fi\n\
if [ -z \"$HOOK_BIN\" ] || [ ! -f \"$HOOK_BIN\" ]; then\n\
  if command -v miaomo-hook >/dev/null 2>&1; then\n\
    HOOK_BIN=\"$(command -v miaomo-hook)\"\n\
  elif command -v miaomo-hook.exe >/dev/null 2>&1; then\n\
    HOOK_BIN=\"$(command -v miaomo-hook.exe)\"\n\
  elif command -v devpulse-hook >/dev/null 2>&1; then\n\
    HOOK_BIN=\"$(command -v devpulse-hook)\"\n\
  elif command -v devpulse-hook.exe >/dev/null 2>&1; then\n\
    HOOK_BIN=\"$(command -v devpulse-hook.exe)\"\n\
  else\n\
    HOOK_BIN=\"\"\n\
  fi\n\
fi\n\
\n\
if [ -z \"$HOOK_BIN\" ]; then\n\
  echo \"[miaomo] 警告：未找到 miaomo-hook / devpulse-hook 可执行文件，已跳过自动变更记录生成（不阻断提交）。\" >&2\n\
  exit 0\n\
fi\n\
\n\
_base=\"$(basename \"$HOOK_BIN\")\"\n\
case \"$_base\" in\n\
  miaomo-hook|miaomo-hook.exe|devpulse-hook|devpulse-hook.exe)\n\
    \"$HOOK_BIN\" pre-commit --repo \"$REPO_ROOT\" || echo \"[miaomo] 警告：变更记录生成失败，已跳过（不阻断提交）。\" >&2\n\
    ;;\n\
  *)\n\
    \"$HOOK_BIN\" --git-hook pre-commit --repo \"$REPO_ROOT\" || echo \"[miaomo] 警告：变更记录生成失败，已跳过（不阻断提交）。\" >&2\n\
    ;;\n\
esac\n\
exit 0\n"
    )
}

fn render_commit_msg_script() -> String {
    format!(
        "#!/usr/bin/env sh\n\
{MANAGED_COMMIT_MSG_MARKER}\n\
# 由 DevPulse 自动安装：链式调用原有 commit-msg 钩子，并检测提交信息是否缺少 Agent 署名（只提醒、不阻断）。\n\
# 兼容 macOS / Linux / Windows Git Bash（纯 POSIX sh + LF）。\n\
\n\
MSG_FILE=\"$1\"\n\
REPO_ROOT=\"$(git rev-parse --show-toplevel 2>/dev/null || pwd)\"\n\
GIT_COMMON_DIR=\"$(git rev-parse --git-common-dir 2>/dev/null || echo \".git\")\"\n\
case \"$GIT_COMMON_DIR\" in\n\
  /*|[A-Za-z]:/*|[A-Za-z]:\\\\*) ;;\n\
  *) GIT_COMMON_DIR=\"$REPO_ROOT/$GIT_COMMON_DIR\" ;;\n\
esac\n\
\n\
run_chained_hook() {{\n\
  _hook=\"$1\"\n\
  shift\n\
  if [ -f \"$_hook\" ]; then\n\
    if [ -x \"$_hook\" ]; then\n\
      \"$_hook\" \"$@\"\n\
      _rc=$?\n\
    else\n\
      sh \"$_hook\" \"$@\"\n\
      _rc=$?\n\
    fi\n\
    if [ \"$_rc\" -ne 0 ]; then\n\
      exit \"$_rc\"\n\
    fi\n\
  fi\n\
}}\n\
\n\
# 1. 链式调用用户原有 commit-msg 钩子（保留原退出码，绝不覆盖）\n\
if [ -f \"$REPO_ROOT/.githooks/commit-msg.user\" ]; then\n\
  run_chained_hook \"$REPO_ROOT/.githooks/commit-msg.user\" \"$@\"\n\
fi\n\
\n\
PREV_HOOKS_PATH=\"$(git config --local --get {CFG_PREV_PATH} 2>/dev/null || true)\"\n\
if [ -n \"$PREV_HOOKS_PATH\" ] && [ \"$PREV_HOOKS_PATH\" != \".githooks\" ]; then\n\
  case \"$PREV_HOOKS_PATH\" in\n\
    /*|[A-Za-z]:/*|[A-Za-z]:\\\\*) _prev_dir=\"$PREV_HOOKS_PATH\" ;;\n\
    *) _prev_dir=\"$REPO_ROOT/$PREV_HOOKS_PATH\" ;;\n\
  esac\n\
  run_chained_hook \"$_prev_dir/commit-msg\" \"$@\"\n\
elif [ -f \"$GIT_COMMON_DIR/hooks/commit-msg\" ]; then\n\
  run_chained_hook \"$GIT_COMMON_DIR/hooks/commit-msg\" \"$@\"\n\
fi\n\
\n\
# 2. Miaomo（兼容 DevPulse）缺署名检测（仅提醒、绝不阻断提交）\n\
HOOK_ENABLED=\"$(git config --local --get {CFG_ENABLED} 2>/dev/null || echo \"true\")\"\n\
if [ \"$HOOK_ENABLED\" = \"false\" ] || [ -z \"$MSG_FILE\" ] || [ ! -f \"$MSG_FILE\" ]; then\n\
  exit 0\n\
fi\n\
\n\
HOOK_BIN=\"${{MIAOMO_HOOK_BIN:-${{DEVPULSE_HOOK_BIN:-}}}}\"\n\
if [ -z \"$HOOK_BIN\" ]; then\n\
  HOOK_BIN=\"$(git config --local --get {CFG_BIN} 2>/dev/null || true)\"\n\
fi\n\
if [ -n \"$HOOK_BIN\" ] && [ ! -f \"$HOOK_BIN\" ] && [ -f \"${{HOOK_BIN}}.exe\" ]; then\n\
  HOOK_BIN=\"${{HOOK_BIN}}.exe\"\n\
fi\n\
if [ -z \"$HOOK_BIN\" ] || [ ! -f \"$HOOK_BIN\" ]; then\n\
  if command -v miaomo-hook >/dev/null 2>&1; then\n\
    HOOK_BIN=\"$(command -v miaomo-hook)\"\n\
  elif command -v miaomo-hook.exe >/dev/null 2>&1; then\n\
    HOOK_BIN=\"$(command -v miaomo-hook.exe)\"\n\
  elif command -v devpulse-hook >/dev/null 2>&1; then\n\
    HOOK_BIN=\"$(command -v devpulse-hook)\"\n\
  elif command -v devpulse-hook.exe >/dev/null 2>&1; then\n\
    HOOK_BIN=\"$(command -v devpulse-hook.exe)\"\n\
  else\n\
    HOOK_BIN=\"\"\n\
  fi\n\
fi\n\
\n\
if [ -n \"$HOOK_BIN\" ]; then\n\
  _base=\"$(basename \"$HOOK_BIN\")\"\n\
  case \"$_base\" in\n\
    miaomo-hook|miaomo-hook.exe|devpulse-hook|devpulse-hook.exe)\n\
      \"$HOOK_BIN\" commit-msg --repo \"$REPO_ROOT\" --file \"$MSG_FILE\" || true\n\
      ;;\n\
    *)\n\
      \"$HOOK_BIN\" --git-hook commit-msg --repo \"$REPO_ROOT\" --file \"$MSG_FILE\" || true\n\
      ;;\n\
  esac\n\
else\n\
  # 无二进制兜底：轻量 POSIX 检测，同样仅提醒不阻断\n\
  _first=\"$(grep -v '^[[:space:]]*#' \"$MSG_FILE\" | head -n 1 | tr '[:upper:]' '[:lower:]')\"\n\
  case \"$_first\" in\n\
    \"\"|\"merge \"*|\"revert \"*|\"fixup!\"*|\"squash!\"*|\"amend!\"*)\n\
      exit 0\n\
      ;;\n\
  esac\n\
  if ! grep -v '^[[:space:]]*#' \"$MSG_FILE\" | grep -iqE '^[[:space:]]*Co-authored-by:[[:space:]]*[^<>]+<[^<>[:space:]]+@[^<>[:space:]]+>[[:space:]]*$'; then\n\
    echo \"[devpulse] 提示：本次提交信息未检测到 Agent 署名（Co-authored-by）。如由 AI Agent 协助完成，建议在末尾追加 Co-authored-by 尾行（仅提醒，不阻断提交）。\" >&2\n\
  fi\n\
fi\n\
exit 0\n"
    )
}

fn render_passthrough_wrapper(hook_name: &str) -> String {
    format!(
        "#!/usr/bin/env sh\n\
{CHAIN_WRAPPER_MARKER}\n\
# 透传调用原钩子目录中的 {hook_name}，确保启用 .githooks 不丢失已有钩子。\n\
\n\
REPO_ROOT=\"$(git rev-parse --show-toplevel 2>/dev/null || pwd)\"\n\
GIT_COMMON_DIR=\"$(git rev-parse --git-common-dir 2>/dev/null || echo \".git\")\"\n\
case \"$GIT_COMMON_DIR\" in\n\
  /*|[A-Za-z]:/*|[A-Za-z]:\\\\*) ;;\n\
  *) GIT_COMMON_DIR=\"$REPO_ROOT/$GIT_COMMON_DIR\" ;;\n\
esac\n\
\n\
PREV_HOOKS_PATH=\"$(git config --local --get {CFG_PREV_PATH} 2>/dev/null || true)\"\n\
if [ -n \"$PREV_HOOKS_PATH\" ] && [ \"$PREV_HOOKS_PATH\" != \".githooks\" ]; then\n\
  case \"$PREV_HOOKS_PATH\" in\n\
    /*|[A-Za-z]:/*|[A-Za-z]:\\\\*) _target=\"$PREV_HOOKS_PATH/{hook_name}\" ;;\n\
    *) _target=\"$REPO_ROOT/$PREV_HOOKS_PATH/{hook_name}\" ;;\n\
  esac\n\
else\n\
  _target=\"$GIT_COMMON_DIR/hooks/{hook_name}\"\n\
fi\n\
\n\
if [ -f \"$_target\" ]; then\n\
  if [ -x \"$_target\" ]; then\n\
    exec \"$_target\" \"$@\"\n\
  else\n\
    exec sh \"$_target\" \"$@\"\n\
  fi\n\
fi\n\
exit 0\n"
    )
}

fn collect_chained_targets(root: &Path, prev_hooks_path: Option<&str>) -> Vec<String> {
    let mut targets = Vec::new();
    for hook in ["pre-commit", "commit-msg"] {
        if root.join(HOOKS_DIR_REL).join(format!("{hook}.user")).is_file() {
            targets.push(format!(".githooks/{hook}.user"));
        }
        if let Some(prev) = prev_hooks_path.filter(|p| *p != HOOKS_DIR_REL) {
            let dir = resolve_rel_or_abs(root, prev);
            if dir.join(hook).is_file() {
                targets.push(format!("{prev}/{hook}"));
            }
        } else if let Some(git_hooks) = git_common_hooks_dir(root)
            && is_active_hook_file(&git_hooks.join(hook))
        {
            targets.push(format!(".git/hooks/{hook}"));
        }
    }
    targets
}

/// 检查仓库当前的 DevPulse `pre-commit` 钩子安装与启用状态。
pub fn inspect_hook(repo: &Path, enforced_by_team: bool) -> Result<HookStatus, String> {
    if !git::is_repo(repo) {
        return Err("目标目录不是有效的 Git 仓库".into());
    }
    let root = git::toplevel(repo).unwrap_or_else(|_| repo.to_path_buf());
    let hooks_path = git_config_local_get(&root, "core.hooksPath");
    let prev_hooks_path = git_config_local_get(&root, CFG_PREV_PATH);
    let enabled_cfg = git_config_local_get(&root, CFG_ENABLED);
    let binary_path = git_config_local_get(&root, CFG_BIN);

    let pre_commit = root.join(HOOKS_DIR_REL).join("pre-commit");
    let is_managed = pre_commit.is_file()
        && std::fs::read_to_string(&pre_commit)
            .map(|c| c.contains(MANAGED_MARKER))
            .unwrap_or(false);
    let path_points_githooks = hooks_path
        .as_deref()
        .map(|s| s.trim_matches('/') == HOOKS_DIR_REL)
        .unwrap_or(false);
    let installed = is_managed && path_points_githooks;
    let enabled = installed && !enabled_cfg.as_deref().is_some_and(|v| v.eq_ignore_ascii_case("false"));
    let chained_targets = collect_chained_targets(&root, prev_hooks_path.as_deref());
    let chained_user_hook = !chained_targets.is_empty();

    let message = if installed && enabled {
        if chained_user_hook {
            format!("已启用（已链式保留原有钩子：{}）", chained_targets.join("、"))
        } else {
            "已启用（.githooks/pre-commit 已生效）".into()
        }
    } else if installed {
        "已安装但当前已暂停".into()
    } else if enforced_by_team {
        "团队管理员已强制要求开启，请点击一键安装".into()
    } else {
        "未安装".into()
    };

    Ok(HookStatus {
        installed,
        enabled,
        hooks_path,
        prev_hooks_path,
        chained_user_hook,
        chained_targets,
        binary_path,
        enforced_by_team,
        can_disable: !enforced_by_team,
        message,
    })
}

/// 一键安装（或升级/启用）DevPulse `pre-commit` 钩子：
/// - 不覆盖已有 `.githooks/pre-commit`（迁移为 `.githooks/pre-commit.user` 链式调用）；
/// - 保留原 `core.hooksPath` 与 `.git/hooks/*` 并为其余已有钩子生成透传包装；
/// - 写入 LF 换行的 POSIX sh 脚本，兼容 macOS / Linux / Windows Git Bash。
pub fn install_pre_commit_hook(
    repo: &Path,
    binary_hint: Option<&Path>,
    enforced_by_team: bool,
) -> Result<HookStatus, String> {
    if !git::is_repo(repo) {
        return Err("目标目录不是有效的 Git 仓库".into());
    }
    let root = git::toplevel(repo).unwrap_or_else(|_| repo.to_path_buf());
    let current_hooks_path = git_config_local_get(&root, "core.hooksPath");
    let mut prev_hooks_path = git_config_local_get(&root, CFG_PREV_PATH);

    let hooks_dir = root.join(HOOKS_DIR_REL);
    std::fs::create_dir_all(&hooks_dir).map_err(|e| format!("创建 .githooks 目录失败：{e}"))?;
    // ./、尾斜线、绝对路径或 Windows 盘符都可能指向托管目录，不能链到自身。
    let same_dir = |p: &str| {
        let target = resolve_rel_or_abs(&root, p);
        target.canonicalize().is_ok_and(|path| Some(path) == hooks_dir.canonicalize().ok())
    };
    if prev_hooks_path.as_deref().is_some_and(same_dir) {
        git_config_local_set(&root, ORIGINAL, prev_hooks_path.as_deref().unwrap())?;
        git_config_local_unset(&root, CFG_PREV_PATH);
        prev_hooks_path = None;
    }
    if let Some(cur) = &current_hooks_path
        && prev_hooks_path.is_none()
        && git_config_local_get(&root, ORIGINAL).is_none()
    {
        if same_dir(cur) {
            git_config_local_set(&root, ORIGINAL, cur)?;
        } else {
            git_config_local_set(&root, CFG_PREV_PATH, cur)?;
            prev_hooks_path = Some(cur.clone());
        }
    }

    // 保护已有非托管 .githooks/pre-commit
    let pre_commit = hooks_dir.join("pre-commit");
    if pre_commit.is_file() {
        let existing = std::fs::read_to_string(&pre_commit).unwrap_or_default();
        if !existing.contains(MANAGED_MARKER) {
            let user_backup = hooks_dir.join("pre-commit.user");
            if user_backup.exists() {
                return Err(
                    ".githooks/pre-commit 与 .githooks/pre-commit.user 同时存在非托管脚本，请手动合并后再安装"
                        .into(),
                );
            }
            std::fs::rename(&pre_commit, &user_backup)
                .map_err(|e| format!("保留原有 .githooks/pre-commit 失败：{e}"))?;
        }
    }

    // 保护已有非托管 .githooks/commit-msg（旧版 DevPulse 透传包装可直接无损升级）
    let commit_msg = hooks_dir.join("commit-msg");
    if commit_msg.is_file() {
        let existing = std::fs::read_to_string(&commit_msg).unwrap_or_default();
        if !existing.contains(MANAGED_COMMIT_MSG_MARKER) && !existing.contains(CHAIN_WRAPPER_MARKER) {
            let user_backup = hooks_dir.join("commit-msg.user");
            if user_backup.exists() {
                return Err(
                    ".githooks/commit-msg 与 .githooks/commit-msg.user 同时存在非托管脚本，请手动合并后再安装"
                        .into(),
                );
            }
            std::fs::rename(&commit_msg, &user_backup)
                .map_err(|e| format!("保留原有 .githooks/commit-msg 失败：{e}"))?;
        }
    }

    // 为原钩子目录中除 pre-commit / commit-msg 外的其他活跃钩子创建透传包装，避免切换 core.hooksPath 后失灵
    let source_dir = match prev_hooks_path.as_deref().filter(|p| p.trim_matches('/') != HOOKS_DIR_REL) {
        Some(prev) => Some(resolve_rel_or_abs(&root, prev)),
        None => git_common_hooks_dir(&root),
    };
    if let Some(src_dir) = source_dir
        && src_dir.is_dir()
        && let Ok(rd) = std::fs::read_dir(&src_dir)
    {
        for entry in rd.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name == "pre-commit" || name == "commit-msg" || !is_active_hook_file(&path) {
                continue;
            }
            let dest = hooks_dir.join(name);
            if !dest.exists() {
                let wrapper = render_passthrough_wrapper(name);
                std::fs::write(&dest, wrapper.as_bytes())
                    .map_err(|e| format!("写入透传钩子 {name} 失败：{e}"))?;
                let _ = set_executable(&dest);
            }
        }
    }

    // 写入 DevPulse 托管的 .githooks/pre-commit 与 .githooks/commit-msg（强制 LF）
    let script = render_pre_commit_script();
    std::fs::write(&pre_commit, script.as_bytes())
        .map_err(|e| format!("写入 .githooks/pre-commit 失败：{e}"))?;
    set_executable(&pre_commit)?;

    let commit_msg_script = render_commit_msg_script();
    std::fs::write(&commit_msg, commit_msg_script.as_bytes())
        .map_err(|e| format!("写入 .githooks/commit-msg 失败：{e}"))?;
    set_executable(&commit_msg)?;

    git_config_local_set(&root, "core.hooksPath", HOOKS_DIR_REL)?;
    git_config_local_set(&root, CFG_ENABLED, "true")?;
    if let Some(bin) = resolve_hook_binary(binary_hint) {
        git_config_local_set(&root, CFG_BIN, &bin)?;
    }

    inspect_hook(&root, enforced_by_team)
}

/// 关闭并无损卸载 DevPulse `pre-commit` 钩子：
/// - 团队强制开启时拒绝关闭；
/// - 还原原 `core.hooksPath` 与 `.githooks/pre-commit.user`，清理透传包装，绝不破坏用户原有钩子。
pub fn uninstall_pre_commit_hook(repo: &Path, enforced_by_team: bool) -> Result<HookStatus, String> {
    if enforced_by_team {
        return Err("团队管理员已强制开启提交记录钩子，成员不可关闭".into());
    }
    if !git::is_repo(repo) {
        return Err("目标目录不是有效的 Git 仓库".into());
    }
    let root = git::toplevel(repo).unwrap_or_else(|_| repo.to_path_buf());
    let hooks_dir = root.join(HOOKS_DIR_REL);
    let pre_commit = hooks_dir.join("pre-commit");
    let user_backup = hooks_dir.join("pre-commit.user");

    if pre_commit.is_file() {
        let content = std::fs::read_to_string(&pre_commit).unwrap_or_default();
        if content.contains(MANAGED_MARKER) {
            let _ = std::fs::remove_file(&pre_commit);
            if user_backup.is_file() {
                std::fs::rename(&user_backup, &pre_commit)
                    .map_err(|e| format!("还原原有 .githooks/pre-commit 失败：{e}"))?;
            }
        }
    }

    let commit_msg = hooks_dir.join("commit-msg");
    let commit_msg_backup = hooks_dir.join("commit-msg.user");
    if commit_msg.is_file() {
        let content = std::fs::read_to_string(&commit_msg).unwrap_or_default();
        if content.contains(MANAGED_COMMIT_MSG_MARKER) {
            let _ = std::fs::remove_file(&commit_msg);
            if commit_msg_backup.is_file() {
                std::fs::rename(&commit_msg_backup, &commit_msg)
                    .map_err(|e| format!("还原原有 .githooks/commit-msg 失败：{e}"))?;
            }
        }
    }

    // 清理 DevPulse 创建的透传包装脚本
    if hooks_dir.is_dir()
        && let Ok(rd) = std::fs::read_dir(&hooks_dir)
    {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_file()
                && let Ok(c) = std::fs::read_to_string(&p)
                && c.contains(CHAIN_WRAPPER_MARKER)
            {
                let _ = std::fs::remove_file(&p);
            }
        }
        // 目录已空则一并清理
        if std::fs::read_dir(&hooks_dir)
            .map(|mut it| it.next().is_none())
            .unwrap_or(false)
        {
            let _ = std::fs::remove_dir(&hooks_dir);
        }
    }

    let prev = git_config_local_get(&root, ORIGINAL).or_else(|| git_config_local_get(&root, CFG_PREV_PATH));
    let cur = git_config_local_get(&root, "core.hooksPath");
    if cur.as_deref().map(|s| s.trim_matches('/')) == Some(HOOKS_DIR_REL) {
        if let Some(ref p) = prev {
            git_config_local_set(&root, "core.hooksPath", p)?;
        } else {
            git_config_local_unset(&root, "core.hooksPath");
        }
    }
    git_config_local_unset(&root, CFG_PREV_PATH);
    git_config_local_unset(&root, ORIGINAL);
    git_config_local_set(&root, CFG_ENABLED, "false")?;

    inspect_hook(&root, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(prefix: &str) -> Self {
            let p = std::env::temp_dir().join(format!("{prefix}-{}", devpulse_core::ids::new_id()));
            std::fs::create_dir_all(&p).unwrap();
            Self(p.canonicalize().unwrap())
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn init_repo() -> TempDir {
        let d = TempDir::new("dp-hooks");
        let p = d.path();
        git::run(p, &["init", "-q", "-b", "main"]).unwrap();
        git::run(p, &["config", "user.email", "t@example.com"]).unwrap();
        git::run(p, &["config", "user.name", "t"]).unwrap();
        std::fs::write(p.join("a.txt"), "hello\n").unwrap();
        git::run(p, &["add", "."]).unwrap();
        git::run(p, &["commit", "-qm", "init"]).unwrap();
        d
    }

    #[test]
    fn equivalent_hooks_paths_never_chain_to_self_and_restore_after_reinstall() {
        let repo = init_repo();
        let p = repo.path();
        for path in [".githooks", "./.githooks/", &to_posix_path(&p.join(".githooks"))] {
            git_config_local_set(p, "core.hooksPath", path).unwrap();
            for _ in 0..2 {
                assert!(install_pre_commit_hook(p, None, false).unwrap().prev_hooks_path.is_none());
            }
            uninstall_pre_commit_hook(p, false).unwrap();
            assert_eq!(git_config_local_get(p, "core.hooksPath").as_deref(), Some(path));
        }
    }

    #[test]
    fn install_preserves_existing_githooks_and_chains_and_restores_on_uninstall() {
        let repo = init_repo();
        let p = repo.path();

        // 预先存在用户自定义的 .githooks/pre-commit
        std::fs::create_dir_all(p.join(".githooks")).unwrap();
        let user_script = "#!/usr/bin/env sh\necho user-hook-ran >> user-hook.log\n";
        std::fs::write(p.join(".githooks/pre-commit"), user_script).unwrap();
        set_executable(&p.join(".githooks/pre-commit")).unwrap();

        let st = install_pre_commit_hook(p, None, false).unwrap();
        assert!(st.installed && st.enabled && st.chained_user_hook);
        assert!(st.chained_targets.contains(&".githooks/pre-commit.user".to_string()));
        assert_eq!(
            std::fs::read_to_string(p.join(".githooks/pre-commit.user")).unwrap(),
            user_script
        );
        // 确认脚本严格 LF 无 CRLF，兼容 Windows Git Bash
        let managed = std::fs::read_to_string(p.join(".githooks/pre-commit")).unwrap();
        assert!(!managed.contains("\r\n"), "hook script must use LF for Git Bash");
        assert!(managed.contains(MANAGED_MARKER));

        // 触发一次真实 git commit（使用不存在的 hookBin 验证：1. 原用户钩子被链式调用；2. DevPulse 找不到 bin 只报警不阻断提交）
        git_config_local_set(p, CFG_BIN, "/nonexistent/devpulse-hook-missing").unwrap();
        std::fs::write(p.join("a.txt"), "hello world\n").unwrap();
        git::run(p, &["add", "a.txt"]).unwrap();
        git::run(p, &["commit", "-m", "feat: test chain"]).unwrap();
        assert!(
            std::fs::read_to_string(p.join("user-hook.log"))
                .unwrap()
                .contains("user-hook-ran"),
            "原有用户钩子必须被链式调用"
        );

        // 团队强制开启时拒绝关闭
        assert!(uninstall_pre_commit_hook(p, true).is_err());

        // 卸载后无损还原原 .githooks/pre-commit
        let after = uninstall_pre_commit_hook(p, false).unwrap();
        assert!(!after.installed && !after.enabled);
        assert!(!p.join(".githooks/pre-commit.user").exists());
        assert_eq!(
            std::fs::read_to_string(p.join(".githooks/pre-commit")).unwrap(),
            user_script
        );
    }

    #[test]
    fn install_chains_previous_custom_hooks_path_and_other_hooks() {
        let repo = init_repo();
        let p = repo.path();

        // 模拟仓库原有 .husky 作为 core.hooksPath，并带有 pre-commit 和 commit-msg
        std::fs::create_dir_all(p.join(".husky")).unwrap();
        std::fs::write(p.join(".husky/pre-commit"), "#!/usr/bin/env sh\necho husky-pre >> husky.log\n").unwrap();
        std::fs::write(p.join(".husky/commit-msg"), "#!/usr/bin/env sh\necho husky-msg >> husky.log\n").unwrap();
        set_executable(&p.join(".husky/pre-commit")).unwrap();
        set_executable(&p.join(".husky/commit-msg")).unwrap();
        git::run(p, &["config", "--local", "core.hooksPath", ".husky"]).unwrap();

        let st = install_pre_commit_hook(p, None, false).unwrap();
        assert!(st.installed && st.chained_user_hook);
        assert_eq!(st.prev_hooks_path.as_deref(), Some(".husky"));
        assert!(p.join(".githooks/commit-msg").is_file(), "原目录其他钩子应生成透传包装");

        // 执行提交验证 .husky/pre-commit 与 .husky/commit-msg 均被链式执行
        git_config_local_set(p, CFG_BIN, "/nonexistent/devpulse-hook-missing").unwrap();
        std::fs::write(p.join("a.txt"), "v2\n").unwrap();
        git::run(p, &["add", "a.txt"]).unwrap();
        git::run(p, &["commit", "-m", "feat: verify husky chain"]).unwrap();
        let log = std::fs::read_to_string(p.join("husky.log")).unwrap();
        assert!(log.contains("husky-pre") && log.contains("husky-msg"), "log={log}");

        // 卸载后还原 core.hooksPath = .husky 且清理透传包装
        let off = uninstall_pre_commit_hook(p, false).unwrap();
        assert!(!off.installed);
        assert_eq!(off.hooks_path.as_deref(), Some(".husky"));
        assert!(!p.join(".githooks").exists());
    }

    #[test]
    fn commit_msg_hook_preserves_user_hook_and_warns_without_blocking_when_missing_coauthor() {
        let repo = init_repo();
        let p = repo.path();

        // 预先存在用户自定义的 .githooks/commit-msg
        std::fs::create_dir_all(p.join(".githooks")).unwrap();
        let user_cm = "#!/usr/bin/env sh\necho user-cm-ran >> user-cm.log\n";
        std::fs::write(p.join(".githooks/commit-msg"), user_cm).unwrap();
        set_executable(&p.join(".githooks/commit-msg")).unwrap();

        let st = install_pre_commit_hook(p, None, false).unwrap();
        assert!(st.installed && st.enabled);
        assert!(st.chained_targets.contains(&".githooks/commit-msg.user".to_string()));
        let managed_cm = std::fs::read_to_string(p.join(".githooks/commit-msg")).unwrap();
        assert!(!managed_cm.contains("\r\n"));
        assert!(managed_cm.contains(MANAGED_COMMIT_MSG_MARKER));

        // 缺失二进制时走 POSIX 兜底：无署名仅提醒不阻断，且链式调用原有 commit-msg
        git_config_local_set(p, CFG_BIN, "/nonexistent/devpulse-hook-missing").unwrap();
        std::fs::write(p.join("a.txt"), "cm-test\n").unwrap();
        git::run(p, &["add", "a.txt"]).unwrap();
        let out = std::process::Command::new("git")
            .args(["commit", "-m", "feat: missing coauthor"])
            .current_dir(p)
            .output()
            .unwrap();
        assert!(out.status.success(), "缺署名只提醒不阻断提交");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("Co-authored-by"), "stderr={stderr}");
        assert!(stderr.contains("不阻断"), "stderr={stderr}");
        assert!(std::fs::read_to_string(p.join("user-cm.log")).unwrap().contains("user-cm-ran"));

        // 卸载后无损还原用户原 .githooks/commit-msg
        uninstall_pre_commit_hook(p, false).unwrap();
        assert!(!p.join(".githooks/commit-msg.user").exists());
        assert_eq!(std::fs::read_to_string(p.join(".githooks/commit-msg")).unwrap(), user_cm);
    }
}
