//! 端到端集成测试：真实 `devpulse-hook` 二进制 + `.githooks/pre-commit` + 一键提交双轨协同。

use std::path::{Path, PathBuf};

use devpulse_runner::{commit_flow, git, hooks, knowledge};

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

fn init_demo_repo() -> TempDir {
    let d = TempDir::new("dp-e2e-commit");
    let p = d.path();
    git::run(p, &["init", "-q", "-b", "main"]).unwrap();
    git::run(p, &["config", "user.email", "dev@example.com"]).unwrap();
    git::run(p, &["config", "user.name", "Dev"]).unwrap();
    std::fs::create_dir_all(p.join("apps/web/src")).unwrap();
    std::fs::create_dir_all(p.join("services/api/src")).unwrap();
    std::fs::write(p.join("apps/web/package.json"), "{}").unwrap();
    std::fs::write(p.join("apps/web/src/index.ts"), "export const v = 1;\n").unwrap();
    std::fs::write(p.join("services/api/go.mod"), "module api\n").unwrap();
    std::fs::write(p.join("services/api/src/server.go"), "package main\n").unwrap();
    git::run(p, &["add", "."]).unwrap();
    git::run(p, &["commit", "-qm", "feat: initial"]).unwrap();
    d
}

#[test]
fn real_hook_binary_chains_user_hook_generates_changelog_and_deduplicates_with_one_click() {
    let repo = init_demo_repo();
    let p = repo.path();
    let hook_bin = PathBuf::from(env!("CARGO_BIN_EXE_devpulse-hook"));
    assert!(hook_bin.is_file(), "devpulse-hook binary should exist: {}", hook_bin.display());

    // 1. 预先放一个用户自己的 .git/hooks/pre-commit，安装 DevPulse 钩子后应被链式调用
    let user_git_hook = p.join(".git/hooks/pre-commit");
    std::fs::write(
        &user_git_hook,
        "#!/usr/bin/env sh\necho git-hooks-ran >> .user-chain.log\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&user_git_hook).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&user_git_hook, perms).unwrap();
    }

    let st = hooks::install_pre_commit_hook(p, Some(&hook_bin), false).unwrap();
    assert!(st.installed && st.enabled && st.chained_user_hook);

    // 2. 轨道 A（外部 CLI 提交）：修改 web 端代码并 git commit -> 自动补骨架 + 生成 .ai/changes/web/YYYY-MM.md 随同一次提交入库
    std::fs::write(p.join("apps/web/src/index.ts"), "export const v = 2;\n").unwrap();
    git::run(p, &["add", "apps/web/src/index.ts"]).unwrap();
    git::run(p, &["commit", "-m", "feat(web): bump version"]).unwrap();

    assert!(
        std::fs::read_to_string(p.join(".user-chain.log"))
            .unwrap()
            .contains("git-hooks-ran"),
        "原 .git/hooks/pre-commit 必须被链式调用"
    );

    let files_in_cli_commit = git::run(p, &["show", "--name-only", "--format=", "HEAD"]).unwrap();
    let changelog_file = files_in_cli_commit
        .lines()
        .find(|l| l.starts_with(".ai/changes/web/") && l.ends_with(".md"))
        .expect("CLI 提交应自动生成按端变更记录并随同一次提交入库")
        .to_string();
    assert!(files_in_cli_commit.lines().any(|l| l == ".ai/AGENT_RULES.md"), "无知识库目录时应自动创建骨架");

    // 知识库索引立即可见该新记录
    let kb_list = knowledge::list(p);
    assert!(kb_list.iter().any(|e| e.path == changelog_file));

    // 3. 轨道 B（一键提交）：与已安装的 pre-commit 钩子并存，绝不重复写入两条记录
    let before_entries = std::fs::read_to_string(p.join(&changelog_file))
        .unwrap()
        .matches("<!-- devpulse-change-fp:")
        .count();
    assert_eq!(before_entries, 1);

    std::fs::write(p.join("apps/web/src/index.ts"), "export const v = 3;\n").unwrap();
    std::fs::write(p.join(".env"), "SECRET_TOKEN=top_secret\n").unwrap();

    let res = commit_flow::execute_commit(
        p,
        "演示项目",
        None,
        commit_flow::ExecuteCommitReq {
            message: "feat(web): 支持一键提交去重验证".into(),
            selected_paths: vec!["apps/web/src/index.ts".into(), ".env".into()],
            generate_changelog: true,
            allow_sensitive: false,
            task_title: Some("一键提交去重验证".into()),
            append_co_author: true,
            co_author_trailer: None,
        },
    )
    .unwrap();
    assert_eq!(res.changelog_path.as_deref(), Some(changelog_file.as_str()));
    assert_eq!(res.excluded_sensitive, vec![".env".to_string()]);

    let after_entries = std::fs::read_to_string(p.join(&changelog_file))
        .unwrap()
        .matches("<!-- devpulse-change-fp:")
        .count();
    assert_eq!(
        after_entries, 2,
        "一键提交 + 已安装 pre-commit 钩子只应新增 1 条记录，绝不可重复生成"
    );

    // 4. 琐碎提交（纯空白改动）通过 CLI 提交时，钩子自动跳过，不增加记录
    std::fs::write(p.join("apps/web/src/index.ts"), "export const v = 3;   \n\n").unwrap();
    git::run(p, &["add", "apps/web/src/index.ts"]).unwrap();
    git::run(p, &["commit", "-m", "style(web): whitespace"]).unwrap();
    let after_trivial = std::fs::read_to_string(p.join(&changelog_file))
        .unwrap()
        .matches("<!-- devpulse-change-fp:")
        .count();
    assert_eq!(after_trivial, 2, "纯空白改动必须被钩子自动跳过");

    // 5. 若用户原有钩子返回非零，仍正常阻断提交
    std::fs::write(&user_git_hook, "#!/usr/bin/env sh\nexit 1\n").unwrap();
    std::fs::write(p.join("apps/web/src/index.ts"), "export const v = 4;\n").unwrap();
    git::run(p, &["add", "apps/web/src/index.ts"]).unwrap();
    assert!(
        git::run(p, &["commit", "-m", "feat(web): blocked by user hook"]).is_err(),
        "用户原有钩子失败必须保留其非零退出码"
    );
}

#[cfg(unix)]
#[test]
fn bash_handles_exe_suffix_desktop_fallback_and_spaced_unicode_paths() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;
    let dir = TempDir::new("DevPulse Git 测试");
    let p = dir.path();
    git::run(p, &["init", "-q"]).unwrap();
    hooks::install_pre_commit_hook(p, None, false).unwrap();
    let hook = p.join(".githooks/pre-commit");
    for (name, expected) in [
        ("devpulse-hook", "pre-commit"),
        ("DevPulse Desktop", "--git-hook pre-commit"),
    ] {
        let bin = p.join(format!("{name}.exe"));
        std::fs::write(&bin, "#!/bin/sh\nprintf '%s\\n' \"$@\" > invoked.txt\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let result = Command::new("bash")
            .arg("--posix")
            .arg(&hook)
            .current_dir(p)
            .env("DEVPULSE_HOOK_BIN", p.join(name))
            .output()
            .unwrap();
        assert!(result.status.success());
        let args = std::fs::read_to_string(p.join("invoked.txt")).unwrap();
        let mut expected_args: Vec<&str> = expected.split_whitespace().collect();
        expected_args.extend(["--repo", p.to_str().unwrap()]);
        assert_eq!(args.lines().collect::<Vec<_>>(), expected_args);
    }
}

#[test]
fn real_hook_binary_warns_on_cross_module_single_commit_without_blocking() {
    use std::process::Command;

    let repo = init_demo_repo();
    let p = repo.path();
    let hook_bin = PathBuf::from(env!("CARGO_BIN_EXE_devpulse-hook"));
    hooks::install_pre_commit_hook(p, Some(&hook_bin), false).unwrap();

    std::fs::write(p.join("apps/web/src/index.ts"), "export const v = 9;\n").unwrap();
    std::fs::write(p.join("services/api/src/server.go"), "package main\nfunc ping() {}\n").unwrap();
    git::run(p, &["add", "apps/web/src/index.ts", "services/api/src/server.go"]).unwrap();

    let out = Command::new("git")
        .args(["commit", "-m", "feat(web,api): 跨模块联调"])
        .current_dir(p)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "单提交跨模块只提示不阻断，stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("[devpulse] 提示："), "应输出跨模块提示: {stderr}");
    assert!(stderr.contains("跨 2 个模块"), "应注明跨越模块数: {stderr}");
}
