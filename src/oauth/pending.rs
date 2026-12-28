//! Short-lived, single-use values keyed by a random nonce, kept in memory: the
//! authorization codes and the consent requests awaiting a login. Losing them on a
//! restart only costs an in-flight login a retry. Bounded, because anyone can open a
//! login page; full, the map drops its oldest entry rather than refuse the new one, so
//! pages nobody will finish can't keep a login out. The same goes for codes, though only
//! a login makes one: a client redeems its code in seconds, so the oldest of a full map
//! is the one least likely to be missed.
use std::collections::HashMap;
use std::time::Duration;

use tokio::{sync::Mutex, time::Instant};

use super::secret::random_token;

pub struct Pending<T> {
    ttl: Duration,
    cap: usize,
    entries: Mutex<HashMap<String, (T, Instant)>>,
}

impl<T> std::fmt::Debug for Pending<T> {
    // Keys are live secrets (codes, consent nonces): never printed.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pending")
            .field("ttl", &self.ttl)
            .field("cap", &self.cap)
            .finish_non_exhaustive()
    }
}

impl<T> Pending<T> {
    pub fn new(ttl: Duration, cap: usize) -> Self {
        Self {
            ttl,
            cap,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// Store `value` under a fresh random key and return the key. Expired entries are
    /// swept first, so an abandoned value outlives its TTL only until the next insert;
    /// if `cap` live ones remain, the oldest makes room.
    pub async fn insert(&self, value: T) -> String {
        let now = Instant::now();
        let mut entries = self.entries.lock().await;
        entries.retain(|_, (_, expires)| *expires > now);
        if entries.len() >= self.cap {
            // One TTL for all, so the first to expire is the oldest.
            let oldest = entries.iter().min_by_key(|(_, (_, expires))| *expires);
            if let Some(key) = oldest.map(|(key, _)| key.clone()) {
                entries.remove(&key);
            }
        }
        let key = random_token();
        entries.insert(key.clone(), (value, now + self.ttl));
        key
    }

    /// Remove and return the value under `key` if it exists and is unexpired. A
    /// key works at most once, whatever the outcome.
    pub async fn take(&self, key: &str) -> Option<T> {
        let (value, expires) = self.entries.lock().await.remove(key)?;
        (expires > Instant::now()).then_some(value)
    }

    #[cfg(test)]
    pub async fn len(&self) -> usize {
        self.entries.lock().await.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_value_is_taken_once() {
        let pending = Pending::new(Duration::from_secs(60), 10);
        let key = pending.insert(7).await;
        assert_eq!(pending.take(&key).await, Some(7));
        assert_eq!(pending.take(&key).await, None);
        assert_eq!(pending.take("never-issued").await, None);
    }

    #[tokio::test(start_paused = true)]
    async fn an_expired_value_is_refused_and_swept() {
        let pending = Pending::new(Duration::from_secs(60), 10);
        let stale = pending.insert(1).await;
        tokio::time::advance(Duration::from_secs(61)).await;
        let fresh = pending.insert(2).await;
        assert_eq!(pending.len().await, 1, "the stale entry was swept");
        assert_eq!(pending.take(&stale).await, None);
        assert_eq!(pending.take(&fresh).await, Some(2));
    }

    #[tokio::test(start_paused = true)]
    async fn a_full_map_drops_its_oldest_entry_for_a_new_one() {
        let pending = Pending::new(Duration::from_secs(60), 3);
        let mut keys = Vec::new();
        for i in 0..5 {
            keys.push(pending.insert(i).await);
            tokio::time::advance(Duration::from_secs(1)).await;
        }
        assert_eq!(pending.len().await, 3, "still bounded");
        let mut kept = Vec::new();
        for key in &keys {
            kept.push(pending.take(key).await);
        }
        assert_eq!(kept, [None, None, Some(2), Some(3), Some(4)]);
    }
}
