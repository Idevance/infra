use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

const DEFAULT_MAX_ENTRIES: usize = 100_000;

type EpochCacheMap = HashMap<String, (Instant, Option<i64>)>;

/// In-memory short-TTL cache for user `perm_epoch` values.
///
/// Keys are lossless user ID strings (`claims.sub`), avoiding any integer parse
/// collision (such as `nanoid` IDs collapsing onto key `0`).
#[derive(Clone)]
pub struct PermEpochCache {
    inner: Arc<RwLock<EpochCacheMap>>,
    ttl: Duration,
    max_entries: usize,
}

impl PermEpochCache {
    pub fn new(ttl: Duration) -> Self {
        Self::with_capacity(ttl, DEFAULT_MAX_ENTRIES)
    }

    pub fn with_capacity(ttl: Duration, max_entries: usize) -> Self {
        Self {
            inner: Arc::new(RwLock::new(HashMap::new())),
            ttl,
            max_entries: max_entries.max(1),
        }
    }

    pub fn get(&self, user_id: &str) -> (Option<i64>, bool) {
        if let Ok(map) = self.inner.read() {
            if let Some((ts, val)) = map.get(user_id) {
                if ts.elapsed() < self.ttl {
                    return (*val, true);
                }
            }
        }
        (None, false)
    }

    pub fn set(&self, user_id: &str, epoch: Option<i64>) {
        if let Ok(mut map) = self.inner.write() {
            if map.len() >= self.max_entries && !map.contains_key(user_id) {
                let ttl = self.ttl;
                map.retain(|_, (ts, _)| ts.elapsed() < ttl);
                if map.len() >= self.max_entries {
                    map.clear();
                }
            }
            map.insert(user_id.to_string(), (Instant::now(), epoch));
        }
    }

    /// Monotonically advances the cached epoch for `user_id` if `new_epoch` is greater
    /// than any currently cached value, ensuring immediate local visibility after
    /// `iam.permission.changed` events without waiting for TTL expiry.
    pub fn update_if_greater(&self, user_id: &str, new_epoch: i64) {
        if let Ok(mut map) = self.inner.write() {
            let should_update = match map.get(user_id) {
                Some((_, Some(existing))) => new_epoch > *existing,
                _ => true,
            };
            if should_update {
                map.insert(user_id.to_string(), (Instant::now(), Some(new_epoch)));
            }
        }
    }

    pub fn invalidate(&self, user_id: &str) {
        if let Ok(mut map) = self.inner.write() {
            map.remove(user_id);
        }
    }

    pub fn clear(&self) {
        if let Ok(mut map) = self.inner.write() {
            map.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn cache_hit_returns_stored_value() {
        let cache = PermEpochCache::new(Duration::from_secs(5));
        cache.set("V1StGXR8_Z5jdHi6B-myT", Some(100));
        let (epoch, hit) = cache.get("V1StGXR8_Z5jdHi6B-myT");
        assert!(hit);
        assert_eq!(epoch, Some(100));
    }

    #[test]
    fn distinct_non_numeric_user_ids_never_collide() {
        let cache = PermEpochCache::new(Duration::from_secs(5));
        let user_a = "V1StGXR8_Z5jdHi6B-myT";
        let user_b = "k9LmNpQrStUvWxYz01234";
        let user_c = "0";

        cache.set(user_a, None);
        cache.set(user_b, Some(1_700_000_500));

        assert_eq!(cache.get(user_a), (None, true));
        assert_eq!(cache.get(user_b), (Some(1_700_000_500), true));
        assert_eq!(cache.get(user_c), (None, false));
    }

    #[test]
    fn cache_miss_returns_false() {
        let cache = PermEpochCache::new(Duration::from_secs(5));
        let (epoch, hit) = cache.get("nonexistent-user");
        assert!(!hit);
        assert_eq!(epoch, None);
    }

    #[test]
    fn cache_expires_after_ttl() {
        let cache = PermEpochCache::new(Duration::from_millis(1));
        cache.set("user-ttl", Some(100));
        thread::sleep(Duration::from_millis(5));
        let (_, hit) = cache.get("user-ttl");
        assert!(!hit);
    }

    #[test]
    fn cache_stores_none() {
        let cache = PermEpochCache::new(Duration::from_secs(5));
        cache.set("user-none", None);
        let (epoch, hit) = cache.get("user-none");
        assert!(hit);
        assert_eq!(epoch, None);
    }

    #[test]
    fn update_if_greater_and_clear_work_monotonically() {
        let cache = PermEpochCache::new(Duration::from_secs(5));
        let uid = "nanoid_user_123";
        cache.set(uid, None);
        cache.update_if_greater(uid, 200);
        assert_eq!(cache.get(uid), (Some(200), true));

        // Older epoch must not regress cached epoch
        cache.update_if_greater(uid, 150);
        assert_eq!(cache.get(uid), (Some(200), true));

        cache.update_if_greater(uid, 300);
        assert_eq!(cache.get(uid), (Some(300), true));

        cache.invalidate(uid);
        assert_eq!(cache.get(uid), (None, false));

        cache.set("u1", Some(10));
        cache.set("u2", Some(20));
        cache.clear();
        assert_eq!(cache.get("u1"), (None, false));
        assert_eq!(cache.get("u2"), (None, false));
    }
}
