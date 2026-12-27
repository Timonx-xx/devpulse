//! 轻量级 Git 钩子执行入口（`devpulse-hook`），供 `.githooks/pre-commit` 与 `.githooks/commit-msg` 在 CLI / IDE / Agent 等任意入口调用。
//!
//! 与 DevPulse 桌面端一键提交共用 `devpulse_runner::commit_flow` 同一生成、去重与署名检测逻辑；
//! 任何异常或提醒仅在 stderr 输出并以退出码 0 结束，绝不阻断用户的正常提交。

use std::path::PathBuf;

use devpulse_runner::commit_flow;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first().map(String::as_str) else {
        eprintln!("用法：devpulse-hook <pre-commit|commit-msg> [--repo <路径>] [--file <提交信息文件>]");
        std::process::exit(0);
    };

    let mut repo: Option<PathBuf> = None;
    let mut msg_file: Option<PathBuf> = None;
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--repo" && i + 1 < args.len() {
            repo = Some(PathBuf::from(&args[i + 1]));
            i += 2;
        } else if args[i] == "--file" && i + 1 < args.len() {
            msg_file = Some(PathBuf::from(&args[i + 1]));
            i += 2;
        } else {
            i += 1;
        }
    }

    let target = repo.unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    match cmd {
        "pre-commit" => {
            // 对暂存区中的敏感文件给出醒目提醒（不阻断用户手动 CLI 提交）
            let sensitive = commit_flow::staged_sensitive_files(&target);
            if !sensitive.is_empty() {
                eprintln!(
                    "[devpulse] 警告：暂存区包含疑似敏感文件（{}），请确认不要提交真实密钥或 .env！",
                    sensitive.join("、")
                );
            }

            let report = commit_flow::run_pre_commit_hook(&target);
            if let Some(warning) = report.cross_module_warning {
                eprintln!("[devpulse] 提示：{warning}");
            }
            match report.action.as_str() {
                "written" => {
                    if let Some(p) = report.changelog_path {
                        eprintln!("[devpulse] 已自动生成并暂存变更记录：{p}");
                    }
                }
                "warn" => {
                    if let Some(reason) = report.reason {
                        eprintln!("[devpulse] 警告：{reason}");
                    }
                }
                _ => {}
            }
        }
        "commit-msg" => {
            if let Some(file) = msg_file {
                let rep = commit_flow::run_commit_msg_hook(&target, &file);
                if rep.action == "warn"
                    && let Some(msg) = rep.message
                {
                    eprintln!("[devpulse] 提示：{msg}");
                }
            }
        }
        _ => {
            eprintln!("[devpulse] 警告：未知钩子子命令 `{cmd}`，已忽略（不阻断提交）。");
        }
    }
}
