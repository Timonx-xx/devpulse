fn main() {
    println!("cargo:rerun-if-env-changed=MIAOMO_RELEASE_TAG");
    // 只有正式发布构建带版本号；本地构建显示 dev，且不会自动升级
    let version = std::env::var("MIAOMO_RELEASE_TAG")
        .ok()
        .map(|t| t.trim().trim_start_matches(['v', 'V']).to_owned())
        .filter(|v| v.starts_with(|c: char| c.is_ascii_digit()) && !v.contains(char::is_whitespace))
        .unwrap_or_else(|| "dev".into());
    println!("cargo:rustc-env=MIAOMO_BOT_VERSION={version}");
}
