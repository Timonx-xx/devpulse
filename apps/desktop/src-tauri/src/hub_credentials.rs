//! One OS credential per local team space. Keep the origin inside the protected value.
use devpulse_runner::feishu::secrets::HubSessionSecret;
use keyring::{Entry, Error};
use std::sync::Arc;

#[derive(Default)]
pub struct HubCredentials {
    #[cfg(test)]
    entries: std::sync::Mutex<std::collections::HashMap<String, Arc<Entry>>>,
}

#[cfg(not(test))]
const SERVICE_CURRENT: &str = "dev.miaomo.workbench.hub";
#[cfg(not(test))]
const SERVICE_LEGACY: &str = "dev.devpulse.workbench.hub";
const UNAVAILABLE: &str = "无法访问系统凭据库，请检查权限或解锁凭据库";

impl HubCredentials {
    #[cfg(not(test))]
    fn entry(&self, id: &str) -> Result<Arc<Entry>, String> {
        Entry::new(SERVICE_CURRENT, id)
            .map(Arc::new)
            .map_err(|_| UNAVAILABLE.into())
    }

    #[cfg(not(test))]
    fn legacy_entry(&self, id: &str) -> Result<Arc<Entry>, String> {
        Entry::new(SERVICE_LEGACY, id)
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

    #[cfg(test)]
    fn legacy_entry(&self, id: &str) -> Result<Arc<Entry>, String> {
        self.entry(&format!("legacy:{id}"))
    }

    fn get_password_compat(&self, id: &str) -> Result<Option<String>, String> {
        match self.entry(id)?.get_password() {
            Ok(raw) => Ok(Some(raw)),
            Err(Error::NoEntry) => match self.legacy_entry(id)?.get_password() {
                Ok(raw) => Ok(Some(raw)),
                Err(Error::NoEntry) => Ok(None),
                Err(_) => Err(UNAVAILABLE.into()),
            },
            Err(_) => Err(UNAVAILABLE.into()),
        }
    }

    pub fn read(&self, id: &str) -> Result<Option<HubSessionSecret>, String> {
        match self.get_password_compat(id)? {
            Some(raw) => serde_json::from_str(&raw)
                .map(Some)
                .map_err(|_| "团队凭据格式错误".into()),
            None => Ok(None),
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
        let r1 = self.entry(id)?.delete_credential();
        let r2 = self.legacy_entry(id)?.delete_credential();
        for r in [r1, r2] {
            match r {
                Ok(()) | Err(Error::NoEntry) => {}
                Err(_) => return Err(UNAVAILABLE.into()),
            }
        }
        Ok(())
    }

    /// 读取指定团队空间锁定在 OS Keychain 中的设备副本双密钥（Ed25519 + X25519）。
    #[allow(dead_code)]
    pub fn read_replica_device_key(
        &self,
        team_id: &str,
    ) -> Result<Option<devpulse_core::crypto::StoredDeviceKeyPair>, String> {
        let key = format!("replica_device:{team_id}");
        match self.get_password_compat(&key)? {
            Some(raw) => serde_json::from_str(&raw)
                .map(Some)
                .map_err(|_| "副本设备密钥格式错误".into()),
            None => Ok(None),
        }
    }

    /// 写入指定团队空间的设备副本双密钥至 OS Keychain（严禁落盘明文）。
    #[allow(dead_code)]
    pub fn write_replica_device_key(
        &self,
        team_id: &str,
        stored: &devpulse_core::crypto::StoredDeviceKeyPair,
    ) -> Result<(), String> {
        let key = format!("replica_device:{team_id}");
        let raw = serde_json::to_string(stored).map_err(|_| "副本设备密钥编码失败")?;
        self.entry(&key)?
            .set_password(&raw)
            .map_err(|_| UNAVAILABLE.into())
    }

    /// 读取托管于本机 OS Keychain 的加密 Shamir 恢复分片。
    #[allow(dead_code)]
    pub fn read_custodian_share(
        &self,
        team_id: &str,
    ) -> Result<Option<devpulse_core::replica::WrappedCustodianShare>, String> {
        let key = format!("replica_share:{team_id}");
        match self.get_password_compat(&key)? {
            Some(raw) => serde_json::from_str(&raw)
                .map(Some)
                .map_err(|_| "托管恢复分片格式错误".into()),
            None => Ok(None),
        }
    }

    /// 写入托管于本机 OS Keychain 的加密 Shamir 恢复分片。
    #[allow(dead_code)]
    pub fn write_custodian_share(
        &self,
        team_id: &str,
        share: &devpulse_core::replica::WrappedCustodianShare,
    ) -> Result<(), String> {
        let key = format!("replica_share:{team_id}");
        let raw = serde_json::to_string(share).map_err(|_| "托管恢复分片编码失败")?;
        self.entry(&key)?
            .set_password(&raw)
            .map_err(|_| UNAVAILABLE.into())
    }

    /// 收到管理员签名的离职吊销回执后，擦除 OS Keychain 中的会话令牌、设备副本密钥与托管分片。
    #[allow(dead_code)]
    pub fn crypto_shred_team(&self, space_id: &str, team_id: &str) -> Result<(), String> {
        self.delete(space_id)?;
        self.delete(&format!("replica_device:{team_id}"))?;
        self.delete(&format!("replica_share:{team_id}"))?;
        Ok(())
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
