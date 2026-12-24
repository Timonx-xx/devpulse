//! Wire compatibility is independent of package and release versions.
pub const CURRENT: u32 = 1;
pub const MIN: u32 = 1;
pub const HEADER: &str = "x-devpulse-protocol";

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
}
