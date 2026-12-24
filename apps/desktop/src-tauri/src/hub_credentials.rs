//! One OS credential per local team space. Keep the origin inside the protected value.
use devpulse_runner::feishu::secrets::HubSessionSecret;
use keyring::{Entry, Error};
use std::sync::Arc;

#[derive(Default)]
pub struct HubCredentials {
    #[cfg(test)]
    entries: std::sync::Mutex<std::collections::HashMap<String, Arc<Entry>>>,
}

const UNAVAILABLE: &str = "无法访问系统凭据库，请检查权限或解锁凭据库";

impl HubCredentials {
    #[cfg(not(test))]
    fn entry(&self, id: &str) -> Result<Arc<Entry>, String> {
        Entry::new("dev.devpulse.workbench.hub", id)
            .map(Arc::new)
            .map_err(|_| UNAVAILABLE.into())
    }

    #[cfg(test)]
    fn entry(&self, id: &str) -> Result<Arc<Entry>, String> {
        let mut entries = self.entries.lock().unwrap();
        Ok(entries
            .entry(id.into())
            .or_insert_with(|| {
                Arc::new(Entry::new_with_credential(Box::new(
                    keyring::mock::MockCredential::default(),
                )))
            })
            .clone())
    }

    pub fn read(&self, id: &str) -> Result<Option<HubSessionSecret>, String> {
        match self.entry(id)?.get_password() {
            Ok(raw) => serde_json::from_str(&raw)
                .map(Some)
                .map_err(|_| "团队凭据格式错误".into()),
            Err(Error::NoEntry) => Ok(None),
            Err(_) => Err(UNAVAILABLE.into()),
        }
    }

    pub fn write(&self, id: &str, session: &HubSessionSecret) -> Result<(), String> {
        let raw = serde_json::to_string(session).map_err(|_| "团队凭据编码失败")?;
        self.entry(id)?
            .set_password(&raw)
            .map_err(|_| UNAVAILABLE.into())
    }

    pub fn import(&self, id: &str, session: &HubSessionSecret) -> Result<(), String> {
        // A retry after interrupted cleanup must never replace a newer login.
        if self.read(id)?.is_some() {
            return Ok(());
        }
        self.write(id, session)?;
        if self.read(id)?.is_some_and(|saved| {
            saved.hub_url == session.hub_url && saved.hub_token == session.hub_token
        }) {
            Ok(())
        } else {
            Err("团队凭据迁移校验失败".into())
        }
    }

    pub fn delete(&self, id: &str) -> Result<(), String> {
        match self.entry(id)?.delete_credential() {
            Ok(()) | Err(Error::NoEntry) => Ok(()),
            Err(_) => Err(UNAVAILABLE.into()),
        }
    }

    #[cfg(test)]
    pub fn fail_next(&self, id: &str) {
        self.entry(id)
            .unwrap()
            .get_credential()
            .downcast_ref::<keyring::mock::MockCredential>()
            .unwrap()
            .set_error(Error::Invalid("test".into(), "private".into()));
    }
}
