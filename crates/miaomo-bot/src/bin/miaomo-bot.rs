#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    match miaomo_bot::run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("错误：{e}");
            std::process::ExitCode::FAILURE
        }
    }
}
