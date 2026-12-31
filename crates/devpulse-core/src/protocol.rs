//! Wire compatibility is independent of package and release versions.
pub const CURRENT: u32 = 1;
pub const MIN: u32 = 1;
/// 兼容旧版 Hub / 客户端的协议头；新客户端与网关同时发送/识别 `HEADER_MIAOMO`。
pub const HEADER: &str = "x-devpulse-protocol";
pub const HEADER_MIAOMO: &str = "x-miaomo-protocol";

/// 校验请求头中的协议版本（优先读 `X-Miaomo-Protocol`，兼容回退 `X-DevPulse-Protocol`）。
pub fn matches_current_header(miaomo: Option<&str>, legacy: Option<&str>) -> bool {
    let want = CURRENT.to_string();
    miaomo
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| legacy.map(str::trim).filter(|v| !v.is_empty()))
        .is_some_and(|v| v == want)
}

pub fn check(client: u32, min: u32, max: u32) -> Result<(), &'static str> {
    if min == 0 || min > max {
        Err("Hub 协议范围无效，请先升级 Hub")
    } else if client < min {
        Err("桌面协议过旧，请先升级桌面端")
    } else if client > max {
        Err("Hub 协议过旧，请先升级 Hub")
    } else {
        Ok(())
    }
}

#[test]
fn matrix() {
    assert!(check(1, 2, 3).unwrap_err().contains("升级桌面"));
    assert!(check(4, 2, 3).unwrap_err().contains("升级 Hub"));
    for n in 2..=3 { assert!(check(n, 2, 3).is_ok()); }
    assert!(check(1, 0, 0).is_err());
    assert!(check(1, 2, 1).is_err());
    assert!(matches_current_header(Some("1"), None));
    assert!(matches_current_header(None, Some("1")));
    assert!(matches_current_header(Some("1"), Some("1")));
    assert!(!matches_current_header(Some("2"), Some("1")));
    assert!(!matches_current_header(None, None));
}
