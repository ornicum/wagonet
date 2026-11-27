#![warn(missing_docs)]

//! wagonet - High-performance async TCP/TLS transport library with custom protocol.
//!
//! ## Architecture
//!
//! See [docs/architecture.md](https://github.com/ornicum/wagonet/blob/main/docs/architecture.md)
//! for component diagrams, state machines, sequence diagrams, and security analysis.
//!
//! ## Features
//!
//! - TCP and TLS transports with custom binary protocol
//! - Configurable timeouts (connect, connect_total, read_header, read_ack, read_data, write,
//!   ping_write, ping_interval)
//! - **Mandatory ACK flow control** on every frame boundary — neither side streams a payload
//!   until the receiver has validated the declared `data_size` and acknowledged readiness.
//! - **TCP keep-alive** via socket2 (configurable idle time, probe interval)
//! - Application-level ping keep-alive (periodic empty requests to prevent server timeout)
//! - Secure TLS defaults (certificate validation enabled by default, minimum TLS 1.2 pinned)
//! - Symmetric client/server logic
//! - No-answer mode for fire-and-forget commands
//! - Configurable buffer limits (10 MiB default)
//! - High-level `Server` framework (`Server` + `ProtocolCommandHandler`) as the primary API
//! - Clients implement `Clone`; clones share the connection and ping task
//!
//! ## Quick Start
//!
//! ```rust,no_run
//! use wagonet::{ClientTL, timeout_config::{TimeoutConfig, KeepAliveConfig}};
//! use std::time::Duration;
//!
//! #[tokio::main]
//! async fn main() -> wagonet::Result<()> {
//!     let mut client = ClientTL::new("127.0.0.1:8080".to_string());
//!     client.set_keep_alive(true).await;
//!     client.set_timeout_config(TimeoutConfig {
//!         keep_alive: Some(KeepAliveConfig {
//!             time: std::time::Duration::from_secs(60),
//!             interval: std::time::Duration::from_secs(15),
//!         }),
//!         ..Default::default()
//!     }).await?;
//!
//!     let response = client.handle_message(1, b"hello").await?;
//!     println!("Response: {:?}", response);
//!     Ok(())
//! }
//! ```
//!
//! ## Minimum TLS environment
//!
//! wagonet relies on the platform TLS stack (`native-tls` / system OpenSSL via `tokio-native-tls`); it does not vendor a TLS implementation. Minimum supported OpenSSL is **3.0.x / 1.1.1w+**. The minimum TLS version is pinned to **1.2** on both the client connector and the server acceptor; cipher-suite selection follows platform defaults (native-tls exposes no cipher API). A rustls migration is out of scope for 0.x (audit SM-07).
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
