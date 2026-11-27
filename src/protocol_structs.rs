//! Protocol command codes and response status codes for the wagonet wire protocol.
//!
//! Defines `Command` (currently only `Ping` for keep-alive) and `ResponseStatus`
//! (0–13), plus the `ToBytes`/`FromBytes` serialization traits used by
//! `RequestHeader` and `ResponseHeader`.
use strum_macros::{Display, FromRepr};

/// Protocol command codes.
///
/// This enum is non-exhaustive: additional command codes may be added in
/// future releases without a breaking change. External `match` statements
/// must include a catch-all arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
#[repr(u32)]
pub enum Command {
    /// Ping command (empty request/response for keep-alive).
    Ping = 0,
}

impl From<Command> for u32 {
    fn from(cmd: Command) -> Self {
        cmd as u32
    }
}

/// Response status codes.
///
/// This enum is non-exhaustive: additional status codes may be added in
/// future releases without a breaking change. External `match` statements
/// must include a catch-all arm.
#[derive(Debug, Display, Clone, Copy, FromRepr, PartialEq)]
#[non_exhaustive]
#[repr(u8)]
pub enum ResponseStatus {
    /// Unknown or unmapped response status.
    #[strum(serialize = "Unknown error")]
    Unknown = 0,
    /// Success; also the ACK "ready" value.
    #[strum(serialize = "No error")]
    Ok = 1,
    /// Success; close the connection after this response.
    #[strum(serialize = "Finish")]
    Finish = 2,
    /// Application error; connection stays open.
    #[strum(serialize = "Error")]
    Error = 3,
    /// Database error (application-defined).
    #[strum(serialize = "Database error")]
    DatabaseError = 4,
    /// Invalid command (application-defined).
    #[strum(serialize = "Invalid command")]
    InvalidCommand = 5,
    /// Invalid data (application-defined).
    #[strum(serialize = "Invalid data")]
    InvalidData = 6,
    /// Declared size exceeds `max_buffer_size`.
    #[strum(serialize = "Invalid data size")]
    InvalidDataSize = 7,
    /// Invalid data format (application-defined).
    #[strum(serialize = "Invalid data format")]
    InvalidDataFormat = 8,
    /// Invalid data value (application-defined).
    #[strum(serialize = "Invalid data value")]
    InvalidDataValue = 9,
    /// Invalid domain (application-defined).
    #[strum(serialize = "Invalid domain")]
    InvalidDomain = 10,
    /// Invalid request (application-defined).
    #[strum(serialize = "Invalid request")]
    InvalidRequest = 11,
    /// Invalid response (application-defined).
    #[strum(serialize = "Invalid response")]
    InvalidResponse = 12,
    /// Invalid signature (application-defined).
    #[strum(serialize = "Invalid signature")]
    InvalidSignature = 13,
}

impl From<ResponseStatus> for u8 {
    fn from(value: ResponseStatus) -> Self {
        value as u8
    }
}

impl From<ResponseStatus> for u32 {
    fn from(value: ResponseStatus) -> Self {
        value as u32
    }
}

impl From<u8> for ResponseStatus {
    fn from(value: u8) -> Self {
        Self::from_repr(value).unwrap_or(Self::Unknown)
    }
}

impl From<u32> for ResponseStatus {
    fn from(status: u32) -> Self {
        Self::from_repr(status as u8).unwrap_or(Self::Unknown)
    }
}

/// Serialization trait for converting a value to its byte representation.
///
/// Implemented by `RequestHeader` and `ResponseHeader` for wire encoding.
pub trait ToBytes {
    /// Convert `self` into a `Vec<u8>` suitable for transmission.
    fn to_bytes(&self) -> Vec<u8>;
}

/// Deserialization trait for converting bytes back into a value.
///
/// Implemented by `RequestHeader` and `ResponseHeader` for wire decoding.
pub trait FromBytes {
    /// Reconstruct a value from its byte representation.
    fn from_bytes(bytes: &[u8]) -> Self;
}
