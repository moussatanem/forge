//! Wire framing (D-023).
//!
//! Every message on the socket is a frame `[u8 kind][u32 BE len][payload]` with
//! `len <= MAX_FRAME_LEN`:
//!
//! - kind 0 ([`FrameKind::Rpc`]): one JSON-RPC 2.0 message, UTF-8 text.
//! - kind 1 ([`FrameKind::PtyOutput`]): PTY output, daemon to client.
//! - kind 2 ([`FrameKind::PtyInput`]): PTY input, client to daemon.
//!
//! Binary payloads (kinds 1 and 2) are `[u32 BE channel][bytes]`, where the channel
//! comes from `session.attach`.
//!
//! [`FrameDecoder`] is a pure buffer-based decoder: feed it whatever bytes arrived
//! (sync `Read`, tokio `AsyncRead`, a test vector) and pull complete frames out. It is
//! therefore cancel-safe when used inside `tokio::select!`.

use std::fmt;

/// Size of the frame header: one kind byte plus a big-endian `u32` length.
pub const FRAME_HEADER_LEN: usize = 5;
/// Size of the channel prefix inside binary payloads.
pub const CHANNEL_HEADER_LEN: usize = 4;
/// Maximum payload length of a single frame (1 MiB).
pub const MAX_FRAME_LEN: usize = 1 << 20;
/// Maximum number of PTY bytes carried by one binary frame.
pub const MAX_PTY_CHUNK: usize = MAX_FRAME_LEN - CHANNEL_HEADER_LEN;

/// Frame kind byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FrameKind {
    /// JSON-RPC 2.0 message (UTF-8 text).
    Rpc = 0,
    /// PTY output, daemon to client: `[u32 channel][bytes]`.
    PtyOutput = 1,
    /// PTY input, client to daemon: `[u32 channel][bytes]`.
    PtyInput = 2,
}

impl FrameKind {
    /// All kinds, in wire order.
    pub const ALL: [FrameKind; 3] = [FrameKind::Rpc, FrameKind::PtyOutput, FrameKind::PtyInput];

    /// The wire byte.
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Identifier used in generated TypeScript constants.
    pub const fn name(self) -> &'static str {
        match self {
            FrameKind::Rpc => "Rpc",
            FrameKind::PtyOutput => "PtyOutput",
            FrameKind::PtyInput => "PtyInput",
        }
    }
}

impl TryFrom<u8> for FrameKind {
    type Error = FrameError;

    fn try_from(b: u8) -> Result<Self, Self::Error> {
        match b {
            0 => Ok(FrameKind::Rpc),
            1 => Ok(FrameKind::PtyOutput),
            2 => Ok(FrameKind::PtyInput),
            other => Err(FrameError::UnknownKind(other)),
        }
    }
}

/// One decoded frame.
#[derive(Clone, PartialEq, Eq)]
pub enum Frame {
    /// A JSON-RPC 2.0 message.
    Rpc(String),
    /// PTY output for `channel`.
    PtyOutput {
        /// Channel from `session.attach`.
        channel: u32,
        /// Raw terminal bytes.
        data: Vec<u8>,
    },
    /// PTY input for `channel`.
    PtyInput {
        /// Channel from `session.attach`.
        channel: u32,
        /// Raw bytes to write to the PTY.
        data: Vec<u8>,
    },
}

impl fmt::Debug for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // Never print the text: it may carry the auth token (`system.hello`).
            Frame::Rpc(text) => f.debug_struct("Rpc").field("len", &text.len()).finish(),
            Frame::PtyOutput { channel, data } => f
                .debug_struct("PtyOutput")
                .field("channel", channel)
                .field("len", &data.len())
                .finish(),
            Frame::PtyInput { channel, data } => f
                .debug_struct("PtyInput")
                .field("channel", channel)
                .field("len", &data.len())
                .finish(),
        }
    }
}

/// Framing errors. Any decode error leaves the stream unsynchronised: close the
/// connection.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    /// Payload length exceeds [`MAX_FRAME_LEN`].
    #[error("frame payload of {len} bytes exceeds the {MAX_FRAME_LEN} byte limit")]
    TooLarge {
        /// Declared or attempted payload length.
        len: usize,
    },
    /// Unknown kind byte.
    #[error("unknown frame kind {0}")]
    UnknownKind(u8),
    /// RPC payload is not valid UTF-8.
    #[error("rpc frame is not valid utf-8")]
    InvalidUtf8,
    /// Binary payload shorter than its channel prefix.
    #[error("binary frame of {len} bytes is shorter than its channel prefix")]
    MissingChannel {
        /// Payload length.
        len: usize,
    },
}

impl Frame {
    /// Build an RPC frame from any serialisable JSON-RPC message.
    pub fn rpc<T: serde::Serialize>(msg: &T) -> Result<Self, serde_json::Error> {
        serde_json::to_string(msg).map(Frame::Rpc)
    }

    /// The frame's kind.
    pub fn kind(&self) -> FrameKind {
        match self {
            Frame::Rpc(_) => FrameKind::Rpc,
            Frame::PtyOutput { .. } => FrameKind::PtyOutput,
            Frame::PtyInput { .. } => FrameKind::PtyInput,
        }
    }

    /// Payload length on the wire (excluding the 5-byte header).
    pub fn payload_len(&self) -> usize {
        match self {
            Frame::Rpc(text) => text.len(),
            Frame::PtyOutput { data, .. } | Frame::PtyInput { data, .. } => {
                CHANNEL_HEADER_LEN + data.len()
            }
        }
    }

    /// Append the encoded frame to `out`. Nothing is written on error.
    pub fn encode_into(&self, out: &mut Vec<u8>) -> Result<(), FrameError> {
        let len = self.payload_len();
        if len > MAX_FRAME_LEN {
            return Err(FrameError::TooLarge { len });
        }
        // `len <= MAX_FRAME_LEN` (1 MiB) always fits in a u32.
        let len32 = u32::try_from(len).map_err(|_| FrameError::TooLarge { len })?;
        out.reserve(FRAME_HEADER_LEN + len);
        out.push(self.kind().as_u8());
        out.extend_from_slice(&len32.to_be_bytes());
        match self {
            Frame::Rpc(text) => out.extend_from_slice(text.as_bytes()),
            Frame::PtyOutput { channel, data } | Frame::PtyInput { channel, data } => {
                out.extend_from_slice(&channel.to_be_bytes());
                out.extend_from_slice(data);
            }
        }
        Ok(())
    }

    /// Encode into a fresh buffer.
    pub fn encode(&self) -> Result<Vec<u8>, FrameError> {
        let mut out = Vec::new();
        self.encode_into(&mut out)?;
        Ok(out)
    }

    fn from_parts(kind: FrameKind, payload: &[u8]) -> Result<Self, FrameError> {
        match kind {
            FrameKind::Rpc => std::str::from_utf8(payload)
                .map(|s| Frame::Rpc(s.to_owned()))
                .map_err(|_| FrameError::InvalidUtf8),
            FrameKind::PtyOutput | FrameKind::PtyInput => {
                let (head, data) = payload
                    .split_first_chunk::<CHANNEL_HEADER_LEN>()
                    .ok_or(FrameError::MissingChannel { len: payload.len() })?;
                let channel = u32::from_be_bytes(*head);
                let data = data.to_vec();
                Ok(if kind == FrameKind::PtyOutput {
                    Frame::PtyOutput { channel, data }
                } else {
                    Frame::PtyInput { channel, data }
                })
            }
        }
    }
}

/// Incremental frame decoder over a growable buffer.
///
/// ```
/// use forge_protocol::frame::{Frame, FrameDecoder};
/// let bytes = Frame::Rpc("{}".into()).encode().unwrap();
/// let mut dec = FrameDecoder::new();
/// dec.extend(&bytes[..3]);
/// assert_eq!(dec.decode().unwrap(), None);
/// dec.extend(&bytes[3..]);
/// assert_eq!(dec.decode().unwrap(), Some(Frame::Rpc("{}".into())));
/// ```
#[derive(Debug, Default)]
pub struct FrameDecoder {
    buf: Vec<u8>,
    /// Start of unconsumed bytes in `buf` (compacted lazily).
    pos: usize,
}

impl FrameDecoder {
    /// An empty decoder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Append bytes received from the transport.
    pub fn extend(&mut self, bytes: &[u8]) {
        if self.pos > 0 && self.pos == self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        } else if self.pos > 64 * 1024 && self.pos * 2 > self.buf.len() {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        self.buf.extend_from_slice(bytes);
    }

    /// Number of buffered, not yet decoded bytes.
    pub fn buffered(&self) -> usize {
        self.buf.len() - self.pos
    }

    /// Decode the next complete frame, if one is buffered.
    ///
    /// Returns `Ok(None)` when more bytes are needed. Oversized and unknown-kind
    /// frames are rejected as soon as their header is seen, before the payload is
    /// buffered.
    pub fn decode(&mut self) -> Result<Option<Frame>, FrameError> {
        let avail = &self.buf[self.pos..];
        let Some((header, rest)) = avail.split_first_chunk::<FRAME_HEADER_LEN>() else {
            return Ok(None);
        };
        let kind = FrameKind::try_from(header[0])?;
        let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
        if len > MAX_FRAME_LEN {
            return Err(FrameError::TooLarge { len });
        }
        let Some(payload) = rest.get(..len) else {
            return Ok(None);
        };
        let frame = Frame::from_parts(kind, payload)?;
        self.pos += FRAME_HEADER_LEN + len;
        Ok(Some(frame))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<Frame> {
        vec![
            Frame::Rpc(r#"{"jsonrpc":"2.0","method":"system.ping","id":1}"#.into()),
            Frame::PtyOutput {
                channel: 7,
                data: b"hello\r\n".to_vec(),
            },
            Frame::PtyInput {
                channel: u32::MAX,
                data: vec![],
            },
            Frame::Rpc(String::new()),
        ]
    }

    #[test]
    fn header_layout_is_kind_then_be_length() {
        let bytes = Frame::PtyOutput {
            channel: 0x0102_0304,
            data: vec![0xAA, 0xBB],
        }
        .encode()
        .unwrap();
        assert_eq!(bytes, [1, 0, 0, 0, 6, 1, 2, 3, 4, 0xAA, 0xBB]);
        let rpc = Frame::Rpc("{}".into()).encode().unwrap();
        assert_eq!(rpc, [0, 0, 0, 0, 2, b'{', b'}']);
    }

    #[test]
    fn roundtrip_whole_buffer() {
        let mut bytes = Vec::new();
        for f in sample() {
            f.encode_into(&mut bytes).unwrap();
        }
        let mut dec = FrameDecoder::new();
        dec.extend(&bytes);
        let mut got = Vec::new();
        while let Some(f) = dec.decode().unwrap() {
            got.push(f);
        }
        assert_eq!(got, sample());
        assert_eq!(dec.buffered(), 0);
    }

    #[test]
    fn roundtrip_byte_by_byte() {
        let mut bytes = Vec::new();
        for f in sample() {
            f.encode_into(&mut bytes).unwrap();
        }
        let mut dec = FrameDecoder::new();
        let mut got = Vec::new();
        for b in bytes {
            dec.extend(&[b]);
            while let Some(f) = dec.decode().unwrap() {
                got.push(f);
            }
        }
        assert_eq!(got, sample());
    }

    #[test]
    fn partial_header_and_payload_need_more() {
        let bytes = Frame::Rpc("abcdef".into()).encode().unwrap();
        let mut dec = FrameDecoder::new();
        dec.extend(&bytes[..4]);
        assert_eq!(dec.decode().unwrap(), None);
        dec.extend(&bytes[4..8]);
        assert_eq!(dec.decode().unwrap(), None);
        assert_eq!(dec.buffered(), 8);
        dec.extend(&bytes[8..]);
        assert_eq!(dec.decode().unwrap(), Some(Frame::Rpc("abcdef".into())));
        assert_eq!(dec.decode().unwrap(), None);
    }

    #[test]
    fn oversize_rejected_on_header() {
        let mut dec = FrameDecoder::new();
        let len = (MAX_FRAME_LEN as u32 + 1).to_be_bytes();
        dec.extend(&[0, len[0], len[1], len[2], len[3]]);
        assert_eq!(
            dec.decode(),
            Err(FrameError::TooLarge {
                len: MAX_FRAME_LEN + 1
            })
        );
    }

    #[test]
    fn max_size_accepted_and_oversize_refused_on_encode() {
        let ok = Frame::PtyOutput {
            channel: 1,
            data: vec![0; MAX_PTY_CHUNK],
        };
        let bytes = ok.encode().unwrap();
        assert_eq!(bytes.len(), FRAME_HEADER_LEN + MAX_FRAME_LEN);
        let mut dec = FrameDecoder::new();
        dec.extend(&bytes);
        assert_eq!(dec.decode().unwrap(), Some(ok));

        let too_big = Frame::PtyInput {
            channel: 1,
            data: vec![0; MAX_PTY_CHUNK + 1],
        };
        let mut out = vec![9];
        assert_eq!(
            too_big.encode_into(&mut out),
            Err(FrameError::TooLarge {
                len: MAX_FRAME_LEN + 1
            })
        );
        assert_eq!(out, [9], "nothing written on error");
    }

    #[test]
    fn unknown_kind_rejected() {
        let mut dec = FrameDecoder::new();
        dec.extend(&[3, 0, 0, 0, 0]);
        assert_eq!(dec.decode(), Err(FrameError::UnknownKind(3)));
        assert_eq!(FrameKind::try_from(255), Err(FrameError::UnknownKind(255)));
    }

    #[test]
    fn invalid_utf8_and_short_binary_rejected() {
        let mut dec = FrameDecoder::new();
        dec.extend(&[0, 0, 0, 0, 1, 0xFF]);
        assert_eq!(dec.decode(), Err(FrameError::InvalidUtf8));
        let mut dec = FrameDecoder::new();
        dec.extend(&[1, 0, 0, 0, 3, 0, 0, 1]);
        assert_eq!(dec.decode(), Err(FrameError::MissingChannel { len: 3 }));
    }

    #[test]
    fn compaction_keeps_stream_intact() {
        let frame = Frame::PtyOutput {
            channel: 2,
            data: vec![7; 40 * 1024],
        };
        let bytes = frame.encode().unwrap();
        let mut stream = Vec::new();
        for _ in 0..10 {
            stream.extend_from_slice(&bytes);
        }
        let mut dec = FrameDecoder::new();
        let mut got = 0;
        // Feed odd-sized chunks so the buffer rarely drains fully and must compact.
        for chunk in stream.chunks(61 * 1024) {
            dec.extend(chunk);
            while let Some(f) = dec.decode().unwrap() {
                assert_eq!(f, frame);
                got += 1;
            }
        }
        assert_eq!(got, 10);
        assert_eq!(dec.buffered(), 0);
    }

    #[test]
    fn debug_does_not_print_payloads() {
        let rpc = Frame::Rpc(r#"{"params":{"token":"s3cret"}}"#.into());
        let s = format!("{rpc:?}");
        assert!(!s.contains("s3cret"), "{s}");
        assert!(s.contains("len"), "{s}");
    }

    #[test]
    fn kind_bytes_are_stable() {
        assert_eq!(FrameKind::Rpc.as_u8(), 0);
        assert_eq!(FrameKind::PtyOutput.as_u8(), 1);
        assert_eq!(FrameKind::PtyInput.as_u8(), 2);
    }
}
