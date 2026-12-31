use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

const MAX_KEYS: usize = 16_384;

/// 纯内存滑动窗口限流器：
/// 对客户端 IP 使用进程启动期随机盐做单向 SHA-256 摘要，永不落盘、永不打日志。
pub struct RateLimiter {
    salt: [u8; 32],
    window: Duration,
    max_requests: usize,
    buckets: Mutex<HashMap<[u8; 32], VecDeque<Instant>>>,
}

impl RateLimiter {
    pub fn new(window: Duration, max_requests: usize) -> Self {
        let mut salt = [0u8; 32];
        let _ = getrandom::fill(&mut salt);
        Self {
            salt,
            window,
            max_requests: max_requests.max(1),
            buckets: Mutex::new(HashMap::new()),
        }
    }

    pub fn check(&self, raw_key: &str) -> bool {
        self.check_at(raw_key, Instant::now())
    }

    pub fn check_at(&self, raw_key: &str, now: Instant) -> bool {
        let key = self.hash_key(raw_key);
        let mut map = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= MAX_KEYS {
            map.retain(|_, q| {
                while let Some(&front) = q.front() {
                    if now.saturating_duration_since(front) >= self.window {
                        q.pop_front();
                    } else {
                        break;
                    }
                }
                !q.is_empty()
            });
            if map.len() >= MAX_KEYS {
                map.clear();
            }
        }
        let q = map.entry(key).or_default();
        while let Some(&front) = q.front() {
            if now.saturating_duration_since(front) >= self.window {
                q.pop_front();
            } else {
                break;
            }
        }
        if q.len() >= self.max_requests {
            return false;
        }
        q.push_back(now);
        true
    }

    fn hash_key(&self, raw_key: &str) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(self.salt);
        hasher.update(raw_key.as_bytes());
        hasher.finalize().into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sliding_window_blocks_and_recovers() {
        let rl = RateLimiter::new(Duration::from_secs(60), 2);
        let t0 = Instant::now();
        assert!(rl.check_at("client-a", t0));
        assert!(rl.check_at("client-a", t0 + Duration::from_secs(1)));
        assert!(!rl.check_at("client-a", t0 + Duration::from_secs(2)));
        assert!(rl.check_at("client-b", t0 + Duration::from_secs(2)));
        assert!(rl.check_at("client-a", t0 + Duration::from_secs(61)));
    }
}
