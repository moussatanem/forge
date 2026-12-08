//! `forge-protocol`: JSON-RPC 2.0 protocol types shared by the daemon and
//! clients, with TypeScript generation (cargo feature `ts`).
//!
//! - [`frame`]: wire framing and codec (D-023).
//! - [`rpc`]: JSON-RPC envelopes and error codes.
//! - [`methods`]: the method table ([`methods::Method`], [`methods::METHODS`]).
//! - [`system`], [`session`], [`agent`], [`inbox`], [`workspace`],
//!   [`recorder`], [`event`], [`ui`]: parameter, result and event types.
//!
//! Serde casing: all object keys and enum tags are `camelCase`. No `u64` on the
//! wire (D-030): ids are strings, timestamps are `f64` milliseconds.

pub mod agent;
pub mod event;
pub mod frame;
pub mod inbox;
pub mod methods;
pub mod recorder;
pub mod rpc;
pub mod session;
pub mod system;
pub mod ui;
pub mod version;
pub mod workspace;

pub use version::PROTOCOL_VERSION;

/// Name of this crate, used in diagnostics.
pub const CRATE_NAME: &str = env!("CARGO_PKG_NAME");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crate_name_matches() {
        assert_eq!(CRATE_NAME, "forge-protocol");
    }
}
