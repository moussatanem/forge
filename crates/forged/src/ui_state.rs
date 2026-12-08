//! Opaque UI state (D-027): a JSON object file in the data dir, written
//! atomically (temp file + rename) on every change.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::Value;
use tokio::sync::Mutex;

/// Maximum number of keys.
pub(crate) const MAX_KEYS: usize = 256;
/// Maximum key length in bytes.
pub(crate) const MAX_KEY_BYTES: usize = 256;
/// Maximum serialised size of one value in bytes.
pub(crate) const MAX_VALUE_BYTES: usize = 1 << 20;

/// `set` failures.
#[derive(Debug, thiserror::Error)]
pub(crate) enum UiStateError {
    /// A key/value/count limit would be exceeded; nothing was changed.
    #[error("{0}")]
    Limit(String),
    #[error("cannot persist ui state: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug)]
pub(crate) struct UiStateStore {
    path: PathBuf,
    values: Mutex<BTreeMap<String, Value>>,
}

impl UiStateStore {
    /// Load `path`; a missing file is empty, a corrupt one is set aside as `.bad`.
    pub(crate) async fn load(path: PathBuf) -> Self {
        let values = match tokio::fs::read(&path).await {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(v) => v,
                Err(e) => {
                    tracing::warn!(path = %path.display(), error = %e, "corrupt ui state; starting empty");
                    let _ = tokio::fs::rename(&path, path.with_extension("json.bad")).await;
                    BTreeMap::new()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "cannot read ui state; starting empty");
                BTreeMap::new()
            }
        };
        Self {
            path,
            values: Mutex::new(values),
        }
    }

    pub(crate) async fn get(&self, key: &str) -> Option<Value> {
        self.values.lock().await.get(key).cloned()
    }

    /// Set (or, for `null`, delete) a key and persist. Limits: [`MAX_KEYS`]
    /// keys, [`MAX_KEY_BYTES`] per key, [`MAX_VALUE_BYTES`] per serialised value.
    pub(crate) async fn set(&self, key: String, value: Value) -> Result<(), UiStateError> {
        if key.len() > MAX_KEY_BYTES {
            return Err(UiStateError::Limit(format!(
                "ui state key is {} bytes; the limit is {MAX_KEY_BYTES}",
                key.len()
            )));
        }
        let mut values = self.values.lock().await;
        if value.is_null() {
            values.remove(&key);
        } else {
            let size = serde_json::to_vec(&value)
                .map_err(std::io::Error::other)?
                .len();
            if size > MAX_VALUE_BYTES {
                return Err(UiStateError::Limit(format!(
                    "ui state value for {key:?} is {size} bytes; the limit is {MAX_VALUE_BYTES}"
                )));
            }
            if !values.contains_key(&key) && values.len() >= MAX_KEYS {
                return Err(UiStateError::Limit(format!(
                    "ui state already has {MAX_KEYS} keys; delete one first"
                )));
            }
            values.insert(key, value);
        }
        let bytes = serde_json::to_vec_pretty(&*values).map_err(std::io::Error::other)?;
        // Holding the lock across the write serialises writers.
        let tmp = self.path.with_extension("json.tmp");
        tokio::fs::write(&tmp, &bytes).await?;
        tokio::fs::rename(&tmp, &self.path).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn persists_and_deletes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui-state.json");
        let s = UiStateStore::load(path.clone()).await;
        assert_eq!(s.get("layout").await, None);
        s.set("layout".into(), json!({"v": 1})).await.unwrap();
        let s2 = UiStateStore::load(path.clone()).await;
        assert_eq!(s2.get("layout").await, Some(json!({"v": 1})));
        s2.set("layout".into(), Value::Null).await.unwrap();
        assert_eq!(UiStateStore::load(path).await.get("layout").await, None);
    }

    #[tokio::test]
    async fn limits_are_enforced() {
        let dir = tempfile::tempdir().unwrap();
        let s = UiStateStore::load(dir.path().join("ui-state.json")).await;
        for i in 0..MAX_KEYS {
            s.set(format!("k{i}"), json!(i)).await.unwrap();
        }
        let e = s.set("one-too-many".into(), json!(1)).await.unwrap_err();
        assert!(matches!(e, UiStateError::Limit(_)), "{e}");
        // Overwriting and deleting existing keys still work at the limit.
        s.set("k0".into(), json!("x")).await.unwrap();
        s.set("k1".into(), Value::Null).await.unwrap();
        s.set("fits-now".into(), json!(1)).await.unwrap();

        let big = Value::String("a".repeat(MAX_VALUE_BYTES));
        let e = s.set("k2".into(), big).await.unwrap_err();
        assert!(matches!(e, UiStateError::Limit(_)), "{e}");
        assert_eq!(s.get("k2").await, Some(json!(2)), "unchanged on error");

        let e = s
            .set("k".repeat(MAX_KEY_BYTES + 1), json!(1))
            .await
            .unwrap_err();
        assert!(matches!(e, UiStateError::Limit(_)), "{e}");
    }

    #[tokio::test]
    async fn corrupt_file_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ui-state.json");
        std::fs::write(&path, b"{nope").unwrap();
        let s = UiStateStore::load(path.clone()).await;
        assert_eq!(s.get("x").await, None);
        assert!(dir.path().join("ui-state.json.bad").exists());
    }
}
