//! cargo run -p devpulse-desktop --example check_credentials
//! 仅使用随机账号与合成凭据；Windows Grafana 后端固定使用生产 TargetName，不在这里写入。
#[path = "../src/hub_credentials.rs"]
#[allow(dead_code)]
mod hub_credentials;
use devpulse_runner::feishu::secrets::HubSessionSecret;

fn main() -> Result<(), String> {
    let id = format!("dp-check-{}", devpulse_core::ids::new_id());
    let hub = hub_credentials::HubCredentials::default();
    if hub.read(&id)?.is_some() {
        return Err("测试账号冲突".into());
    }
    let result = (|| {
        for token in ["sample-A", "sample-B"] {
            hub.write(
                &id,
                &HubSessionSecret {
                    hub_url: "https://example.invalid".into(),
                    hub_token: token.into(),
                },
            )?;
            if !hub
                .read(&id)?
                .is_some_and(|v| v.hub_token == token && v.hub_url == "https://example.invalid")
            {
                return Err("Hub 凭据回读失败".to_string());
            }
        }
        Ok(())
    })();
    hub.delete(&id)?;
    if hub.read(&id)?.is_some() {
        return Err("Hub 测试凭据未清除".into());
    }
    result?;
    println!("Hub credential read/write/replace/delete OK");

    #[cfg(target_os = "macos")]
    {
        use devpulse_runner::grafana::secrets::{
            CredentialBackend, GrafanaCredentials, SystemCredentialBackend,
        };
        let backend = SystemCredentialBackend::new("dev.devpulse.check", &id);
        if backend.load()?.is_some() {
            return Err("测试账号冲突".into());
        }
        let result = (|| {
            for token in ["sample-A", "sample-B"] {
                let creds = GrafanaCredentials {
                    url: "https://example.invalid".into(),
                    token: token.into(),
                };
                backend.save(&creds)?;
                if backend.load()?.as_ref() != Some(&creds) {
                    return Err("Grafana 凭据回读失败".to_string());
                }
            }
            Ok(())
        })();
        backend.delete()?;
        if backend.load()?.is_some() {
            return Err("Grafana 测试凭据未清除".into());
        }
        result?;
        println!("Grafana credential read/write/replace/delete OK");
    }
    Ok(())
}
