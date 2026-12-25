use std::time::Duration;

use async_trait::async_trait;
use coral_redis::RedisPool;
use redis::{AsyncCommands, ExistenceCheck, RedisResult, SetExpiry, SetOptions};

const PREFIX: &str = "mcp:";

/// Expiring values behind MCP sign-ins. Everything here can be lost: apps just sign in again.
#[async_trait]
pub trait Store: Send + Sync {
    async fn put(&self, key: &str, value: String, ttl: Duration) -> RedisResult<()>;
    /// Overwrites `key` only while it still exists, so a removed value never comes back.
    async fn replace(&self, key: &str, value: String, ttl: Duration) -> RedisResult<bool>;
    async fn get(&self, key: &str) -> RedisResult<Option<String>>;
    /// Reads and removes in one step, so a one-time value is only ever handed out once.
    async fn take(&self, key: &str) -> RedisResult<Option<String>>;
    /// Sets `key` only while it is free: true for the first caller, until the claim expires.
    async fn claim(&self, key: &str, value: String, ttl: Duration) -> RedisResult<bool>;
    /// Counts one more use of `key` in a window that starts with its first use.
    async fn count(&self, key: &str, window: Duration) -> RedisResult<u64>;
    async fn add_member(&self, key: &str, member: &str) -> RedisResult<()>;
    async fn remove_member(&self, key: &str, member: &str) -> RedisResult<()>;
    async fn members(&self, key: &str) -> RedisResult<Vec<String>>;
}

fn full(key: &str) -> String {
    format!("{PREFIX}{key}")
}

#[async_trait]
impl Store for RedisPool {
    async fn put(&self, key: &str, value: String, ttl: Duration) -> RedisResult<()> {
        self.connection()
            .set_ex(full(key), value, ttl.as_secs())
            .await
    }

    async fn replace(&self, key: &str, value: String, ttl: Duration) -> RedisResult<bool> {
        let options = SetOptions::default()
            .conditional_set(ExistenceCheck::XX)
            .with_expiration(SetExpiry::EX(ttl.as_secs()));
        let set: Option<String> = self
            .connection()
            .set_options(full(key), value, options)
            .await?;
        Ok(set.is_some())
    }

    async fn get(&self, key: &str) -> RedisResult<Option<String>> {
        self.connection().get(full(key)).await
    }

    async fn take(&self, key: &str) -> RedisResult<Option<String>> {
        self.connection().get_del(full(key)).await
    }

    async fn claim(&self, key: &str, value: String, ttl: Duration) -> RedisResult<bool> {
        let options = SetOptions::default()
            .conditional_set(ExistenceCheck::NX)
            .with_expiration(SetExpiry::EX(ttl.as_secs()));
        let set: Option<String> = self
            .connection()
            .set_options(full(key), value, options)
            .await?;
        Ok(set.is_some())
    }

    async fn count(&self, key: &str, window: Duration) -> RedisResult<u64> {
        let key = full(key);
        let options = SetOptions::default()
            .conditional_set(ExistenceCheck::NX)
            .with_expiration(SetExpiry::EX(window.as_secs()));
        let (count,): (u64,) = redis::pipe()
            .atomic()
            .set_options(&key, 0, options)
            .ignore()
            .incr(&key, 1)
            .query_async(&mut self.connection())
            .await?;
        Ok(count)
    }

    async fn add_member(&self, key: &str, member: &str) -> RedisResult<()> {
        self.connection().sadd(full(key), member).await
    }

    async fn remove_member(&self, key: &str, member: &str) -> RedisResult<()> {
        self.connection().srem(full(key), member).await
    }

    async fn members(&self, key: &str) -> RedisResult<Vec<String>> {
        self.connection().smembers(full(key)).await
    }
}

#[cfg(test)]
pub mod tests {
    use std::collections::{BTreeSet, HashMap};
    use std::sync::Mutex;

    use super::*;

    #[derive(Default)]
    pub struct MemoryStore {
        values: Mutex<HashMap<String, String>>,
        sets: Mutex<HashMap<String, BTreeSet<String>>>,
    }

    #[async_trait]
    impl Store for MemoryStore {
        async fn put(&self, key: &str, value: String, _: Duration) -> RedisResult<()> {
            self.values.lock().unwrap().insert(key.into(), value);
            Ok(())
        }

        async fn replace(&self, key: &str, value: String, _: Duration) -> RedisResult<bool> {
            let mut values = self.values.lock().unwrap();
            let present = values.contains_key(key);
            if present {
                values.insert(key.into(), value);
            }
            Ok(present)
        }

        async fn get(&self, key: &str) -> RedisResult<Option<String>> {
            Ok(self.values.lock().unwrap().get(key).cloned())
        }

        async fn take(&self, key: &str) -> RedisResult<Option<String>> {
            Ok(self.values.lock().unwrap().remove(key))
        }

        async fn claim(&self, key: &str, value: String, _: Duration) -> RedisResult<bool> {
            let mut values = self.values.lock().unwrap();
            let free = !values.contains_key(key);
            if free {
                values.insert(key.into(), value);
            }
            Ok(free)
        }

        async fn count(&self, key: &str, _: Duration) -> RedisResult<u64> {
            let mut values = self.values.lock().unwrap();
            let count = values.get(key).map_or(0, |n| n.parse().unwrap()) + 1;
            values.insert(key.into(), count.to_string());
            Ok(count)
        }

        async fn add_member(&self, key: &str, member: &str) -> RedisResult<()> {
            let mut sets = self.sets.lock().unwrap();
            sets.entry(key.into()).or_default().insert(member.into());
            Ok(())
        }

        async fn remove_member(&self, key: &str, member: &str) -> RedisResult<()> {
            if let Some(set) = self.sets.lock().unwrap().get_mut(key) {
                set.remove(member);
            }
            Ok(())
        }

        async fn members(&self, key: &str) -> RedisResult<Vec<String>> {
            let sets = self.sets.lock().unwrap();
            Ok(sets.get(key).into_iter().flatten().cloned().collect())
        }
    }

    async fn behaves(store: &dyn Store, run: &str) {
        let minute = Duration::from_secs(60);
        let key = |name: &str| format!("test:{run}:{name}");
        assert!(!store.replace(&key("a"), "0".into(), minute).await.unwrap());
        assert_eq!(store.get(&key("a")).await.unwrap(), None);
        store.put(&key("a"), "0".into(), minute).await.unwrap();
        assert!(store.replace(&key("a"), "1".into(), minute).await.unwrap());
        assert_eq!(store.get(&key("a")).await.unwrap().as_deref(), Some("1"));
        assert_eq!(store.take(&key("a")).await.unwrap().as_deref(), Some("1"));
        assert_eq!(store.take(&key("a")).await.unwrap(), None);
        assert!(store.claim(&key("c"), "1".into(), minute).await.unwrap());
        assert!(!store.claim(&key("c"), "2".into(), minute).await.unwrap());
        assert_eq!(store.get(&key("c")).await.unwrap().as_deref(), Some("1"));
        assert_eq!(store.count(&key("n"), minute).await.unwrap(), 1);
        assert_eq!(store.count(&key("n"), minute).await.unwrap(), 2);
        store.add_member(&key("s"), "x").await.unwrap();
        assert_eq!(store.members(&key("s")).await.unwrap(), ["x"]);
        store.remove_member(&key("s"), "x").await.unwrap();
        assert!(store.members(&key("s")).await.unwrap().is_empty());
        for name in ["c", "n"] {
            store.take(&key(name)).await.unwrap();
        }
    }

    #[tokio::test]
    async fn the_memory_store_behaves() {
        behaves(&MemoryStore::default(), "memory").await;
    }

    #[tokio::test]
    async fn redis_behaves_like_the_memory_store() {
        let Ok(url) = std::env::var("REDIS_URL") else {
            return;
        };
        let redis = RedisPool::connect(&url).await.unwrap();
        behaves(&redis, &uuid::Uuid::new_v4().to_string()).await;
    }
}
