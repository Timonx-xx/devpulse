// Windows 发布版不弹控制台窗口
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // 支持 `.githooks/pre-commit` 与 `.githooks/commit-msg` 在未单独安装 `devpulse-hook` 时直接复用桌面端二进制执行钩子逻辑
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--git-hook") {
        let sub = args.get(1).map(String::as_str);
        let mut repo: Option<std::path::PathBuf> = None;
        let mut msg_file: Option<std::path::PathBuf> = None;
        let mut i = 2;
        while i < args.len() {
            if args[i] == "--repo" && i + 1 < args.len() {
                repo = Some(std::path::PathBuf::from(&args[i + 1]));
                i += 2;
            } else if args[i] == "--file" && i + 1 < args.len() {
                msg_file = Some(std::path::PathBuf::from(&args[i + 1]));
                i += 2;
            } else {
                i += 1;
            }
        }
        let target = repo.unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")));
        match sub {
            Some("pre-commit") => {
                let sensitive = devpulse_runner::commit_flow::staged_sensitive_files(&target);
                if !sensitive.is_empty() {
                    eprintln!(
                        "[devpulse] 警告：暂存区包含疑似敏感文件（{}），请确认不要提交真实密钥或 .env！",
                        sensitive.join("、")
                    );
                }
                let rep = devpulse_runner::commit_flow::run_pre_commit_hook(&target);
                if let Some(warning) = rep.cross_module_warning {
                    eprintln!("[devpulse] 提示：{warning}");
                }
                if rep.action == "written"
                    && let Some(p) = rep.changelog_path
                {
                    eprintln!("[devpulse] 已自动生成并暂存变更记录：{p}");
                } else if rep.action == "warn"
                    && let Some(r) = rep.reason
                {
                    eprintln!("[devpulse] 警告：{r}");
                }
            }
            Some("commit-msg") => {
                if let Some(file) = msg_file {
                    let rep = devpulse_runner::commit_flow::run_commit_msg_hook(&target, &file);
                    if rep.action == "warn"
                        && let Some(msg) = rep.message
                    {
                        eprintln!("[devpulse] 提示：{msg}");
                    }
                }
            }
            _ => {}
        }
        return;
    }
    devpulse_desktop_lib::run()
}
