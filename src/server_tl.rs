//! Plain TCP server handler for a single connection.
//!
//! Processes incoming requests using the custom binary protocol:
//! - Reads command header (command + data_size)
//! - Receives request data
//! - Sends response header + optional response data
//!
//! Created per-connection from a split `TcpStream` (reader/writer halves).
//! Does not manage the connection lifecycle - the caller handles `accept()` and spawning.

use async_trait::async_trait;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tracing::warn;

use crate::Error;
use crate::Result;
use crate::common::DEFAULT_MAX_BUFFER_SIZE;
use crate::protocol_structs::Command;
use crate::request_header::RequestHeader;
use crate::response_header::ResponseHeader;
use crate::timeout_config::TimeoutConfig;
/// Plain TCP server handler for a single connection.
///
/// Processes incoming requests using the custom binary protocol:
/// - Reads command header (command + data_size)
/// - Receives request data
/// - Sends response header + optional response data
///
/// Created per-connection from a split `TcpStream` (reader/writer halves).
/// Does not manage the connection lifecycle - the caller handles `accept()` and spawning.
///
/// ⚠️ **Plain TCP is unencrypted.** All commands, payloads, and statuses are transmitted
/// in the clear. Use `ServerTLS` (TLS mode) for confidentiality and integrity on
/// untrusted networks.
#[derive(Debug)]
pub struct ServerTL {
    reader: OwnedReadHalf,
    writer: OwnedWriteHalf,
    buffer: Vec<u8>,
    max_buffer_size: usize,
    timeout_config: TimeoutConfig,
}

impl ServerTL {
    /// Create a new server handler from split stream halves.
    /// The caller is responsible for accepting the connection and splitting the stream.
    pub fn new(reader: OwnedReadHalf, writer: OwnedWriteHalf) -> Self {
        Self {
            reader,
            writer,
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
    pub fn set_max_buffer_size(&mut self, max_buffer_size: usize) -> Result<()> {
        let limit = if max_buffer_size > 0 {
            max_buffer_size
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
            crate::common::read_exact_or_closed(&mut self.reader, &mut self.buffer),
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

        match tokio::time::timeout(timeout, self.writer.write_all(&self.buffer)).await {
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

        self.writer.flush().await?;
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
            self.reader.read_exact(&mut self.buffer),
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

    /// Read request payload data from the client.
    /// `buf_size` must match the `data_size` returned by `read_command()`.
    pub async fn receive_data(&mut self, buf_size: usize) -> Result<Vec<u8>> {
        if buf_size > self.max_buffer_size {
            return Err("Invalid data size".into());
        }
        self.buffer.resize(buf_size, 0);

        match tokio::time::timeout(
            self.timeout_config.read_data,
            crate::common::read_exact_or_closed(&mut self.reader, &mut self.buffer),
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
            match tokio::time::timeout(self.timeout_config.write, self.writer.write_all(buf)).await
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
        self.writer.flush().await?;
        self.buffer.clear();
        Ok(())
    }
}

#[async_trait]
impl crate::transport::Transport for ServerTL {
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
        self.writer.flush().await.map_err(|e| e.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::request_header::RequestHeader;
    use crate::response_header::ResponseHeader;
    use crate::timeout_config::TimeoutConfig;
    use std::time::Instant;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    #[tokio::test]
    async fn server_tl_ping_no_payload() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server_handle = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, writer) = stream.into_split();
            let mut server = ServerTL::new(reader, writer);
            server
                .set_timeout_config(TimeoutConfig {
                    read_header: Duration::from_millis(500),
                    ..Default::default()
                })
                .unwrap();

            let result = server.read_command().await.unwrap();
            assert!(result.is_none(), "Ping should return None");
        });

        // Send ping from client side
        let mut client_stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let request_header = RequestHeader::new(0, 0);
        let mut buf = Vec::new();
        request_header.encode(&mut buf).unwrap();
        client_stream.write_all(&buf).await.unwrap();
        client_stream.flush().await.unwrap();

        // Read response (1 byte) - this is the request ACK from read_command
        let mut response = [0u8; 1];
        client_stream.read_exact(&mut response).await.unwrap();
        assert_eq!(response[0], 1); // OK status

        server_handle.await.unwrap();
    }

    #[tokio::test]
    async fn server_tl_regular_command() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server_handle = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, writer) = stream.into_split();
            let mut server = ServerTL::new(reader, writer);
            server
                .set_timeout_config(TimeoutConfig {
                    read_header: Duration::from_millis(500),
                    ..Default::default()
                })
                .unwrap();

            let result = server.read_command().await.unwrap();
            assert!(result.is_some(), "Regular command should return Some");
            let (cmd, sz) = result.unwrap();
            assert_eq!(cmd, 42);
            assert_eq!(sz, 5);

            // Receive payload
            let _data = server.receive_data(sz).await.unwrap();

            // Send response
            server.send_data(1, Some(b"OK")).await.unwrap();
        });

        // Send regular command from client side
        let mut client_stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let request_header = RequestHeader::new(42, 5);
        let mut buf = Vec::new();
        request_header.encode(&mut buf).unwrap();
        client_stream.write_all(&buf).await.unwrap();
        client_stream.flush().await.unwrap();

        // Read request ACK (1 byte) - sent by read_command
        let mut request_ack = [0u8; 1];
        client_stream.read_exact(&mut request_ack).await.unwrap();
        assert_eq!(request_ack[0], 1); // OK status

        // Send payload
        client_stream.write_all(b"hello").await.unwrap();
        client_stream.flush().await.unwrap();

        // Read response header (5 bytes: status + data_size since data_size > 0)
        let mut resp_header_buf = [0u8; 5];
        client_stream
            .read_exact(&mut resp_header_buf)
            .await
            .unwrap();
        let mut slice = &resp_header_buf[..];
        // is_default = false because data_size > 0
        let resp_header = ResponseHeader::decode(&mut slice, false, 1024).unwrap();
        assert_eq!(resp_header.status, 1); // OK status
        assert_eq!(resp_header.data_size, 2);

        // Send ACK for response header
        let ack = ResponseHeader::new(1, 0);
        let mut ack_buf = Vec::new();
        ack.encode(&mut ack_buf, true).unwrap();
        client_stream.write_all(&ack_buf).await.unwrap();
        client_stream.flush().await.unwrap();

        // Read response payload
        let mut payload = vec![0u8; resp_header.data_size as usize];
        client_stream.read_exact(&mut payload).await.unwrap();
        assert_eq!(payload, b"OK");

        server_handle.await.unwrap();
    }

    #[tokio::test]
    async fn server_tl_send_data_ack_timeout_uses_read_ack() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server_handle = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, writer) = stream.into_split();
            let mut server = ServerTL::new(reader, writer);
            // `read_header` stays large; only `read_ack` is short. If the ACK
            // wait still used `read_header`, this would block for 30 s.
            server
                .set_timeout_config(TimeoutConfig {
                    read_header: Duration::from_secs(30),
                    read_ack: Duration::from_millis(200),
                    ..Default::default()
                })
                .unwrap();

            let (cmd, sz) = server.read_command().await.unwrap().unwrap();
            assert_eq!(cmd, 42);
            let _data = server.receive_data(sz).await.unwrap();

            let started = Instant::now();
            let err = server.send_data(1, Some(b"OK")).await.unwrap_err();
            let elapsed = started.elapsed();

            let msg = err.to_string();
            assert!(msg.contains("ACK"), "unexpected error: {msg}");
            // Bounded by read_ack (200 ms), not by read_header (30 s).
            assert!(elapsed >= Duration::from_millis(200));
            assert!(elapsed < Duration::from_secs(5));
        });

        let mut client_stream = TcpStream::connect(addr).await.unwrap();
        let request_header = RequestHeader::new(42, 5);
        let mut buf = Vec::new();
        request_header.encode(&mut buf).unwrap();
        client_stream.write_all(&buf).await.unwrap();
        client_stream.flush().await.unwrap();

        // Request ACK emitted by read_command.
        let mut request_ack = [0u8; 1];
        client_stream.read_exact(&mut request_ack).await.unwrap();
        assert_eq!(request_ack[0], 1);

        client_stream.write_all(b"hello").await.unwrap();
        client_stream.flush().await.unwrap();

        // Read the response header but deliberately withhold the response ACK:
        // the behaviour of a peer that does not implement the ACK lock-step.
        // The stream is kept open (not dropped) so the server hits the timeout
        // rather than an EOF.
        let mut resp_header_buf = [0u8; 5];
        client_stream
            .read_exact(&mut resp_header_buf)
            .await
            .unwrap();

        server_handle.await.unwrap();
    }

    #[tokio::test]
    async fn server_tl_ping_invalid_data_size() {
        use crate::protocol_structs::Command;
        use crate::request_header::RequestHeader;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server_handle = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, writer) = stream.into_split();
            let mut server = ServerTL::new(reader, writer);
            server
                .set_timeout_config(TimeoutConfig {
                    read_header: Duration::from_millis(500),
                    ..Default::default()
                })
                .unwrap();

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
        let mut client_stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let request_header = RequestHeader::new(Command::Ping.into(), 10); // data_size=10 (invalid)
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
    async fn ping_write_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let mut client = TcpStream::connect(addr).await.unwrap();
        let (server_stream, _) = listener.accept().await.unwrap();
        let (server_reader, server_writer) = server_stream.into_split();

        // Fill the server→client socket buffer so server writes block
        let big_data = vec![0u8; 65536];
        loop {
            match server_writer.try_write(&big_data) {
                Ok(0) | Err(_) => break,
                Ok(_) => continue,
            }
        }

        let mut server = ServerTL::new(server_reader, server_writer);
        server
            .set_timeout_config(TimeoutConfig {
                ping_write: Duration::from_millis(200),
                ..Default::default()
            })
            .unwrap();

        // Send ping header (command=0, data_size=0) to the server
        let ping_header = RequestHeader::new(Command::Ping.into(), 0);
        let mut buf = Vec::new();
        ping_header.encode(&mut buf).unwrap();
        client.write_all(&buf).await.unwrap();

        // Server should time out trying to write the ping response
        let start = Instant::now();
        let result = server.read_command().await;
        let elapsed = start.elapsed();

        assert!(result.is_err(), "Expected error, got {:?}", result);
        assert!(
            elapsed < Duration::from_secs(1),
            "read_command took too long: {:?}",
            elapsed
        );
    }

    #[tokio::test]
    async fn set_max_buffer_size_usize_max_returns_error() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _client = TcpStream::connect(addr).await.unwrap();
        let (stream, _) = listener.accept().await.unwrap();
        let (reader, writer) = stream.into_split();
        let mut server = ServerTL::new(reader, writer);

        // usize::MAX cannot be reserved; object must not be poisoned.
        let err = server.set_max_buffer_size(usize::MAX).unwrap_err();
        assert!(matches!(err, Error::Config(_)));

        // State was not poisoned: a reasonable size still works.
        assert!(server.set_max_buffer_size(1024 * 1024).is_ok());
        assert_eq!(server.max_buffer_size, 1024 * 1024);

        // Values <= 0 reset to the default limit.
        assert!(server.set_max_buffer_size(0).is_ok());
        assert_eq!(server.max_buffer_size, DEFAULT_MAX_BUFFER_SIZE);
    }
    #[tokio::test]
    async fn server_tl_set_timeout_config_rejects_invalid() {
        use crate::timeout_config::{DEFAULT_READ_ACK_TIMEOUT, DEFAULT_READ_HEADER_TIMEOUT};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let accept = tokio::spawn(async move { listener.accept().await.unwrap().0 });

        // Keep the peer end open so the accepted stream stays usable.
        let _peer = TcpStream::connect(addr).await.unwrap();
        let stream = accept.await.unwrap();
        let (reader, writer) = stream.into_split();
        let mut server = ServerTL::new(reader, writer);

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
        assert_eq!(
            server.timeout_config.read_header,
            DEFAULT_READ_HEADER_TIMEOUT
        );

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

        // A valid configuration is accepted and stored.
        server
            .set_timeout_config(TimeoutConfig {
                read_ack: Duration::from_secs(2),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(server.timeout_config.read_ack, Duration::from_secs(2));
    }
}
