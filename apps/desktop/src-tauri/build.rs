use std::process::Command;

fn git_stdout(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn main() {
    println!("cargo:rerun-if-env-changed=MIAOMO_RELEASE_TAG");
    println!("cargo:rerun-if-env-changed=DEVPULSE_RELEASE_TAG");
    for asset in [
        "icons/icon.ico",
        "icons/32x32.png",
        "icons/64x64.png",
        "icons/128x128.png",
        "icons/128x128@2x.png",
        "windows/hooks.nsh",
    ] {
        println!("cargo:rerun-if-changed={asset}");
    }
    if let Some(head_path) = git_stdout(&["rev-parse", "--git-path", "HEAD"]) {
        println!("cargo:rerun-if-changed={head_path}");
    }
    if let Some(head_ref) = git_stdout(&["symbolic-ref", "-q", "HEAD"])
        && let Some(ref_path) = git_stdout(&["rev-parse", "--git-path", &head_ref])
    {
        println!("cargo:rerun-if-changed={ref_path}");
    }

    for path in ["refs/tags", "packed-refs"] {
        if let Some(path) = git_stdout(&["rev-parse", "--git-path", path])
            && std::path::Path::new(&path).exists()
        {
            println!("cargo:rerun-if-changed={path}");
        }
    }

    if let Some(sha) = git_stdout(&["rev-parse", "--short=7", "HEAD"]) {
        println!("cargo:rustc-env=DEVPULSE_BUILD_SHA={sha}");
    }

    let env_tag = std::env::var("MIAOMO_RELEASE_TAG")
        .ok()
        .or_else(|| std::env::var("DEVPULSE_RELEASE_TAG").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let tag = env_tag
        .clone()
        .or_else(|| git_stdout(&["describe", "--tags", "--exact-match"]));
    let version = tag
        .as_deref()
        .map(|t| t.strip_prefix(['v', 'V']).unwrap_or(t))
        .filter(|v| semver::Version::parse(v).is_ok())
        .unwrap_or_else(|| {
            if let Some(ref bad) = env_tag {
                println!(
                    "cargo:warning=DEVPULSE_RELEASE_TAG `{bad}` 不是合法 SemVer 2.0.0，已回退 CARGO_PKG_VERSION"
                );
            }
            env!("CARGO_PKG_VERSION")
        });
    println!("cargo:rustc-env=DEVPULSE_VERSION={version}");
    if let Some(tag) = tag {
        println!("cargo:rustc-env=DEVPULSE_BUILD_TAG={tag}");
    }

    // Windows 目标显式内嵌 PerMonitorV2 高 DPI 与长路径应用清单，保证 125%~200% 多屏缩放清晰锐利。
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        const WINDOWS_DPI_MANIFEST: &str = r#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency>
    <dependentAssembly>
      <assemblyIdentity
        type="win32"
        name="Microsoft.Windows.Common-Controls"
        version="6.0.0.0"
        processorArchitecture="*"
        publicKeyToken="6595b64144ccf1df"
        language="*"
      />
    </dependentAssembly>
  </dependency>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2, PerMonitor</dpiAwareness>
      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
    </windowsSettings>
  </application>
</assembly>"#;
        let win = tauri_build::WindowsAttributes::new().app_manifest(WINDOWS_DPI_MANIFEST);
        tauri_build::try_build(tauri_build::Attributes::new().windows_attributes(win))
            .expect("failed to run tauri-build with Windows PerMonitorV2 DPI manifest");
    } else {
        tauri_build::build();
    }
}
