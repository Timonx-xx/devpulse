use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use miaomo_telemetry::store::TelemetryStore;
use miaomo_telemetry::{ServerConfig, build_router};

#[tokio::main]
async fn main() {
    let mut listen = std::env::var("MIAOMO_TELEMETRY_LISTEN")
        .unwrap_or_else(|_| "127.0.0.1:7879".to_string());
    let mut data_dir = std::env::var("MIAOMO_TELEMETRY_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("./telemetry-data"));
    let mut admin_token = std::env::var("MIAOMO_TELEMETRY_ADMIN_TOKEN").unwrap_or_default();
    let mut github_repo = std::env::var("MIAOMO_TELEMETRY_GITHUB_REPO")
        .unwrap_or_else(|_| "Timonx-xx/miaomo".to_string());
    let github_token = std::env::var("MIAOMO_TELEMETRY_GITHUB_TOKEN").ok();

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--listen" => {
                if let Some(v) = args.next() {
                    listen = v;
                }
            }
            "--data" => {
                if let Some(v) = args.next() {
                    data_dir = PathBuf::from(v);
                }
            }
            "--admin-token" => {
                if let Some(v) = args.next() {
                    admin_token = v;
                }
            }
            "--github-repo" => {
                if let Some(v) = args.next() {
                    github_repo = v;
                }
            }
            "--help" | "-h" => {
                println!(
                    "miaomo-telemetry\n\n用法:\n  miaomo-telemetry --listen 127.0.0.1:7879 --data /var/lib/miaomo-telemetry\n\n环境变量:\n  MIAOMO_TELEMETRY_LISTEN       监听地址（默认 127.0.0.1:7879）\n  MIAOMO_TELEMETRY_DATA         SQLite 数据目录（默认 ./telemetry-data）\n  MIAOMO_TELEMETRY_ADMIN_TOKEN  后台管理口令（必填，至少 16 位）\n  MIAOMO_TELEMETRY_GITHUB_REPO  Release 下载统计仓库（默认 Timonx-xx/miaomo，留空关闭）\n  MIAOMO_TELEMETRY_GITHUB_TOKEN 可选 GitHub 只读 Token"
                );
                return;
            }
            other => {
                eprintln!("未知参数：{other}");
                std::process::exit(2);
            }
        }
    }

    let admin_token = admin_token.trim().to_string();
    if admin_token.len() < 16 {
        eprintln!("错误：请通过 MIAOMO_TELEMETRY_ADMIN_TOKEN 或 --admin-token 提供至少 16 位管理员口令");
        std::process::exit(1);
    }

    let db_path = data_dir.join("telemetry.db");
    let store = Arc::new(TelemetryStore::open(&db_path).unwrap_or_else(|e| {
        eprintln!("打开统计数据库失败（{}）：{e}", db_path.display());
        std::process::exit(1);
    }));

    let mut cfg = ServerConfig::new(store, admin_token);
    cfg.github_repo = if github_repo.trim().is_empty() {
        None
    } else {
        Some(github_repo.trim().to_string())
    };
    cfg.github_token = github_token;

    let app = build_router(cfg);
    let addr: SocketAddr = listen.parse().unwrap_or_else(|e| {
        eprintln!("无效监听地址 {listen}：{e}");
        std::process::exit(1);
    });

    let listener = tokio::net::TcpListener::bind(addr).await.unwrap_or_else(|e| {
        eprintln!("绑定 {addr} 失败：{e}");
        std::process::exit(1);
    });

    println!("miaomo-telemetry listening on {addr} (data={})", db_path.display());

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
    .unwrap_or_else(|e| {
        eprintln!("服务异常退出：{e}");
        std::process::exit(1);
    });
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
