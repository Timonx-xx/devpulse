//! `miaomo-plugin` CLI 端到端集成测试：`keygen → init（5 类模板）→ scan → dev → pack → PluginManager 安装与实际执行`。

#![cfg(unix)]

use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

use devpulse_core::Store;
use devpulse_runner::connectors::secrets::InMemoryConnectorKeyring;
use devpulse_runner::mcp_loopback::LoopbackMcpGateway;
use devpulse_runner::plugins::PluginManager;

fn cli_bin() -> &'static str {
    env!("CARGO_BIN_EXE_miaomo-plugin")
}

fn run_cli(args: &[&str], cwd: &Path) -> String {
    let out = Command::new(cli_bin())
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("spawn miaomo-plugin");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        out.status.success(),
        "miaomo-plugin {:?} failed (code {:?}):\nstdout: {}\nstderr: {}",
        args,
        out.status.code(),
        stdout,
        stderr
    );
    stdout
}

#[tokio::test]
async fn cli_keygen_init_scan_pack_and_runtime_install_all_kinds() {
    let tmp = tempfile::tempdir().unwrap();
    let keys_dir = tmp.path().join("keys");

    // 1. 生成作者签名密钥对
    let key_out = run_cli(
        &["keygen", "--out", keys_dir.to_str().unwrap()],
        tmp.path(),
    );
    assert!(key_out.contains("Ed25519"));
    let key_file = keys_dir.join("author.key");
    assert!(key_file.is_file());

    // 2. 扫描仓库自带的钉钉 Webhook 渠道示例目录
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let dingtalk_example = repo_root.join("packages/plugin-sdk/examples/dingtalk-webhook-channel");
    let example_scan = run_cli(&["scan", dingtalk_example.to_str().unwrap()], tmp.path());
    assert!(example_scan.contains("静态安全扫描通过"));

    // 3. 初始化全部 5 种模板类型并逐一 scan + pack --sign
    let kinds = [
        ("sample-channel", "channel"),
        ("sample-mcp", "mcp"),
        ("sample-kb", "kb"),
        ("sample-hook", "hook"),
        ("sample-acp", "acp"),
    ];
    for (slug, kind) in kinds {
        run_cli(&["init", slug, "--kind", kind], tmp.path());
        let dir = tmp.path().join(slug);
        run_cli(&["scan", dir.to_str().unwrap()], tmp.path());
        let mpkg = tmp.path().join(format!("{slug}.mpkg"));
        run_cli(
            &[
                "pack",
                dir.to_str().unwrap(),
                "--sign",
                key_file.to_str().unwrap(),
                "--out",
                mpkg.to_str().unwrap(),
            ],
            tmp.path(),
        );
        assert!(mpkg.is_file(), "missing packed {slug}.mpkg");
    }

    // 4. 对 sh 驱动的 kb 与 hook 模板运行 `miaomo-plugin dev` 自检并接入 PluginManager 实测执行
    let data_dir = tmp.path().join("host-data");
    run_cli(
        &[
            "dev",
            tmp.path().join("sample-kb").to_str().unwrap(),
            "--data-dir",
            data_dir.to_str().unwrap(),
        ],
        tmp.path(),
    );

    let store = Arc::new(Mutex::new(
        Store::open(data_dir.join("devpulse.db")).unwrap(),
    ));
    let keyring = Arc::new(InMemoryConnectorKeyring::new());
    let gw = LoopbackMcpGateway::new_ephemeral();
    let mgr = PluginManager::with_keyring(store, data_dir.clone(), gw, keyring, None);

    // 安装已签名的 sample-kb.mpkg 与 sample-hook.mpkg
    let kb_outcome = mgr
        .install_mpkg_path(&tmp.path().join("sample-kb.mpkg"), true)
        .await
        .unwrap();
    assert!(kb_outcome.record.enabled);

    let synced_count = mgr.sync_plugin_kb("sample-kb", Some("proj-1")).await.unwrap();
    assert_eq!(synced_count, 1);

    let cmds = mgr.list_contributed_commands(Some("proj-1"));
    assert!(cmds.iter().any(|c| c.command_id == "sample-kb.sync"));

    let hook_outcome = mgr
        .install_mpkg_path(&tmp.path().join("sample-hook.mpkg"), true)
        .await
        .unwrap();
    assert!(hook_outcome.record.enabled);

    let blocked = mgr
        .run_gate_hooks("before_commit", Some("proj-1"), tmp.path(), &[], "WIP: temp")
        .await;
    assert_eq!(blocked.len(), 1);
    assert_eq!(blocked[0].level, "block");

    let passed = mgr
        .run_gate_hooks(
            "before_commit",
            Some("proj-1"),
            tmp.path(),
            &[],
            "feat(core): 正式提交",
        )
        .await;
    assert!(passed.is_empty());

    mgr.shutdown_all().await;
}
