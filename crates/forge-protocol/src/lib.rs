//! `forge-protocol`: JSON-RPC 2.0 protocol types shared by the daemon and clients, with TypeScript generation.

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
