//! TLS server handler for a single connection.
//!
//! Same API as `ServerTL` but operates over a TLS stream.
//! The caller is responsible for the TLS handshake (via `tokio-native-tls` or similar).

use async_trait::async_trait;
use std::pin::Pin;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tracing::warn;

use crate::Error;
use crate::Result;
use crate::common::DEFAULT_MAX_BUFFER_SIZE;
use crate::protocol_structs::Command;
use crate::request_header::RequestHeader;
use crate::response_header::ResponseHeader;
use crate::timeout_config::TimeoutConfig;

/// Combined trait for TLS streams that implement AsyncRead + AsyncWrite + Unpin + Send.
pub trait TlsStreamTrait: AsyncRead + AsyncWrite + Unpin + Send {}

impl<T> TlsStreamTrait for T where T: AsyncRead + AsyncWrite + Unpin + Send {}

/// TLS server handler for a single connection.
///
/// Same API as `ServerTL` but operates over a TLS stream.
/// The caller is responsible for the TLS handshake (via `tokio-native-tls` or similar).
pub struct ServerTLS<'a> {
    tls_stream: Pin<Box<dyn TlsStreamTrait + 'a>>,
    buffer: Vec<u8>,
    max_buffer_size: usize,
    timeout_config: TimeoutConfig,
}

impl<'a> ServerTLS<'a> {
    /// Create a new TLS server handler from a TLS stream.
    /// Accepts any stream implementing `AsyncRead + AsyncWrite + Unpin + Send`.
    pub fn new<S>(tls_stream: S) -> Self
    where
        S: TlsStreamTrait + 'a,
    {
        Self {
            tls_stream: Box::pin(tls_stream),
            buffer: Vec::with_capacity(DEFAULT_MAX_BUFFER_SIZE),
            max_buffer_size: DEFAULT_MAX_BUFFER_SIZE,
            timeout_config: TimeoutConfig::default(),
        }
    }

    /// Set maximum buffer size for incoming request data (default: 10 MiB).
    /// Values <= 0 reset to default.
    ///
    /// The buffer is reserved in a single allocation when this is called.
    /// The limit is committed only after a successful reservation; on `Err`
    /// the previous limit stays active and the buffer capacity is unchanged
    /// (`try_reserve` leaves the `Vec` untouched on failure). Therefore every
    /// later `resize` within the committed limit is served from reserved
    /// capacity and cannot allocate.
    ///
    /// Returns `Err(Error::Config)` when the reservation cannot be satisfied,
    /// leaving the object in its previous state.
    pub fn set_max_buffer_size(&mut self, buffer_size: usize) -> Result<()> {
        let limit = if buffer_size > 0 {
            buffer_size
        } else {
            DEFAULT_MAX_BUFFER_SIZE
        };
        let additional = limit.saturating_sub(self.buffer.len());
        if let Err(e) = self.buffer.try_reserve(additional) {
            return Err(crate::Error::Config(format!(
                "max_buffer_size {limit} cannot be reserved on this system: {e}"
            )));
        }
        self.max_buffer_size = limit;
        Ok(())
    }

    /// Set timeout configuration (read_header, read_ack, read_data, write).
    ///
    /// Returns `Error::Config` when [`TimeoutConfig::validate_server`] rejects
    /// the configuration, in which case the previous configuration stays in
    /// effect. The client-only `ping_interval < read_header` invariant is not
    /// enforced here: a server never sends pings, it only replies to them.
    pub fn set_timeout_config(&mut self, timeout_config: TimeoutConfig) -> Result<()> {
        timeout_config.validate_server()?;
        self.timeout_config = timeout_config;
        Ok(())
    }

    /// Read a command header from the client.
    /// Returns `Some((command, data_size))` for regular commands where `data_size` is the payload size.
    /// For Ping command (command=0, data_size=0), sends a 1-byte OK response and returns `Ok(None)`.
    /// If Ping command has data_size != 0, returns an error (protocol violation).
    /// The caller can use `if let Some((cmd, sz)) = server.read_command().await?` to handle regular commands.
    pub async fn read_command(&mut self) -> Result<Option<(u32, usize)>> {
        self.buffer.resize(RequestHeader::encoded_len(), 0);

        match tokio::time::timeout(
            self.timeout_config.read_header,
            crate::common::read_exact_or_closed(&mut self.tls_stream, &mut self.buffer),
        )
        .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                if !e.is_disconnect() {
                    warn!("Receiving request header error: {e}");
                }
                return Err(e);
            }
            Err(_) => {
                warn!("Request header receive timeout");
                return Err("Timeout waiting for request header".into());
            }
        }

        let req_header = RequestHeader::decode(&mut self.buffer.as_slice(), self.max_buffer_size)?;
        self.buffer.clear();
        let data_size = req_header.data_size as usize;

        // Handle Ping command specially: empty request, 1-byte OK response, no payload.
        // Ping must have data_size=0, otherwise it's a protocol violation.
        if req_header.command == Command::Ping.into() {
            if data_size != 0 {
                self.send_response_header(7, 0, true, self.timeout_config.ping_write)
                    .await?;
                return Err(Error::Protocol("Ping must have data_size=0".into()));
            }
            // Send 1-byte response: status=Ok(1), data_size=0 (default encoding)
            self.send_response_header(1, 0, true, self.timeout_config.ping_write)
                .await?;
            return Ok(None);
        }

        if data_size > self.max_buffer_size {
            self.send_response_header(7, 0, true, self.timeout_config.write)
                .await?;
            warn!("Request rejected: data size exceeds max buffer size");
            return Err("Data size exceeds maximum allowed buffer size".into());
        }
        self.send_response_header(1, 0, true, self.timeout_config.write)
            .await?;
        Ok(Some((req_header.command, req_header.data_size as usize)))
    }

    async fn send_response_header(
        &mut self,
        status: u8,
        data_size: u32,
        is_default: bool,
        timeout: Duration,
    ) -> Result<()> {
        self.buffer.clear();
        let res_header = ResponseHeader::new(status, data_size);
        res_header.encode(&mut self.buffer, is_default)?;

        match tokio::time::timeout(timeout, self.tls_stream.write_all(&self.buffer)).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                warn!("Sending response header error: {e}");
                return Err(e.into());
            }
            Err(_) => {
                warn!("Sending response header timeout");
                return Err("Sending response header timeout".into());
            }
        }

        self.tls_stream.flush().await?;
        self.buffer.clear();
        Ok(())
    }

    /// Receive the client's 1-byte ACK that gates the response payload.
    ///
    /// Uses the dedicated `read_ack` deadline (5 s by default) rather than
    /// `read_header`: the ACK carries no payload and is emitted by the client as
    /// soon as it has validated the declared size, so a peer that withholds it
    /// must not be able to occupy this task for the full `read_header` window.
    async fn receive_ack_header(&mut self, is_default: bool) -> Result<ResponseHeader> {
        let result_buf_len = ResponseHeader::encoded_len(is_default, true);
        self.buffer.resize(result_buf_len, 0);

        match tokio::time::timeout(
            self.timeout_config.read_ack,
            self.tls_stream.read_exact(&mut self.buffer),
        )
        .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                warn!("Receiving ACK error: {e}");
                return Err(e.into());
            }
            Err(_) => {
                warn!("ACK receive timeout");
                return Err("Timeout waiting for client ACK".into());
            }
        }

        let res_header = ResponseHeader::decode(
            &mut self.buffer.as_slice(),
            is_default,
            self.max_buffer_size,
        )?;
        self.buffer.clear();
        Ok(res_header)
    }

    /// Receive up to `buf_size` bytes of payload data from the TLS stream.
    ///
    /// Returns `Err` if `buf_size` exceeds `max_buffer_size`, if the peer
    /// disconnects mid-frame, or if the `read_data` timeout elapses.
    pub async fn receive_data(&mut self, buf_size: usize) -> Result<Vec<u8>> {
        if buf_size > self.max_buffer_size {
            return Err("Invalid data size".into());
        }
        self.buffer.resize(buf_size, 0);

        match tokio::time::timeout(
            self.timeout_config.read_data,
            crate::common::read_exact_or_closed(&mut self.tls_stream, &mut self.buffer),
        )
        .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                return Err(match e {
                    Error::ConnectionClosed => Error::ConnectionClosedMidFrame {
                        received: 0,
                        expected: buf_size,
                    },
                    other => other,
                });
            }
            Err(_) => {
                warn!("Data receive timeout");
                return Err("Timeout waiting for data".into());
            }
        }

        let res = self.buffer.to_vec();
        self.buffer.clear();
        Ok(res)
    }

    /// Send response to the client.
    /// Sends response header (status + data_size), waits for client ACK,
    /// then sends optional payload data.
    ///
    /// # Protocol contract (ACK)
    ///
    /// The response is delivered in lock-step with the client:
    ///
    /// 1. Server sends the response header (`status` + `data_size`).
    /// 2. Client validates `data_size` against its own buffer limit and
    ///    replies with a 1-byte ACK header (`status = 1` = ready to receive,
    ///    any other status = reject).
    /// 3. Only after a positive ACK does the server send the payload.
    ///
    /// The ACK is a **mandatory** part of the wagonet wire protocol: it is
    /// the receiver-side flow-control gate that prevents a sender from
    /// streaming an oversized or unwanted payload to an unprepared peer.
    /// Non-wagonet clients MUST implement this ACK step; otherwise the server
    /// blocks until the ACK deadline expires and the connection is dropped.
    /// That deadline is [`TimeoutConfig::read_ack`] (5 s by default) and is
    /// deliberately shorter than `read_header`, because a withheld ACK is a
    /// protocol violation rather than a slow payload.
    pub async fn send_data(&mut self, status: u8, buf: Option<&[u8]>) -> Result<()> {
        let data_size = if let Some(buf) = buf { buf.len() } else { 0 };
        // The frame size is defined by the answer mode, not by the payload
        // length: `None` (no-answer) sends a 1-byte header, `Some(_)` always
        // sends a 5-byte header, even for an empty payload. A 1-byte header
        // for `Some(&[])` would desynchronize clients that always read 5 bytes.
        let is_default = buf.is_none();
        self.send_response_header(
            status,
            data_size as u32,
            is_default,
            self.timeout_config.write,
        )
        .await?;
        let res_header = self.receive_ack_header(true).await?;
        if res_header.status != 1 {
            return Err("Receiving response status is not OK".into());
        }
        if let Some(buf) = buf {
            match tokio::time::timeout(self.timeout_config.write, self.tls_stream.write_all(buf))
                .await
            {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => {
                    warn!("Sending data error: {e}");
                    return Err(e.into());
                }
                Err(_) => {
                    warn!("Sending data timeout");
                    return Err("Timeout sending data".into());
                }
            }
        }
        self.tls_stream.flush().await?;
        self.buffer.clear();
        Ok(())
    }
}

#[async_trait]
impl<'a> crate::transport::Transport for ServerTLS<'a> {
    async fn read_command(&mut self) -> crate::Result<Option<(u32, u32)>> {
        self.read_command()
            .await
            .map(|opt| opt.map(|(cmd, sz)| (cmd, sz as u32)))
    }

    async fn receive_data(&mut self, size: u32) -> crate::Result<Vec<u8>> {
        self.receive_data(size as usize).await
    }

    async fn send_response(&mut self, status: u8, data: Option<&[u8]>) -> crate::Result<()> {
        self.send_data(status, data).await
    }

    async fn shutdown(&mut self) -> crate::Result<()> {
        self.tls_stream.flush().await.map_err(|e| e.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::request_header::RequestHeader;
    use crate::timeout_config::TimeoutConfig;
    use std::time::Duration;

    #[tokio::test]
    async fn server_tls_ping_no_payload() {
        use tokio::io::duplex;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // Create a duplex stream to simulate client-server communication
        let (mut client_stream, server_stream) = duplex(1024);

        let mut server = ServerTLS::new(server_stream);
        server
            .set_timeout_config(TimeoutConfig {
                read_header: Duration::from_millis(500),
                ..Default::default()
            })
            .unwrap();

        // Spawn server task
        let server_handle = tokio::spawn(async move {
            let result = server.read_command().await.unwrap();
            assert!(result.is_none(), "Ping should return None");
        });

        // Send ping from client side
        let request_header = RequestHeader::new(0, 0);
        let mut buf = Vec::new();
        request_header.encode(&mut buf).unwrap();
        client_stream.write_all(&buf).await.unwrap();
        client_stream.flush().await.unwrap();

        // Read response (1 byte)
        let mut response = [0u8; 1];
        client_stream.read_exact(&mut response).await.unwrap();
        assert_eq!(response[0], 1); // OK status

        server_handle.await.unwrap();
    }

    #[tokio::test]
    async fn server_tls_ping_invalid_data_size() {
        use crate::protocol_structs::Command;
        use crate::request_header::RequestHeader;
        use crate::timeout_config::TimeoutConfig;
        use std::time::Duration;
        use tokio::io::duplex;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // Create a duplex stream to simulate client-server communication
        let (mut client_stream, server_stream) = duplex(1024);

        let mut server = ServerTLS::new(server_stream);
        server
            .set_timeout_config(TimeoutConfig {
                read_header: Duration::from_millis(500),
                ..Default::default()
            })
            .unwrap();

        // Spawn server task
        let server_handle = tokio::spawn(async move {
            // Ping with data_size > 0 should return error
            let result = server.read_command().await;
            assert!(result.is_err());
            match result.unwrap_err() {
                Error::Protocol(msg) => {
                    assert!(msg.contains("Ping must have data_size=0"));
                }
                _ => panic!("Expected Protocol error"),
            }
        });

        // Send ping with data_size > 0 from client side
        let request_header = RequestHeader::new(Command::Ping.into(), 10);
        let mut buf = Vec::new();
        request_header.encode(&mut buf).unwrap();
        client_stream.write_all(&buf).await.unwrap();
        client_stream.flush().await.unwrap();

        // Read response (should be error status 7)
        let mut response = [0u8; 1];
        client_stream.read_exact(&mut response).await.unwrap();
        assert_eq!(response[0], 7); // InvalidDataSize status

        server_handle.await.unwrap();
    }
    #[tokio::test]
    async fn server_tls_set_timeout_config_rejects_invalid() {
        use crate::timeout_config::{DEFAULT_READ_ACK_TIMEOUT, TimeoutConfig};
        use std::time::Duration;
        use tokio::io::duplex;

        let (_client_stream, server_stream) = duplex(1024);
        let mut server = ServerTLS::new(server_stream);

        // A zero read_ack can never succeed: it must be rejected, not stored.
        let err = server
            .set_timeout_config(TimeoutConfig {
                read_ack: Duration::ZERO,
                ..Default::default()
            })
            .unwrap_err();
        match err {
            Error::Config(msg) => assert!(msg.contains("read_ack")),
            _ => panic!("expected Error::Config for read_ack = 0"),
        }

        // The default configuration survived the rejection.
        assert_eq!(server.timeout_config.read_ack, DEFAULT_READ_ACK_TIMEOUT);

        // Regression: a strict read_header is legitimate server-side even though
        // it is far below the default ping_interval — the server never pings.
        server
            .set_timeout_config(TimeoutConfig {
                read_header: Duration::from_millis(500),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(
            server.timeout_config.read_header,
            Duration::from_millis(500)
        );
    }
}
