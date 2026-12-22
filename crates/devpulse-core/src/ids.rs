//! ID 与时间戳。
//!
//! - 所有实体 ID 使用 UUIDv7（时间有序、跨设备无需协调即可全局唯一），便于多设备离线创建后合并。
//! - 所有业务时间字段统一为应用层生成的 `i64` 毫秒 Unix 时间戳。

use std::time::{SystemTime, UNIX_EPOCH};

/// 生成新的实体 ID（UUIDv7，小写连字符格式）。
pub fn new_id() -> String {
    uuid::Uuid::now_v7().to_string()
}

/// 当前毫秒 Unix 时间戳。
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_time_ordered() {
        let a = new_id();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let b = new_id();
        assert_ne!(a, b);
        assert!(a < b, "UUIDv7 应按创建时间字典序递增");
    }
}
