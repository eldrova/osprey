//! Wire framing and messages for protocol v1 (docs/protocol.md, sections 3 to 5).
//!
//! Every frame is a 4-byte big-endian length followed by that many bytes. A
//! control frame is a UTF-8 JSON object with a `type` tag. A data frame
//! (`Chunk`) is raw file bytes. Both kinds share one length limit, which is
//! checked before the body is allocated. The bytes never say which kind a
//! frame is, so the caller picks `read_message` or `read_frame` from its state.
//!
//! Closed value sets are enums where an unknown value is a protocol error
//! (`os`, `trust`, `Ack.status`, `Cancel.reason`, `AskResponse.reason`).
//! `Item.kind` stays a `String` on purpose: an unknown kind must be answered
//! with `AskResponse` reason `invalid_ask`, and that check belongs to the
//! Ask validation in US-011. base64 fields are carried as text, and decoding
//! belongs to the story that uses them.

use std::fmt;
use std::io::{self, IoSlice, Read, Write};

use serde::{Deserialize, Deserializer, Serialize};

/// Largest frame body in bytes, 1,048,576 (docs/protocol.md section 3).
pub const MAX_FRAME_LEN: u32 = 1024 * 1024;
/// Largest control frame read where no Ask may come (docs/protocol.md section 3). Every other
/// message fits at its field limits, and the 16 times its size that decoding can take stays
/// small before anything is trusted.
pub const MAX_CONTROL_LEN: u32 = 4096;
/// Largest `text` item in bytes (docs/protocol.md section 9).
pub const MAX_TEXT_SIZE: u64 = 1024 * 1024;
/// Most bytes of `text` items in one Ask (docs/protocol.md section 9).
pub const MAX_ASK_TEXT: u64 = 4 * 1024 * 1024;
/// Largest `preview` of a `text` item in bytes (docs/protocol.md section 9).
pub const MAX_TEXT_PREVIEW: usize = 256;
/// Largest `url` item in bytes (docs/protocol.md section 9).
pub const MAX_URL_LEN: usize = 2048;
/// Largest `image` item in bytes (docs/protocol.md section 9).
pub const MAX_IMAGE_SIZE: u64 = 32 * 1024 * 1024;

/// Errors from framing and message decoding. None of them panic.
#[derive(Debug)]
pub enum WireError {
    /// The length prefix was zero.
    EmptyFrame,
    /// The length was over `MAX_FRAME_LEN`, or over the lower limit of the read. The body was
    /// not read or written.
    FrameTooLarge(u64),
    /// The body is not a valid message: unknown or missing `type`, wrong
    /// field type, a `null` field, or invalid UTF-8. Displaying it never quotes the body,
    /// though its `source` can.
    Json(serde_json::Error),
    /// The message decoded but breaks a rule that spans its fields.
    InvalidMessage(&'static str),
    /// The underlying reader or writer failed, including end of stream.
    Io(io::Error),
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WireError::EmptyFrame => write!(f, "frame length is zero"),
            WireError::FrameTooLarge(len) => write!(f, "frame length {len} is over the limit for this frame"),
            // serde's own text can quote the peer's bytes, such as a value or an unknown
            // `type`, so only its category and place are shown.
            WireError::Json(err) => {
                let category = match err.classify() {
                    serde_json::error::Category::Io => "I/O",
                    serde_json::error::Category::Syntax => "syntax",
                    serde_json::error::Category::Data => "data",
                    serde_json::error::Category::Eof => "end of input",
                };
                write!(f, "invalid control message: {category} error at line {} column {}", err.line(), err.column())
            }
            WireError::InvalidMessage(rule) => write!(f, "invalid control message: {rule}"),
            WireError::Io(err) => write!(f, "frame I/O failed: {err}"),
        }
    }
}

impl std::error::Error for WireError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            WireError::Json(err) => Some(err),
            WireError::Io(err) => Some(err),
            WireError::EmptyFrame | WireError::FrameTooLarge(_) | WireError::InvalidMessage(_) => None,
        }
    }
}

impl From<io::Error> for WireError {
    fn from(err: io::Error) -> Self {
        WireError::Io(err)
    }
}

/// Reads one frame body. Works for control and data frames.
///
/// The length is checked before the body is allocated, so an oversize header
/// returns `FrameTooLarge` without reading the body.
pub fn read_frame<R: Read>(reader: &mut R) -> Result<Vec<u8>, WireError> {
    let mut body = Vec::new();
    read_frame_into(reader, &mut body)?;
    Ok(body)
}

/// Reads one frame body into `body`, replacing what it held. A data loop passes the same
/// buffer each time, so frames of one size cost no allocation. On an error `body` holds no
/// frame. The length is checked before `body` grows.
pub fn read_frame_into<R: Read>(reader: &mut R, body: &mut Vec<u8>) -> Result<(), WireError> {
    let read = read_frame_body(reader, body, MAX_FRAME_LEN);
    if read.is_err() {
        body.clear();
    }
    read
}

/// `read_frame` with a lower limit, such as `MAX_CONTROL_LEN`, checked before the body is read.
pub fn read_frame_up_to<R: Read>(reader: &mut R, limit: u32) -> Result<Vec<u8>, WireError> {
    let mut body = Vec::new();
    read_frame_body(reader, &mut body, limit.min(MAX_FRAME_LEN))?;
    Ok(body)
}

fn read_frame_body<R: Read>(reader: &mut R, body: &mut Vec<u8>, limit: u32) -> Result<(), WireError> {
    let mut header = [0u8; 4];
    reader.read_exact(&mut header)?;
    let len = u32::from_be_bytes(header);
    if len == 0 {
        return Err(WireError::EmptyFrame);
    }
    if len > limit {
        return Err(WireError::FrameTooLarge(u64::from(len)));
    }
    // Only bytes past the old length are zeroed, so a frame the size of the last costs nothing.
    body.resize(len as usize, 0);
    reader.read_exact(body)?;
    Ok(())
}

/// Writes one frame. The body must be 1 to `MAX_FRAME_LEN` bytes. Nothing is
/// written when the body is refused.
pub fn write_frame<W: Write>(writer: &mut W, body: &[u8]) -> Result<(), WireError> {
    if body.is_empty() {
        return Err(WireError::EmptyFrame);
    }
    let len = u32::try_from(body.len())
        .ok()
        .filter(|len| *len <= MAX_FRAME_LEN)
        .ok_or(WireError::FrameTooLarge(body.len() as u64))?;
    write_all_parts(writer, &len.to_be_bytes(), body)?;
    Ok(())
}

/// Writes `header` and then `body`, in one call where the writer takes both, as a
/// `transport::Connection` does. Then TLS sends a frame in one socket call, not two.
fn write_all_parts<W: Write>(writer: &mut W, header: &[u8], body: &[u8]) -> io::Result<()> {
    let written = loop {
        match writer.write_vectored(&[IoSlice::new(header), IoSlice::new(body)]) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(written) => break written,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    };
    if written < header.len() {
        writer.write_all(&header[written..])?;
        writer.write_all(body)
    } else {
        writer.write_all(&body[written - header.len()..])
    }
}

/// Writes the zero-length header that ends an open item early (docs/protocol.md section 3).
/// Only this kind of frame has length zero, so `read_frame` reports it as `EmptyFrame`. A
/// `Cancel` control frame must follow, and only a peer inside an item may be sent this.
pub fn write_data_break<W: Write>(writer: &mut W) -> Result<(), WireError> {
    writer.write_all(&0u32.to_be_bytes())?;
    Ok(())
}

/// Reads one control frame and decodes its JSON message.
pub fn read_message<R: Read>(reader: &mut R) -> Result<Message, WireError> {
    decode_message(&read_frame(reader)?)
}

/// Reads one control frame where no Ask may come, so within `MAX_CONTROL_LEN`.
pub fn read_control<R: Read>(reader: &mut R) -> Result<Message, WireError> {
    decode_message(&read_frame_up_to(reader, MAX_CONTROL_LEN)?)
}

/// Decodes the body of one control frame.
pub fn decode_message(body: &[u8]) -> Result<Message, WireError> {
    let message: Message = serde_json::from_slice(body).map_err(WireError::Json)?;
    check_message(&message)?;
    Ok(message)
}

/// Rules serde cannot express: `AskResponse.reason` depends on `accepted`.
fn check_message(message: &Message) -> Result<(), WireError> {
    match message {
        Message::AskResponse { accepted: true, reason: Some(_) } => {
            Err(WireError::InvalidMessage("an accepted AskResponse has a reason"))
        }
        Message::AskResponse { accepted: false, reason: None } => {
            Err(WireError::InvalidMessage("a refused AskResponse has no reason"))
        }
        Message::ControlResponse { accepted: true, reason: Some(_) } => {
            Err(WireError::InvalidMessage("an accepted ControlResponse has a reason"))
        }
        Message::ControlResponse { accepted: false, reason: None } => {
            Err(WireError::InvalidMessage("a refused ControlResponse has no reason"))
        }
        _ => Ok(()),
    }
}

/// Encodes one control message and writes it as one frame.
pub fn write_message<W: Write>(writer: &mut W, message: &Message) -> Result<(), WireError> {
    check_message(message)?;
    let body = serde_json::to_vec(message).map_err(WireError::Json)?;
    write_frame(writer, &body)
}

/// Accepts a present optional field and rejects `null`, as section 4 requires.
/// Combined with `default`, an absent field still decodes to `None`.
fn non_null<'de, T, D>(deserializer: D) -> Result<Option<T>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// True for what a `url` item may carry (docs/protocol.md section 5.4): `http` or `https`, a
/// host, and no whitespace, control or format character, within `MAX_URL_LEN`. Other non-ASCII
/// stays allowed, because browsers put such links on the clipboard as they are.
pub fn is_valid_url(url: &str) -> bool {
    url.len() <= MAX_URL_LEN
        && url.split_once("://").is_some_and(|(scheme, rest)| {
            (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
                && has_host(rest)
                && !rest.chars().any(|c| {
                    c == '\\' || c.is_control() || c.is_whitespace() || is_format_char(c)
                })
        })
}

/// True for Unicode's format characters (category Cf, as of Unicode 16): bidi controls,
/// zero-width characters and tags. They print as nothing or reorder what prints, so a link
/// could read differently from where it goes.
fn is_format_char(c: char) -> bool {
    matches!(
        u32::from(c),
        0xAD | 0x600..=0x605
            | 0x61C
            | 0x6DD
            | 0x70F
            | 0x890..=0x891
            | 0x8E2
            | 0x180E
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
            | 0xE0020..=0xE007F
    )
}

/// True if the part of a URL after `://` names a host before any `:port`. An IPv6 host holds
/// colons of its own, so it comes in brackets. A `user@` part is refused: in
/// `https://good.example@evil.example/` the host a person reads first is not where the link
/// goes. A backslash is refused anywhere, because parsers disagree on it: a browser reads it as a
/// slash, and Foundation encodes it, so the same text can name two different hosts. The
/// authority is ASCII only: a lookalike slash such as U+2215 makes `good.example∕x.evil.example`
/// one host under `evil.example`, and a Cyrillic `а` makes another domain that reads the same.
/// A path may hold any script.
fn has_host(rest: &str) -> bool {
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') || !authority.is_ascii() {
        return false;
    }
    let host = match authority.strip_prefix('[') {
        Some(inner) => inner.split(']').next(),
        None => authority.split(':').next(),
    };
    host.is_some_and(|host| !host.is_empty())
}

/// Device operating system, `os` in DiscoverResponse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Os {
    Macos,
    Windows,
}

/// Whether the sender is paired with the answering device, `trust` in DiscoverResponse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Trust {
    Paired,
    Unpaired,
}

/// Outcome sent in `Ack`. `ok` is sent only after files are on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AckStatus {
    Ok,
    Failed,
}

/// Reason in `Cancel`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CancelReason {
    User,
    Timeout,
    Error,
    Version,
}

/// Reason in `AskResponse` when `accepted` is false.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectReason {
    Declined,
    InsufficientStorage,
    NotAllowed,
    InvalidAsk,
    Busy,
}

/// Media capabilities of the receiver, `media` in DiscoverResponse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Media {
    pub heif: bool,
    /// The device takes an `image` item (section 5.4). Absent means false, as from a build
    /// without images, which never reads it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub image: bool,
}

/// One declared item in `Ask` (section 5.4). Kind-specific rules are checked
/// by the receiver, not by this type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub id: String,
    /// `file`, `dir`, `text`, `url` or `image`. Unknown values are refused with `invalid_ask`.
    pub kind: String,
    #[serde(default, deserialize_with = "non_null", skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, deserialize_with = "non_null", skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, deserialize_with = "non_null", skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// The start of a long `text` item, and empty for a short one, which it would hold whole.
    /// The full text follows in the Data phase, after the accept.
    #[serde(default, deserialize_with = "non_null", skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    #[serde(default, deserialize_with = "non_null", skip_serializing_if = "Option::is_none")]
    pub mtime: Option<i64>,
}

/// Every control message in protocol v1. The `type` tag is the variant name.
///
/// `Chunk` is not here. It is a data frame, read and written with
/// `read_frame` and `write_frame`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Message {
    /// Sender to receiver, first message of every exchange (section 5.2).
    Discover { version: u32 },

    /// Receiver to sender (section 5.3).
    DiscoverResponse {
        version: u32,
        name: String,
        model: String,
        os: Os,
        trust: Trust,
        media: Media,
        accepting: bool,
        /// This device takes keyboard and mouse control from the asking peer now (section
        /// 5.11). Absent means false, as from a build without control.
        #[serde(default, skip_serializing_if = "is_false")]
        control: bool,
    },

    /// Sender to receiver, declares the allow-list (section 5.4).
    Ask {
        transfer_id: String,
        sender_name: String,
        items: Vec<Item>,
        total_size: u64,
        #[serde(default, deserialize_with = "non_null", skip_serializing_if = "Option::is_none")]
        preview_jpeg: Option<String>,
    },

    /// Receiver to sender (section 5.5). `reason` is present only when `accepted` is false.
    AskResponse {
        accepted: bool,
        #[serde(default, deserialize_with = "non_null", skip_serializing_if = "Option::is_none")]
        reason: Option<RejectReason>,
    },

    /// Sender to receiver, starts one declared file item (section 5.6).
    FileStart { item_id: String, size: u64 },

    /// Sender to receiver, after the last data frame (section 5.7).
    Complete { transfer_id: String },

    /// Receiver to sender, after the files are on disk (section 5.8).
    Ack { transfer_id: String, status: AckStatus },

    /// Either side at any time (section 5.9).
    Cancel { reason: CancelReason },

    /// Pairing, initiator to responder (section 5.10).
    PairStart { pake_msg: String, name: String, os: Os },

    /// Pairing, responder to initiator (section 5.10).
    PairMessage { pake_msg: String },

    /// Pairing, both sides, key confirmation (section 5.10).
    PairConfirm { mac: String },

    /// Control, controlling side to controlled side, after `DiscoverResponse` (section 5.11).
    ControlStart {},

    /// Control, controlled side to controlling side (section 5.11). `reason` is present only
    /// when `accepted` is false.
    ControlResponse {
        accepted: bool,
        #[serde(default, deserialize_with = "non_null", skip_serializing_if = "Option::is_none")]
        reason: Option<RejectReason>,
    },
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// One sample for every variant. The exhaustive match in `type_name`
    /// makes a new variant without a sample fail to compile.
    fn samples() -> Vec<Message> {
        vec![
            Message::Discover { version: 1 },
            Message::DiscoverResponse {
                version: 1,
                name: "Eldrova's Mac".into(),
                model: "MacBookPro18,3".into(),
                os: Os::Macos,
                trust: Trust::Paired,
                media: Media { heif: true, image: false },
                accepting: true,
                control: false,
            },
            Message::Ask {
                transfer_id: "3f2c9a1e-7b4d-4c8e-9a10-2d5f6e7a8b9c".into(),
                sender_name: "Eldrova's Mac".into(),
                items: vec![
                    Item {
                        id: "1".into(),
                        kind: "file".into(),
                        path: Some("photos/IMG_0001.jpg".into()),
                        size: Some(2_048),
                        content: None,
                        preview: None,
                        mtime: Some(1_700_000_000),
                    },
                    Item {
                        id: "2".into(),
                        kind: "dir".into(),
                        path: Some("photos/empty".into()),
                        size: None,
                        content: None,
                        preview: None,
                        mtime: None,
                    },
                    Item {
                        id: "3".into(),
                        kind: "text".into(),
                        path: None,
                        size: Some(5),
                        content: None,
                        preview: Some("hello".into()),
                        mtime: None,
                    },
                    Item {
                        id: "4".into(),
                        kind: "url".into(),
                        path: None,
                        size: None,
                        content: Some("https://example.com/".into()),
                        preview: None,
                        mtime: None,
                    },
                ],
                total_size: 2_053,
                preview_jpeg: Some("/9j/4AAQ".into()),
            },
            Message::AskResponse { accepted: true, reason: None },
            Message::AskResponse { accepted: false, reason: Some(RejectReason::Declined) },
            Message::FileStart { item_id: "1".into(), size: 2_048 },
            Message::Complete { transfer_id: "3f2c9a1e-7b4d-4c8e-9a10-2d5f6e7a8b9c".into() },
            Message::Ack {
                transfer_id: "3f2c9a1e-7b4d-4c8e-9a10-2d5f6e7a8b9c".into(),
                status: AckStatus::Ok,
            },
            Message::Cancel { reason: CancelReason::User },
            Message::PairStart { pake_msg: "AQID".into(), name: "Eldrova's Mac".into(), os: Os::Macos },
            Message::PairMessage { pake_msg: "BAUG".into() },
            Message::PairConfirm { mac: "BwgJ".into() },
            Message::ControlStart {},
            Message::ControlResponse { accepted: true, reason: None },
            Message::ControlResponse { accepted: false, reason: Some(RejectReason::NotAllowed) },
        ]
    }

    /// Every wire name in protocol v1, section 5. A new variant needs an entry
    /// here, a sample in `samples`, a golden case and a `type_name` arm.
    const ALL_TYPES: [&str; 11] = [
        "Discover",
        "DiscoverResponse",
        "Ask",
        "AskResponse",
        "FileStart",
        "Complete",
        "Ack",
        "Cancel",
        "PairStart",
        "PairMessage",
        "PairConfirm",
    ];

    /// The wire name of each variant. Exhaustive on purpose.
    fn type_name(message: &Message) -> &'static str {
        match message {
            Message::Discover { .. } => "Discover",
            Message::DiscoverResponse { .. } => "DiscoverResponse",
            Message::Ask { .. } => "Ask",
            Message::AskResponse { .. } => "AskResponse",
            Message::FileStart { .. } => "FileStart",
            Message::Complete { .. } => "Complete",
            Message::Ack { .. } => "Ack",
            Message::Cancel { .. } => "Cancel",
            Message::PairStart { .. } => "PairStart",
            Message::PairMessage { .. } => "PairMessage",
            Message::PairConfirm { .. } => "PairConfirm",
            Message::ControlStart {} => "ControlStart",
            Message::ControlResponse { .. } => "ControlResponse",
        }
    }

    /// Encodes one message as a control frame and returns the raw JSON body.
    fn encode(message: &Message) -> Vec<u8> {
        let mut out = Vec::new();
        write_message(&mut out, message).expect("write_message");
        out
    }

    /// Wraps a JSON body in a frame header, for hand-written input.
    fn frame(body: &[u8]) -> Vec<u8> {
        let mut out = (body.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn every_message_round_trips_with_its_type_tag() {
        let mut seen: Vec<&str> = Vec::new();
        for message in samples() {
            let bytes = encode(&message);
            let json: serde_json::Value = serde_json::from_slice(&bytes[4..]).unwrap();
            assert_eq!(json["type"], type_name(&message), "{message:?}");
            let decoded = read_message(&mut Cursor::new(bytes)).expect("read_message");
            assert_eq!(decoded, message);
            seen.push(type_name(&message));
        }
        for name in ALL_TYPES {
            assert!(seen.contains(&name), "no round-trip sample for {name}");
        }
    }

    #[test]
    fn control_in_discover_response_is_optional_and_left_out_when_false() {
        let base = r#"{"type":"DiscoverResponse","version":1,"name":"M","model":"m","os":"macos","trust":"paired","media":{"heif":true},"accepting":true"#;
        let without = decode_message(format!("{base}}}").as_bytes()).unwrap();
        assert!(matches!(without, Message::DiscoverResponse { control: false, .. }));
        assert!(!String::from_utf8_lossy(&encode(&without)).contains("control"));
        let with = decode_message(format!(r#"{base},"control":true}}"#).as_bytes()).unwrap();
        assert!(matches!(with, Message::DiscoverResponse { control: true, .. }));
        assert!(decode_message(format!(r#"{base},"control":null}}"#).as_bytes()).is_err());
    }

    #[test]
    fn image_in_media_is_optional_and_left_out_when_false() {
        let response = |media: &str| {
            format!(r#"{{"type":"DiscoverResponse","version":1,"name":"M","model":"m","os":"macos","trust":"paired","media":{media},"accepting":true}}"#)
        };
        let old = decode_message(response(r#"{"heif":true}"#).as_bytes()).unwrap();
        assert!(matches!(old, Message::DiscoverResponse { media: Media { image: false, .. }, .. }));
        assert!(!String::from_utf8_lossy(&encode(&old)).contains("image"));
        let new = decode_message(response(r#"{"heif":true,"image":true}"#).as_bytes()).unwrap();
        assert!(matches!(new, Message::DiscoverResponse { media: Media { image: true, .. }, .. }));
        assert!(String::from_utf8_lossy(&encode(&new)).contains(r#""image":true"#));
        assert!(decode_message(response(r#"{"heif":true,"image":null}"#).as_bytes()).is_err());
        // A newer peer's capability this build does not know is no error.
        assert!(decode_message(response(r#"{"heif":true,"video":true}"#).as_bytes()).is_ok());
    }

    #[test]
    fn a_control_response_has_a_reason_only_when_refused() {
        for (body, ok) in [
            (r#"{"type":"ControlResponse","accepted":true}"#, true),
            (r#"{"type":"ControlResponse","accepted":true,"reason":"busy"}"#, false),
            (r#"{"type":"ControlResponse","accepted":false}"#, false),
            (r#"{"type":"ControlResponse","accepted":false,"reason":null}"#, false),
            (r#"{"type":"ControlResponse","accepted":false,"reason":"busy"}"#, true),
        ] {
            assert_eq!(decode_message(body.as_bytes()).is_ok(), ok, "{body}");
        }
        assert!(write_message(&mut Vec::new(), &Message::ControlResponse { accepted: false, reason: None }).is_err());
    }

    #[test]
    fn golden_decode_matches_protocol_md() {
        let cases: Vec<(&str, Message)> = vec![
            (r#"{"type":"Discover","version":1}"#, Message::Discover { version: 1 }),
            (
                r#"{"type":"DiscoverResponse","version":1,"name":"PC","model":"x","os":"windows","trust":"unpaired","media":{"heif":false},"accepting":false}"#,
                Message::DiscoverResponse {
                    version: 1,
                    name: "PC".into(),
                    model: "x".into(),
                    os: Os::Windows,
                    trust: Trust::Unpaired,
                    media: Media { heif: false, image: false },
                    accepting: false,
                    control: false,
                },
            ),
            (
                r#"{"type":"AskResponse","accepted":false,"reason":"insufficient_storage"}"#,
                Message::AskResponse {
                    accepted: false,
                    reason: Some(RejectReason::InsufficientStorage),
                },
            ),
            (
                r#"{"type":"AskResponse","accepted":false,"reason":"not_allowed"}"#,
                Message::AskResponse { accepted: false, reason: Some(RejectReason::NotAllowed) },
            ),
            (
                r#"{"type":"AskResponse","accepted":false,"reason":"invalid_ask"}"#,
                Message::AskResponse { accepted: false, reason: Some(RejectReason::InvalidAsk) },
            ),
            (
                r#"{"type":"Ask","transfer_id":"t","sender_name":"s","items":[{"id":"1","kind":"file","path":"a.txt","size":3,"mtime":-5},{"id":"2","kind":"url","content":"https://example.com/"}],"total_size":3,"preview_jpeg":"/9j/"}"#,
                Message::Ask {
                    transfer_id: "t".into(),
                    sender_name: "s".into(),
                    items: vec![
                        Item {
                            id: "1".into(),
                            kind: "file".into(),
                            path: Some("a.txt".into()),
                            size: Some(3),
                            content: None,
                            preview: None,
                            mtime: Some(-5),
                        },
                        Item {
                            id: "2".into(),
                            kind: "url".into(),
                            path: None,
                            size: None,
                            content: Some("https://example.com/".into()),
                            preview: None,
                            mtime: None,
                        },
                    ],
                    total_size: 3,
                    preview_jpeg: Some("/9j/".into()),
                },
            ),
            (
                r#"{"type":"Ask","transfer_id":"t","sender_name":"s","items":[{"id":"1","kind":"text","size":300,"preview":"The start"}],"total_size":300}"#,
                Message::Ask {
                    transfer_id: "t".into(),
                    sender_name: "s".into(),
                    items: vec![Item {
                        id: "1".into(),
                        kind: "text".into(),
                        path: None,
                        size: Some(300),
                        content: None,
                        preview: Some("The start".into()),
                        mtime: None,
                    }],
                    total_size: 300,
                    preview_jpeg: None,
                },
            ),
            (
                r#"{"type":"AskResponse","accepted":true}"#,
                Message::AskResponse { accepted: true, reason: None },
            ),
            (
                r#"{"type":"Ack","transfer_id":"t","status":"ok"}"#,
                Message::Ack { transfer_id: "t".into(), status: AckStatus::Ok },
            ),
            (
                r#"{"type":"Ack","transfer_id":"t","status":"failed"}"#,
                Message::Ack { transfer_id: "t".into(), status: AckStatus::Failed },
            ),
            (
                r#"{"type":"Cancel","reason":"user"}"#,
                Message::Cancel { reason: CancelReason::User },
            ),
            (
                r#"{"type":"Cancel","reason":"timeout"}"#,
                Message::Cancel { reason: CancelReason::Timeout },
            ),
            (
                r#"{"type":"Cancel","reason":"error"}"#,
                Message::Cancel { reason: CancelReason::Error },
            ),
            (
                r#"{"type":"Cancel","reason":"version"}"#,
                Message::Cancel { reason: CancelReason::Version },
            ),
            (
                r#"{"type":"PairStart","pake_msg":"AQ==","name":"Mac","os":"macos"}"#,
                Message::PairStart { pake_msg: "AQ==".into(), name: "Mac".into(), os: Os::Macos },
            ),
            (r#"{"type":"PairMessage","pake_msg":"AQ=="}"#, Message::PairMessage { pake_msg: "AQ==".into() }),
            (r#"{"type":"PairConfirm","mac":"AQ=="}"#, Message::PairConfirm { mac: "AQ==".into() }),
            (r#"{"type":"ControlStart"}"#, Message::ControlStart {}),
            (
                r#"{"type":"ControlResponse","accepted":false,"reason":"not_allowed"}"#,
                Message::ControlResponse { accepted: false, reason: Some(RejectReason::NotAllowed) },
            ),
            (
                r#"{"type":"Complete","transfer_id":"t"}"#,
                Message::Complete { transfer_id: "t".into() },
            ),
            (
                r#"{"type":"FileStart","item_id":"1","size":0}"#,
                Message::FileStart { item_id: "1".into(), size: 0 },
            ),
        ];
        for name in ALL_TYPES {
            assert!(
                cases.iter().any(|(_, message)| type_name(message) == name),
                "no golden case for {name}"
            );
        }
        for (json, expected) in cases {
            let decoded = read_message(&mut Cursor::new(frame(json.as_bytes())))
                .unwrap_or_else(|err| panic!("{json}: {err}"));
            assert_eq!(decoded, expected, "{json}");
        }
    }

    #[test]
    fn golden_decode_of_os_and_trust_values() {
        for (text, os) in [("macos", Os::Macos), ("windows", Os::Windows)] {
            let json = format!(
                r#"{{"type":"DiscoverResponse","version":1,"name":"n","model":"m","os":"{text}","trust":"paired","media":{{"heif":true}},"accepting":true}}"#
            );
            match read_message(&mut Cursor::new(frame(json.as_bytes()))).unwrap() {
                Message::DiscoverResponse { os: decoded, trust, .. } => {
                    assert_eq!(decoded, os);
                    assert_eq!(trust, Trust::Paired);
                }
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    #[test]
    fn ask_encodes_absent_optional_fields_as_absent() {
        let ask = Message::Ask {
            transfer_id: "t".into(),
            sender_name: "s".into(),
            items: vec![Item {
                id: "1".into(),
                kind: "text".into(),
                path: None,
                size: Some(2),
                content: None,
                preview: Some("hi".into()),
                mtime: None,
            }],
            total_size: 2,
            preview_jpeg: None,
        };
        let json: serde_json::Value = serde_json::from_slice(&encode(&ask)[4..]).unwrap();
        assert!(json.get("preview_jpeg").is_none());
        let item = &json["items"][0];
        assert!(item.get("path").is_none());
        assert!(item.get("content").is_none());
        assert!(item.get("mtime").is_none());
        assert_eq!(item["size"], 2);
        assert_eq!(item["preview"], "hi");
    }

    #[test]
    fn ask_response_omits_reason_when_accepted() {
        let message = Message::AskResponse { accepted: true, reason: None };
        let json: serde_json::Value = serde_json::from_slice(&encode(&message)[4..]).unwrap();
        assert!(json.get("reason").is_none());
    }

    #[test]
    fn unknown_fields_in_known_messages_are_ignored() {
        let json = br#"{"type":"Discover","version":1,"future_field":[1,2,3]}"#;
        let decoded = read_message(&mut Cursor::new(frame(json))).unwrap();
        assert_eq!(decoded, Message::Discover { version: 1 });
    }

    #[test]
    fn unknown_message_type_is_an_error_not_a_panic() {
        let json = br#"{"type":"Teleport","version":1}"#;
        assert!(matches!(
            read_message(&mut Cursor::new(frame(json))),
            Err(WireError::Json(_))
        ));
    }

    #[test]
    fn missing_type_and_non_object_bodies_are_errors() {
        for body in [&br#"{"version":1}"#[..], br#"[]"#, br#""Discover""#, br#"42"#] {
            assert!(
                matches!(read_message(&mut Cursor::new(frame(body))), Err(WireError::Json(_))),
                "{}",
                String::from_utf8_lossy(body)
            );
        }
    }

    #[test]
    fn invalid_utf8_body_is_an_error() {
        let body = [b'{', 0xFF, 0xFE, b'}'];
        assert!(matches!(
            read_message(&mut Cursor::new(frame(&body))),
            Err(WireError::Json(_))
        ));
    }

    #[test]
    fn null_optional_field_is_rejected() {
        let cases: [&[u8]; 5] = [
            br#"{"type":"AskResponse","accepted":false,"reason":null}"#,
            br#"{"type":"Ask","transfer_id":"t","sender_name":"s","items":[{"id":"1","kind":"text","size":1,"preview":null}],"total_size":1}"#,
            br#"{"type":"Ask","transfer_id":"t","sender_name":"s","items":[],"total_size":0,"preview_jpeg":null}"#,
            br#"{"type":"Ask","transfer_id":"t","sender_name":"s","items":[{"id":"1","kind":"file","size":null}],"total_size":0}"#,
            br#"{"type":"Ask","transfer_id":"t","sender_name":"s","items":[{"id":"1","kind":"file","mtime":null}],"total_size":0}"#,
        ];
        for body in cases {
            assert!(
                matches!(read_message(&mut Cursor::new(frame(body))), Err(WireError::Json(_))),
                "{}",
                String::from_utf8_lossy(body)
            );
        }
    }

    #[test]
    fn null_required_field_and_wrong_enum_value_are_rejected() {
        let cases: [&[u8]; 3] = [
            br#"{"type":"Discover","version":null}"#,
            br#"{"type":"Ack","transfer_id":"t","status":"maybe"}"#,
            br#"{"type":"DiscoverResponse","version":1,"name":"n","model":"m","os":"linux","trust":"paired","media":{"heif":true},"accepting":true}"#,
        ];
        for body in cases {
            assert!(
                matches!(read_message(&mut Cursor::new(frame(body))), Err(WireError::Json(_))),
                "{}",
                String::from_utf8_lossy(body)
            );
        }
    }

    #[test]
    fn oversize_control_frame_is_refused_before_the_body_is_read() {
        // Header claims 1 MiB + 1 and the body is absent. Reading the body
        // would give an I/O error, so FrameTooLarge proves nothing was read.
        let mut cursor = Cursor::new((MAX_FRAME_LEN + 1).to_be_bytes().to_vec());
        match read_frame(&mut cursor) {
            Err(WireError::FrameTooLarge(len)) => assert_eq!(len, u64::from(MAX_FRAME_LEN) + 1),
            other => panic!("expected FrameTooLarge, got {other:?}"),
        }
        assert_eq!(cursor.position(), 4);
    }

    #[test]
    fn zero_length_frame_is_refused_on_read_and_write() {
        let mut cursor = Cursor::new(0u32.to_be_bytes().to_vec());
        assert!(matches!(read_frame(&mut cursor), Err(WireError::EmptyFrame)));

        let mut out = Vec::new();
        assert!(matches!(write_frame(&mut out, &[]), Err(WireError::EmptyFrame)));
        assert!(out.is_empty());
    }

    #[test]
    fn largest_frame_is_accepted_and_one_more_byte_is_refused() {
        let body = vec![0xA5u8; MAX_FRAME_LEN as usize];
        let mut out = Vec::new();
        write_frame(&mut out, &body).expect("1 MiB is allowed");
        assert_eq!(read_frame(&mut Cursor::new(out)).unwrap(), body);

        let too_big = vec![0u8; MAX_FRAME_LEN as usize + 1];
        let mut out = Vec::new();
        assert!(matches!(
            write_frame(&mut out, &too_big),
            Err(WireError::FrameTooLarge(_))
        ));
        assert!(out.is_empty(), "a refused write leaves the writer empty");
    }

    #[test]
    fn chunk_round_trips_raw_bytes_without_an_envelope() {
        let chunk = [0x00u8, 0xFF, 0xFE, b'{', b'}', 0x80];
        let mut out = Vec::new();
        write_frame(&mut out, &chunk).unwrap();
        assert_eq!(&out[4..], &chunk);
        assert_eq!(read_frame(&mut Cursor::new(out)).unwrap(), chunk);
    }

    #[test]
    fn truncated_body_is_an_io_error() {
        let mut bytes = 10u32.to_be_bytes().to_vec();
        bytes.extend_from_slice(b"{}");
        assert!(matches!(
            read_frame(&mut Cursor::new(bytes)),
            Err(WireError::Io(_))
        ));
    }

    #[test]
    fn several_frames_read_back_in_order() {
        let mut out = Vec::new();
        write_message(&mut out, &Message::Discover { version: 1 }).unwrap();
        write_frame(&mut out, b"data").unwrap();
        write_message(&mut out, &Message::Cancel { reason: CancelReason::User }).unwrap();
        let mut cursor = Cursor::new(out);
        assert_eq!(read_message(&mut cursor).unwrap(), Message::Discover { version: 1 });
        assert_eq!(read_frame(&mut cursor).unwrap(), b"data");
        assert_eq!(
            read_message(&mut cursor).unwrap(),
            Message::Cancel { reason: CancelReason::User }
        );
    }

    /// Takes at most `step` bytes per call, across slices, so every split of a frame shows up.
    struct Trickle {
        out: Vec<u8>,
        step: usize,
    }

    impl Write for Trickle {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let take = buf.len().min(self.step);
            self.out.extend_from_slice(&buf[..take]);
            Ok(take)
        }

        fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
            let mut taken = 0;
            for buf in bufs {
                let take = buf.len().min(self.step - taken);
                self.out.extend_from_slice(&buf[..take]);
                taken += take;
                if taken == self.step {
                    break;
                }
            }
            Ok(taken)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_frame_written_in_any_pieces_reads_back_whole() {
        let body: Vec<u8> = (0..300u32).map(|n| n as u8).collect();
        let mut whole = Vec::new();
        write_frame(&mut whole, &body).unwrap();
        for step in [1, 2, 3, 4, 5, 7, 299, 303, 304, 1000] {
            let mut writer = Trickle { out: Vec::new(), step };
            write_frame(&mut writer, &body).unwrap();
            assert_eq!(writer.out, whole, "step {step}");
        }
    }

    #[test]
    fn a_reused_frame_buffer_holds_only_the_last_frame() {
        let mut out = Vec::new();
        write_frame(&mut out, b"a longer first frame").unwrap();
        write_frame(&mut out, b"short").unwrap();
        out.extend_from_slice(&[0, 0, 0, 9, b'c', b'u', b't']);
        let mut cursor = Cursor::new(out);
        let mut body = Vec::new();
        read_frame_into(&mut cursor, &mut body).unwrap();
        assert_eq!(body, b"a longer first frame");
        read_frame_into(&mut cursor, &mut body).unwrap();
        assert_eq!(body, b"short");
        assert!(matches!(read_frame_into(&mut cursor, &mut body), Err(WireError::Io(_))));
        assert!(body.is_empty(), "a failed read left {body:?}");
    }

    #[test]
    fn a_refused_frame_leaves_the_buffer_empty() {
        let mut body = b"old".to_vec();
        let empty = [0u8, 0, 0, 0];
        assert!(matches!(read_frame_into(&mut empty.as_slice(), &mut body), Err(WireError::EmptyFrame)));
        assert!(body.is_empty());
        body.extend_from_slice(b"old");
        let oversize = (MAX_FRAME_LEN + 1).to_be_bytes();
        assert!(matches!(
            read_frame_into(&mut oversize.as_slice(), &mut body),
            Err(WireError::FrameTooLarge(_))
        ));
        assert!(body.is_empty());
    }

    #[test]
    fn ask_response_reason_must_match_accepted() {
        for body in [
            br#"{"type":"AskResponse","accepted":true,"reason":"declined"}"#.as_slice(),
            br#"{"type":"AskResponse","accepted":false}"#.as_slice(),
        ] {
            let mut framed = Vec::new();
            write_frame(&mut framed, body).expect("frame");
            let result = read_message(&mut framed.as_slice());
            assert!(matches!(result, Err(WireError::InvalidMessage(_))), "{result:?}");
        }

        let bad = Message::AskResponse { accepted: true, reason: Some(RejectReason::Declined) };
        let mut sink = Vec::new();
        assert!(matches!(write_message(&mut sink, &bad), Err(WireError::InvalidMessage(_))));
        assert!(sink.is_empty(), "a refused message must not reach the writer");
    }

    #[test]
    fn a_url_with_a_format_character_is_invalid() {
        let edges = [
            (0xAD, 0xAD),
            (0x600, 0x605),
            (0x61C, 0x61C),
            (0x6DD, 0x6DD),
            (0x70F, 0x70F),
            (0x890, 0x891),
            (0x8E2, 0x8E2),
            (0x180E, 0x180E),
            (0x200B, 0x200F),
            (0x202A, 0x202E),
            (0x2060, 0x2064),
            (0x2066, 0x206F),
            (0xFEFF, 0xFEFF),
            (0xFFF9, 0xFFFB),
            (0x110BD, 0x110BD),
            (0x110CD, 0x110CD),
            (0x13430, 0x1343F),
            (0x1BCA0, 0x1BCA3),
            (0x1D173, 0x1D17A),
            (0xE0001, 0xE0001),
            (0xE0020, 0xE007F),
        ];
        let url = |code: u32| format!("https://example.com/a{}b", char::from_u32(code).unwrap());
        for (first, last) in edges {
            for code in [first, last] {
                assert!(!is_valid_url(&url(code)), "U+{code:04X}");
            }
            assert!(!is_format_char(char::from_u32(first - 1).unwrap()), "U+{:04X}", first - 1);
            assert!(!is_format_char(char::from_u32(last + 1).unwrap()), "U+{:04X}", last + 1);
        }
        // Reads as example.com/exe.txt, and is a link to example.com/txt.exe.
        assert!(!is_valid_url("https://example.com/\u{202E}txt.exe"));
        assert!(!is_valid_url("https://exam\u{200B}ple.com/"));
    }

    #[test]
    fn only_web_urls_with_a_host_are_valid() {
        let longest = format!("http://{}", "a".repeat(MAX_URL_LEN - 7));
        let valid = [
            "http://example.com",
            "https://example.com/a?b=c#d",
            "HTTPS://example.com",
            "https://tr.wikipedia.org/wiki/T\u{fc}rkiye",
            "http://192.168.1.2:8080/",
            "http://example.com:80/",
            "http://[::1]:8080/",
            "https://example.com/a@b",
            "https://example.com/?to=a@b.example",
            longest.as_str(),
        ];
        for url in valid {
            assert!(is_valid_url(url), "{url}");
        }
        let too_long = format!("{longest}a");
        let invalid = [
            "",
            "example.com",
            "ftp://example.com/a",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "javascript://example.com/%0aalert(1)",
            "data:text/html,hello",
            "http:example.com",
            "http://",
            "http:///etc/passwd",
            "http://?a",
            "http://#a",
            "http://@/",
            "http://:80",
            "http://:80/",
            "https://:443/x",
            "http://user:pw@/",
            "http://:@",
            "http://[]/",
            "http://\\",
            "http://\\\\/",
            "http://user:pw@example.com/",
            "https://good.example@evil.example/",
            "https://good.example\\@evil.example/",
            "https://accounts.example.com\\login@evil.example/",
            "https://good.example\\path",
            "https://example.com/a\\b",
            "https://accounts.example.com\u{2215}login.evil.example",
            "https://accounts.example.com\u{2044}login.evil.example",
            "https://\u{430}pple.com/",
            "https://t\u{fc}rkiye.example/",
            " http://example.com",
            "https://example.com/a b",
            "https://example.com/\nhttps://other.example",
            "https://example.com\u{0}",
            too_long.as_str(),
        ];
        for url in invalid {
            assert!(!is_valid_url(url), "{url:?}");
        }
    }

    #[test]
    fn a_data_break_reads_as_an_empty_frame_and_a_control_frame_follows_it() {
        let mut stream = Vec::new();
        write_data_break(&mut stream).unwrap();
        write_message(&mut stream, &Message::Cancel { reason: CancelReason::User }).unwrap();
        assert_eq!(&stream[..4], &[0, 0, 0, 0]);

        let mut reader = Cursor::new(stream);
        assert!(matches!(read_frame(&mut reader), Err(WireError::EmptyFrame)));
        assert_eq!(reader.position(), 4);
        assert_eq!(read_message(&mut reader).unwrap(), Message::Cancel { reason: CancelReason::User });
    }

    #[test]
    fn every_message_but_ask_fits_the_control_limit_at_its_field_limits() {
        // A control character takes 6 bytes in JSON, the most any character takes.
        let name = "\u{1}".repeat(255);
        let base64_32 = "A".repeat(44);
        let uuid = "123e4567-e89b-42d3-a456-426614174000".to_owned();
        let largest = [
            Message::Discover { version: u32::MAX },
            Message::DiscoverResponse {
                version: u32::MAX,
                name: name.clone(),
                model: name.clone(),
                os: Os::Windows,
                trust: Trust::Unpaired,
                media: Media { heif: false, image: false },
                accepting: false,
                control: false,
            },
            Message::AskResponse { accepted: false, reason: Some(RejectReason::InsufficientStorage) },
            Message::FileStart { item_id: "\u{1}".repeat(32), size: u64::MAX },
            Message::Complete { transfer_id: uuid.clone() },
            Message::Ack { transfer_id: uuid, status: AckStatus::Failed },
            Message::Cancel { reason: CancelReason::Version },
            Message::PairStart { pake_msg: base64_32.clone(), name, os: Os::Windows },
            Message::PairMessage { pake_msg: base64_32.clone() },
            Message::PairConfirm { mac: base64_32 },
            Message::ControlResponse { accepted: false, reason: Some(RejectReason::InsufficientStorage) },
        ];
        for message in largest {
            let len = encode(&message).len();
            assert!(len <= MAX_CONTROL_LEN as usize, "{} takes {len} bytes", type_name(&message));
        }
    }

    #[test]
    fn a_control_frame_past_its_limit_is_refused_before_the_body_is_read() {
        let mut cursor = Cursor::new((MAX_CONTROL_LEN + 1).to_be_bytes().to_vec());
        assert!(matches!(read_control(&mut cursor), Err(WireError::FrameTooLarge(_))));
        assert_eq!(cursor.position(), 4);

        let body = vec![b' '; MAX_CONTROL_LEN as usize];
        let mut out = Vec::new();
        write_frame(&mut out, &body).unwrap();
        assert!(matches!(read_control(&mut Cursor::new(out)), Err(WireError::Json(_))), "the limit itself is read");
        let mut cursor = Cursor::new((MAX_FRAME_LEN + 1).to_be_bytes().to_vec());
        assert!(matches!(read_frame_up_to(&mut cursor, u32::MAX), Err(WireError::FrameTooLarge(_))));
    }
}
