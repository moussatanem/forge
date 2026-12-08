//! Protocol version negotiated in `system.hello`.

/// Wire protocol version. Bumped on every breaking change to framing, method
/// names, parameter/result shapes or event shapes. Clients must present exactly
/// this value in `system.hello`; the daemon rejects anything else with
/// [`crate::rpc::ErrorCode::IncompatibleVersion`].
pub const PROTOCOL_VERSION: u32 = 1;
