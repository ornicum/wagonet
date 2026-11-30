#![warn(missing_docs)]

//! wagonet - General-purpose async Rust library for request/response services
//! over TCP/TLS with a compact binary protocol.
//!
//! ## Architecture
//!
//! See [docs/architecture.md](https://github.com/ornicum/wagonet/blob/main/docs/architecture.md)
//! for component diagrams, state machines, sequence diagrams, and security analysis.
//!
//! ## Features
//!
//! - TCP and TLS transports with a custom binary protocol
//! - **Mandatory ACK flow control** on every frame boundary — neither side streams a payload
//!   until the receiver has validated the declared `data_size` and acknowledged readiness
//! - High-level `Server` framework (`Server` + `ProtocolCommandHandler`) as the primary API,
//!   plus a transport-level API for full control over the socket lifecycle
//! - Matching plain-TCP and TLS variants of every type (`ClientTL`/`ClientTLS`,
//!   `ServerTL`/`ServerTLS`) with the same API
//! - Application-level ping keep-alive, optional OS-level TCP keep-alive, and no-answer
//!   (fire-and-forget) mode
//! - Per-connection deadlines and a buffer limit validated before allocation — every field
//!   and default is documented in [`timeout_config`]
//! - Secure TLS defaults: certificate validation on, minimum protocol version pinned
//!   (see `SECURITY.md` for the threat model and platform requirements)
//! - Clients implement `Clone`; clones share the connection and ping task
//!
//! ## Quick Start
//!
//! Server — implement [`ProtocolCommandHandler`], register a factory, run.
//! The factory is invoked once per connection, so handler state is private to
//! that connection.
//!
//! ```rust,no_run
//! use async_trait::async_trait;
//! use wagonet::protocol_structs::ResponseStatus;
//! use wagonet::{ProtocolCommandHandler, Result, Server};
//!
//! struct EchoHandler;
//!
//! #[async_trait]
//! impl ProtocolCommandHandler for EchoHandler {
//!     // `command == 0` is the keep-alive ping: the transport answers it
//!     // automatically, so it never reaches this method.
//!     async fn run(&mut self, command: u32, data: Vec<u8>) -> Result<(ResponseStatus, Vec<u8>)> {
//!         match command {
//!             1 => Ok((ResponseStatus::Ok, data)), // echo the payload back
//!             _ => Err(format!("unknown command: {command}").into()),
//!         }
//!     }
//! }
//!
//! #[tokio::main]
//! async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
//!     let mut server = Server::new("127.0.0.1:8080".to_string(), 10 * 1024 * 1024);
//!     server.set_protocol_command_handler_factory(|| Box::new(EchoHandler));
//!     server.run().await
//! }
//! ```
//!
//! Client — connect and call. Requests reuse the same connection.
//!
//! ```rust,no_run
//! use wagonet::ClientTL;
//!
//! #[tokio::main]
//! async fn main() -> wagonet::Result<()> {
//!     let mut client = ClientTL::new("127.0.0.1:8080".to_string());
//!
//!     // Application-level keep-alive: a background task pings the server so an
//!     // idle connection is not dropped by its `read_header` timeout. This is
//!     // unrelated to OS-level TCP keep-alive, which is configured separately.
//!     client.set_keep_alive(true).await;
//!
//!     let response = client.handle_message(1, b"hello").await?;
//!     println!("Response: {}", String::from_utf8_lossy(&response));
//!
//!     client.disconnect().await
//! }
//! ```
//!
//! Timeouts, buffer limits and TLS are all configurable: see [`timeout_config`]
//! for the per-connection deadlines and [`ClientTLS`] for the encrypted client.
//! `README.md` documents the wire protocol, the status codes and the remaining
//! examples.
//!
//! ## Minimum TLS environment
//!
//! wagonet relies on the platform TLS stack (`native-tls` / system OpenSSL via
//! `tokio-native-tls`); it does not vendor a TLS implementation. The minimum
//! protocol version is pinned to TLS 1.2 on both the client connector and the
//! server acceptor, while cipher-suite policy follows the platform. Supported
//! OpenSSL versions, the caller's responsibilities and the full threat model are
//! in `SECURITY.md`.
use thiserror::Error;

/// Unified error type for wagonet operations.

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum Error {
    /// I/O error (socket, TLS stream, etc.).
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Tokio timeout elapsed.
    #[error("Timeout: {0}")]
    Timeout(String),

    /// TLS error during handshake or I/O.
    #[error("TLS error: {0}")]
    Tls(#[from] native_tls::Error),

    /// Protocol error (malformed header, unexpected data).
    #[error("Protocol error: {0}")]
    Protocol(String),

    /// Buffer size exceeded configured limit.
    #[error("Buffer overflow: expected {expected}, limit {limit}")]
    BufferOverflow {
        /// Declared `data_size` that exceeded the configured limit.
        expected: usize,
        /// Configured `max_buffer_size` limit in bytes.
        limit: usize,
    },

    /// Connection not established.
    #[error("Not connected")]
    NotConnected,

    /// Peer closed the connection at a frame boundary.
    /// This is a normal disconnect, not an error condition.
    #[error("connection closed by peer")]
    ConnectionClosed,

    /// Peer closed the connection in the middle of a frame
    /// (process crash, network cut, or protocol desync).
    #[error("connection closed by peer mid-frame: received {received} of {expected} bytes")]
    ConnectionClosedMidFrame {
        /// Bytes received before the peer closed the connection.
        received: usize,
        /// Bytes expected for the incomplete frame.
        expected: usize,
    },

    /// Response status indicates an error.
    #[error("Response error: status {status}")]
    ResponseError {
        /// Response status byte that indicates the error.
        status: u8,
    },

    /// Invalid configuration.
    #[error("Invalid config: {0}")]
    Config(String),

    /// Other errors.
    #[error(transparent)]
    Other(#[from] Box<dyn std::error::Error + Send + Sync>),

    /// Generic error message.
    #[error("{0}")]
    Msg(String),
}

impl From<&str> for Error {
    fn from(s: &str) -> Self {
        Error::Msg(s.to_string())
    }
}

impl From<String> for Error {
    fn from(s: String) -> Self {
        Error::Msg(s)
    }
}

impl From<tokio::time::error::Elapsed> for Error {
    fn from(_: tokio::time::error::Elapsed) -> Self {
        Error::Timeout("operation timed out".to_string())
    }
}
impl Error {
    /// Returns `true` when the error means "the peer went away"
    /// (normal disconnect or crash) rather than a bug, timeout,
    /// or protocol violation. Useful for choosing the log level.
    pub fn is_disconnect(&self) -> bool {
        matches!(
            self,
            Error::ConnectionClosed | Error::ConnectionClosedMidFrame { .. }
        )
    }
}

/// Result type alias for wagonet operations.
pub type Result<T, E = Error> = std::result::Result<T, E>;

pub mod client_tl;
pub mod client_tls;
mod common;
mod connection_handler;
pub mod ping;
pub mod protocol_command_handler;
mod protocol_handler;
pub mod protocol_structs;
mod request_header;
mod response_header;
pub mod server;
pub mod server_tl;
pub mod server_tls;
pub mod timeout_config;
pub mod transport;

pub use timeout_config::{
    DEFAULT_CONNECT_RETRY_DELAY, DEFAULT_CONNECT_TIMEOUT, DEFAULT_KEEP_ALIVE_INTERVAL,
    DEFAULT_KEEP_ALIVE_TIME, DEFAULT_MAX_CONNECT_RETRIES, DEFAULT_PING_INTERVAL,
    DEFAULT_READ_ACK_TIMEOUT, DEFAULT_READ_DATA_TIMEOUT, DEFAULT_READ_HEADER_TIMEOUT,
    DEFAULT_WRITE_TIMEOUT, KeepAliveConfig, PING_CLAMP_HALVE_DIVISOR, PING_CLAMP_HALVE_THRESHOLD,
    PING_CLAMP_SUBTRACTION, TimeoutConfig,
};

pub use client_tl::ClientTL;
pub use client_tls::ClientTLS;
pub use server_tl::ServerTL;
pub use server_tls::ServerTLS;

// High-level server framework
pub use protocol_command_handler::ProtocolCommandHandler;
pub use protocol_structs::ResponseStatus;
pub use server::Server;
