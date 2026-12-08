//! `ui.state.*` methods: opaque UI layout/preferences persisted by the daemon
//! (D-027). The daemon stores values without interpreting them.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `ui.state.get` parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct UiStateGetParams {
    /// Key, e.g. `layout`.
    pub key: String,
}

/// `ui.state.set` parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct UiStateSetParams {
    /// Key.
    pub key: String,
    /// Any JSON value; the UI versions its own schema inside it. `null` deletes
    /// the key.
    pub value: Value,
}
