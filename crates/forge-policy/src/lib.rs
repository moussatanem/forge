//! `forge-policy`: Policy engine, OS sandboxes (Landlock, Seatbelt) and egress proxy.
//!
//! Only the filesystem write-scope sandbox exists so far (Phase 0, Spike D). See [`sandbox`].

pub mod sandbox;

pub use sandbox::{
    FsWriteScope, LandlockSupport, SandboxBackend, SandboxError, SandboxReport, sandboxed_command,
};

/// Name of this crate, used in diagnostics.
pub const CRATE_NAME: &str = env!("CARGO_PKG_NAME");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crate_name_matches() {
        assert_eq!(CRATE_NAME, "forge-policy");
    }
}
