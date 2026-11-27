//! Plain TCP client with connection reuse, ping keep-alive, and configurable timeouts.
//!
//! Use this when you need full control over the socket lifecycle and framing.
//! For the high-level API, see [`crate::server::Server`] instead.
//!
//! # Features
//! - **Application-level ping keep-alive**: periodic empty requests to prevent server timeout
//! - **Configurable timeouts**: connect, read_header, read_data, write

use socket2::SockRef;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio::time::sleep;
use tracing::{error, warn};

use crate::common::DEFAULT_MAX_BUFFER_SIZE;
use crate::ping::PingState;
use crate::request_header::RequestHeader;
use crate::response_header::ResponseHeader;
use crate::timeout_config::{
    DEFAULT_CONNECT_RETRY_DELAY, DEFAULT_MAX_CONNECT_RETRIES, TimeoutConfig,
};
use crate::{Error, Result};

/// Plain TCP client with connection reuse, ping keep-alive, and configurable timeouts.
///
/// # Features
/// - **Application-level ping keep-alive**: periodic empty requests to prevent server timeout
/// - **Configurable timeouts**: connect, read_header, read_data, write
/// - **TCP keep-alive**: OS-level probes via `socket2` (idle time, interval)
/// - **No-answer mode**: fire-and-forget commands via `set_command_has_answer(false)`
/// - **Buffer protection**: configurable max buffer size (default 10 MB)
///
/// ⚠️ **Plain TCP is unencrypted.** All commands, payloads, and statuses are transmitted
/// in the clear. Use `ClientTLS` (TLS mode) for confidentiality and integrity on
/// untrusted networks.
///
/// # Features
/// - **Application-level ping keep-alive**: periodic empty requests to prevent server timeout
/// - **Configurable timeouts**: connect, read_header, read_data, write
/// - **TCP keep-alive**: OS-level probes via `socket2` (idle time, interval)
/// - **No-answer mode**: fire-and-forget commands via `set_command_has_answer(false)`
/// - **Buffer protection**: configurable max buffer size (default 10 MB)
///
/// # Example
/// ```rust,no_run
/// use wagonet::{ClientTL, timeout_config::{TimeoutConfig, KeepAliveConfig}};
/// use std::time::Duration;
///
/// #[tokio::main]
/// async fn main() -> wagonet::Result<()> {
///     let mut client = ClientTL::new("127.0.0.1:8080".to_string());
///     client.set_keep_alive(true);
///     client.set_timeout_config(TimeoutConfig {
///         keep_alive: Some(KeepAliveConfig {
///             time: Duration::from_secs(60),
///             interval: Duration::from_secs(15),
///         }),
///         ping_interval: Duration::from_secs(30),
///         ..Default::default()
///     });
///
///     let response = client.handle_message(1, b"hello").await?;
///     println!("Response: {:?}", String::from_utf8_lossy(&response));
///     Ok(())
/// }
/// ```
#[derive(Debug)]
pub struct ClientTL {
    address: String,
    // When keep_alive is enabled, stream is shared with the ping task via Arc<Mutex>.
    // When keep_alive is disabled, the Mutex is still used but no ping task runs.
    stream: Arc<Mutex<Option<TcpStream>>>,
    command_has_answer: bool,
    buffer: Vec<u8>,
    max_buffer_size: usize,
    timeout_config: TimeoutConfig,
    keep_alive: bool,
    /// Ping state for background keep-alive task.
    ping_state: Arc<PingState>,
}

impl Clone for ClientTL {
    /// Cloning shares the same underlying connection and ping task with the
    /// original (both are `Arc`-based), so a `ClientTL` can be cheaply shared
    /// across tasks. Concurrent requests from clones are serialized by the
    /// internal in-flight lock. The scratch buffer is *not* shared: each clone
    /// starts with an empty buffer and reserves capacity on first use.
    fn clone(&self) -> Self {
        Self {
            address: self.address.clone(),
            stream: Arc::clone(&self.stream),
            command_has_answer: self.command_has_answer,
            buffer: Vec::new(),
            max_buffer_size: self.max_buffer_size,
            timeout_config: self.timeout_config.clone(),
            keep_alive: self.keep_alive,
            ping_state: Arc::clone(&self.ping_state),
        }
    }
}

impl ClientTL {
    /// Create a new client with the given address (e.g., "127.0.0.1:8080").
    /// Connection is established lazily on first `handle_message` or via `connect()`.
    pub fn new(address: String) -> Self {
        let timeout_config = TimeoutConfig::default();
        let ping_config = crate::ping::PingConfig {
            interval: timeout_config.ping_interval,
            enabled: timeout_config.ping_interval > Duration::ZERO,
        };
        Self {
            address,
            stream: Arc::new(Mutex::new(None)),
            command_has_answer: true,
            buffer: Vec::with_capacity(DEFAULT_MAX_BUFFER_SIZE),
            max_buffer_size: DEFAULT_MAX_BUFFER_SIZE,
            timeout_config,
            keep_alive: false,
            ping_state: PingState::new(ping_config, TimeoutConfig::default()),
        }
    }

    /// Set maximum buffer size for incoming responses (default: 10 MB).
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

    /// Enable/disable no-answer mode (fire-and-forget).
    /// When `false`, `handle_message` returns immediately with empty `Vec<u8>`
    /// without waiting for a response header.
    ///
    /// **Documented limitation (audit SI-09):** no-answer mode is compatible
    /// **only** with servers that send no response frames at all. It is **not**
    /// compatible with wagonet's own `Server`/`ServerTL`/`ServerTLS`
    /// `send_data` path, which always sends a response-header ACK
    /// (`status` + `data_size`). In no-answer mode the client decodes that ACK
    /// as a 1-byte default header, so a 5-byte ACK leaves 4 bytes in the
    /// stream and desyncs every subsequent frame read. A wire flag to
    /// negotiate this is not yet designed.
    pub fn set_command_has_answer(&mut self, command_has_answer: bool) {
        self.command_has_answer = command_has_answer;
    }

    /// Enable/disable connection reuse (keep-alive).
    /// When enabled, the connection stays open after a request for reuse.
    /// When disabled (default), each `handle_message` opens a new connection.
    ///
    /// **Note:** When disabling keep-alive (`enabled = false`), this method will
    /// stop the background ping task by calling `stop_ping_task()`. The stream is
    /// also cleared, so the next `handle_message` will establish a new connection.
    pub async fn set_keep_alive(&mut self, enabled: bool) {
        if !enabled && self.keep_alive {
            // Stop ping task before disabling keep_alive
            self.ping_state.stop_ping_task();
            // Clear the stream so next handle_message will reconnect
            *self.stream.lock().await = None;
        }
        self.keep_alive = enabled;
        let config_arc = self.ping_state.config();
        let mut config = config_arc.lock().await;
        config.enabled = enabled && config.interval > Duration::ZERO;
    }
    /// Set timeout configuration (connect, read_header, read_data, write, keep_alive, ping_interval).
    pub async fn set_timeout_config(&mut self, timeout_config: TimeoutConfig) -> Result<()> {
        let config = timeout_config
            .clone()
            .with_ping_interval(timeout_config.ping_interval);
        config.validate()?;
        let ping_enabled = self.keep_alive && config.ping_interval > Duration::ZERO;
        let config_arc = self.ping_state.config();
        let mut ping_config = config_arc.lock().await;
        ping_config.interval = config.ping_interval;
        ping_config.enabled = ping_enabled;
        // Also update timeout_config in ping_state for dynamic read_header
        let timeout_arc = self.ping_state.timeout_config();
        *timeout_arc.lock().await = config.clone();
        self.timeout_config = config;
        Ok(())
    }

    /// Current timeout configuration.
    ///
    /// The configuration is private; use
    /// [`set_timeout_config`](Self::set_timeout_config) to change it, which
    /// validates the `ping_interval < read_header` invariant.
    #[must_use]
    pub fn timeout_config(&self) -> &TimeoutConfig {
        &self.timeout_config
    }

    /// Explicitly establish a TCP connection with retry logic.
    /// Retries up to 10 times with 1s delay between attempts.
    /// Called automatically by `handle_message` if not already connected.
    pub async fn connect(&mut self) -> Result<()> {
        let connect_total = self.timeout_config.connect_total;
        tokio::time::timeout(connect_total, async {
            let mut tries: u8 = 0;
            while tries < DEFAULT_MAX_CONNECT_RETRIES {
                match tokio::time::timeout(
                    self.timeout_config.connect,
                    TcpStream::connect(&self.address),
                )
                .await
                {
                    Ok(Ok(stream)) => {
                        if self.keep_alive {
                            let sock_ref = SockRef::from(&stream);
                            if let Some(ka) = self.timeout_config.keep_alive.as_ref() {
                                let tcp_keepalive = socket2::TcpKeepalive::new()
                                    .with_time(ka.time)
                                    .with_interval(ka.interval);
                                if let Err(e) = sock_ref.set_tcp_keepalive(&tcp_keepalive) {
                                    warn!(
                                        "Failed to set TCP keepalive: {}. Probes may not work as expected.",
                                        e
                                    );
                                }
                            } else {
                                let _ = sock_ref.set_keepalive(true);
                            }
                        }
                        error!("CLIENT: New TCP connection established");
                        *self.stream.lock().await = Some(stream);

                        // Stop any existing ping task before starting a new one
                        self.ping_state.stop_ping_task();

                        // Start ping task if keep_alive is enabled
                        if self.keep_alive && self.ping_state.is_enabled().await {
                            self.ping_state
                                .clone()
                                .start_ping_task(self.stream.clone())
                                .await;
                        }
                        return Ok(());
                    }
                    Ok(Err(e)) => {
                        error!("Connection error: {e}");
                    }
                    Err(_) => {
                        error!("Connection timeout");
                    }
                }
                sleep(DEFAULT_CONNECT_RETRY_DELAY).await;
                tries += 1;
            }
            if self.stream.lock().await.is_none() && tries >= DEFAULT_MAX_CONNECT_RETRIES {
                error!("Connection error, max retries reached");
                return Err("Connection error, max retries reached".into());
            }
            Ok(())
        })
        .await
        .map_err(|_| Error::Timeout("connect total deadline exceeded".into()))?
    }

    /// Gracefully close the TCP connection.
    /// Sends shutdown and clears the internal stream.
    ///
    /// **Note:** This method stops the background ping task by calling
    /// `stop_ping_task()`.
    pub async fn disconnect(&mut self) -> Result<()> {
        // Stop ping task first
        self.ping_state.stop_ping_task();

        let mut stream_guard = self.stream.lock().await;
        if let Some(stream) = stream_guard.as_mut()
            && let Err(e) = stream.shutdown().await
        {
            error!("Disconnection error: {e}");
            *stream_guard = None;
            return Err(e.into());
        }
        *stream_guard = None;
        Ok(())
    }

    async fn send_request_header_locked(
        stream: &mut TcpStream,
        command: u32,
        data_size: u32,
        timeout: Duration,
        buffer: &mut Vec<u8>,
    ) -> Result<()> {
        let request_header = RequestHeader::new(command, data_size);
        buffer.clear();
        request_header.encode(buffer)?;

        match tokio::time::timeout(timeout, stream.write_all(buffer)).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                warn!("Sending request header error: {e}");
                return Err(e.into());
            }
            Err(_) => {
                warn!("Sending request header timeout");
                return Err(Error::Timeout("Sending request header".to_string()));
            }
        }

        stream.flush().await?;
        buffer.clear();
        Ok(())
    }

    async fn send_response_header_locked(
        stream: &mut TcpStream,
        status: u8,
        data_size: u32,
        timeout: Duration,
        buffer: &mut Vec<u8>,
    ) -> Result<()> {
        let is_default = data_size == 0;
        let response_header = ResponseHeader::new(status, data_size);
        buffer.clear();
        response_header.encode(buffer, is_default)?;

        match tokio::time::timeout(timeout, stream.write_all(buffer)).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                warn!("Sending response header error: {e}");
                return Err(e.into());
            }
            Err(_) => {
                warn!("Sending response header timeout");
                return Err(Error::Timeout("Sending response header".to_string()));
            }
        }

        stream.flush().await?;
        buffer.clear();
        Ok(())
    }

    async fn receive_response_header_locked(
        stream: &mut TcpStream,
        is_default: bool,
        command_has_answer: bool,
        read_timeout: Duration,
        max_buffer_size: usize,
        buffer: &mut Vec<u8>,
    ) -> Result<ResponseHeader> {
        let result_buf_size = ResponseHeader::encoded_len(is_default, command_has_answer);
        buffer.resize(result_buf_size, 0);

        match tokio::time::timeout(read_timeout, stream.read_exact(buffer)).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                warn!("Receiving response header error: {e}");
                return Err(e.into());
            }
            Err(_) => {
                warn!("Response header receive timeout");
                return Err(Error::Timeout("Waiting for response header".to_string()));
            }
        }

        let decode_as_default = is_default || !command_has_answer;
        let response_header =
            ResponseHeader::decode(&mut buffer.as_slice(), decode_as_default, max_buffer_size)?;
        buffer.clear();
        Ok(response_header)
    }

    async fn send_message_locked(
        stream: &mut TcpStream,
        command: u32,
        data: &[u8],
        timeout_config: &TimeoutConfig,
        command_has_answer: bool,
        max_buffer_size: usize,
        buffer: &mut Vec<u8>,
    ) -> Result<()> {
        Self::send_request_header_locked(
            stream,
            command,
            data.len() as u32,
            timeout_config.write,
            buffer,
        )
        .await?;
        // Wait for the server's request ACK. The server emits it inside
        // `read_command` before any application code runs, so this uses the
        // short `read_ack` deadline instead of `read_header`.
        let ack_header = Self::receive_response_header_locked(
            stream,
            true,
            command_has_answer,
            timeout_config.read_ack,
            max_buffer_size,
            buffer,
        )
        .await?;
        // The server rejected the request (protocol violation, oversized
        // payload). Sending the payload anyway would desynchronize the exchange.
        if ack_header.status != 1 {
            return Err(Error::ResponseError {
                status: ack_header.status,
            });
        }

        match tokio::time::timeout(timeout_config.write, stream.write_all(data)).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                warn!("Sending message error: {e}");
                return Err(e.into());
            }
            Err(_) => {
                warn!("Sending message timeout");
                return Err(Error::Timeout("Sending message data".to_string()));
            }
        }

        stream.flush().await?;
        buffer.clear();
        Ok(())
    }

    async fn receive_message_locked(
        stream: &mut TcpStream,
        timeout_config: &TimeoutConfig,
        command_has_answer: bool,
        max_buffer_size: usize,
        buffer: &mut Vec<u8>,
    ) -> Result<Vec<u8>> {
        let (status, data_size) = {
            let res_header = Self::receive_response_header_locked(
                stream,
                false,
                command_has_answer,
                timeout_config.read_header,
                max_buffer_size,
                buffer,
            )
            .await?;
            (res_header.status, res_header.data_size as usize)
        };

        // Send the ACK before validating the status: the server waits for this
        // ACK unconditionally, so skipping it on error paths would deadlock it.
        Self::send_response_header_locked(stream, 1, 0, timeout_config.write, buffer).await?;

        if status != 1 {
            return Err(Error::ResponseError { status });
        }

        if data_size > max_buffer_size {
            return Err(Error::BufferOverflow {
                expected: data_size,
                limit: max_buffer_size,
            });
        }

        if data_size == 0 {
            buffer.clear();
            return Ok(Vec::new());
        }

        buffer.resize(data_size, 0);
        match tokio::time::timeout(
            timeout_config.read_data,
            crate::common::read_exact_or_closed(&mut *stream, buffer),
        )
        .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                warn!("Receiving message error: {e}");
                return Err(e);
            }
            Err(_) => {
                warn!("Message receive timeout");
                return Err(Error::Timeout("Waiting for message data".to_string()));
            }
        }

        Ok(buffer.to_vec())
    }

    /// Send a request and receive a response (primary API).
    ///
    /// Behavior:
    /// - If `keep_alive=true` and a connection exists, reuses it.
    /// - Otherwise establishes a new connection.
    /// - Sends request header + data, reads response header + data.
    /// - On failure: clears the stream and returns the error.
    ///   Callers must implement their own retry logic if needed.
    /// - Returns response payload bytes.
    pub async fn handle_message(&mut self, command: u32, request_data: &[u8]) -> Result<Vec<u8>> {
        if !self.keep_alive || self.stream.lock().await.is_none() {
            self.connect().await?;
        }

        // Acquire in-flight lock for the entire request-response cycle
        let _in_flight_guard = self.ping_state.acquire_in_flight().await;
        let mut stream_guard = self.stream.lock().await;
        let stream = match stream_guard.as_mut() {
            Some(s) => s,
            None => return Err(Error::NotConnected),
        };

        let result = async {
            Self::send_message_locked(
                stream,
                command,
                request_data,
                &self.timeout_config,
                self.command_has_answer,
                self.max_buffer_size,
                &mut self.buffer,
            )
            .await?;
            let response = Self::receive_message_locked(
                stream,
                &self.timeout_config,
                self.command_has_answer,
                self.max_buffer_size,
                &mut self.buffer,
            )
            .await?;
            Ok(response)
        }
        .await;

        // Update last activity timestamp on success
        if let Err(e) = &result {
            error!("Message exchange failed, dropping connection: {e}");
            *stream_guard = None;
            // Stop ping task since connection is lost
            self.ping_state.stop_ping_task();
        } else {
            self.ping_state.touch_activity().await;
        }

        result
    }

    /// Fire-and-forget: send request without waiting for response.
    ///
    /// Temporarily sets `command_has_answer=false`, calls `handle_message`,
    /// then restores the original setting. Returns empty `Vec<u8>` on success.
    /// Use `set_command_has_answer(false)` + `handle_message` for persistent no-answer mode.
    ///
    /// **Documented limitation (audit SI-09):** compatible only with servers
    /// that send no response frames at all; **not** compatible with wagonet's
    /// own `Server`/`ServerTL`/`ServerTLS` `send_data` path, which sends a
    /// response-header ACK. Until a wire flag is designed, use no-answer mode
    /// only with non-wagonet servers that never reply.
    pub async fn handle_message_with_no_answer(
        &mut self,
        command: u32,
        request_data: &[u8],
    ) -> Result<Vec<u8>> {
        self.command_has_answer = false;
        let guard = NoAnswerGuard { client: self };
        guard.client.handle_message(command, request_data).await
    }
}

pub(crate) struct NoAnswerGuard<'a> {
    client: &'a mut ClientTL,
}

impl Drop for NoAnswerGuard<'_> {
    fn drop(&mut self) {
        self.client.command_has_answer = true;
    }
}

impl Drop for ClientTL {
    fn drop(&mut self) {
        // Abort the ping task if it's running
        if let Ok(mut task_handle) = self.ping_state.task_handle().try_lock()
            && let Some(handle) = task_handle.take()
        {
            handle.abort();
        }
        // Signal stop to the ping task
        if let Ok(mut should_stop) = self.ping_state.should_stop().try_lock() {
            *should_stop = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol_structs::Command;
    use crate::request_header::RequestHeader;
    use crate::server_tl::ServerTL;
    use crate::timeout_config::TimeoutConfig;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn ping_header_codec() {
        let req = RequestHeader::new(Command::Ping.into(), 0);
        let mut buf = Vec::new();
        req.encode(&mut buf).unwrap();
        assert_eq!(buf.len(), 8);
        assert_eq!(buf, [0, 0, 0, 0, 0, 0, 0, 0]);

        let mut slice = buf.as_slice();
        let decoded = RequestHeader::decode(&mut slice, 1024).unwrap();
        assert_eq!(decoded.command, Command::Ping.into());
        assert_eq!(decoded.data_size, 0);
    }

    #[test]
    fn set_max_buffer_size_usize_max_returns_error() {
        let mut client = ClientTL::new("127.0.0.1:0".to_string());

        // usize::MAX cannot be reserved; object must not be poisoned.
        let err = client.set_max_buffer_size(usize::MAX).unwrap_err();
        assert!(matches!(err, Error::Config(_)));

        // State was not poisoned: a reasonable size still works.
        assert!(client.set_max_buffer_size(1024 * 1024).is_ok());
        assert_eq!(client.max_buffer_size, 1024 * 1024);

        // Values <= 0 reset to the default limit.
        assert!(client.set_max_buffer_size(0).is_ok());
        assert_eq!(client.max_buffer_size, DEFAULT_MAX_BUFFER_SIZE);
    }

    #[tokio::test]
    async fn send_message_ack_timeout_uses_read_ack() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        // Mock server: reads the request header, then withholds the request ACK
        // (a peer that does not implement the ACK lock-step).
        let server_handle = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut req_hdr = [0u8; 8];
            stream.read_exact(&mut req_hdr).await.unwrap();
            // Hold the connection open without answering.
            sleep(Duration::from_secs(30)).await;
        });

        let mut client = ClientTL::new(addr.to_string());
        client
            .set_timeout_config(TimeoutConfig {
                // `read_header` stays large; only `read_ack` is short. If the
                // ACK wait still used `read_header`, this would block for 30 s.
                read_header: Duration::from_secs(30),
                read_ack: Duration::from_millis(200),
                ..Default::default()
            })
            .await
            .unwrap();

        let started = std::time::Instant::now();
        let err = client.handle_message(42, b"hello").await.unwrap_err();
        let elapsed = started.elapsed();

        assert!(matches!(err, Error::Timeout(_)));
        // Bounded by read_ack (200 ms), not by read_header (30 s).
        assert!(elapsed >= Duration::from_millis(200));
        assert!(elapsed < Duration::from_secs(5));

        server_handle.abort();
    }

    #[test]
    fn no_answer_guard_restores_flag_on_drop() {
        let mut client = ClientTL::new("127.0.0.1:0".to_string());
        client.command_has_answer = false;
        {
            let _guard = NoAnswerGuard {
                client: &mut client,
            };
        }
        assert!(client.command_has_answer);
    }

    #[test]
    fn no_answer_guard_restores_flag_on_panic() {
        let mut client = ClientTL::new("127.0.0.1:0".to_string());
        client.command_has_answer = false;

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = NoAnswerGuard {
                client: &mut client,
            };
            panic!("simulated handler panic");
        }));

        assert!(result.is_err());
        assert!(client.command_has_answer);
    }

    #[tokio::test]
    async fn receive_message_mid_frame_eof_returns_connection_closed_mid_frame() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server_handle = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();

            // Read request header (8 bytes: command u32 BE + data_size u32 BE)
            let mut req_hdr = [0u8; 8];
            stream.read_exact(&mut req_hdr).await.unwrap();
            let data_size =
                u32::from_be_bytes([req_hdr[4], req_hdr[5], req_hdr[6], req_hdr[7]]) as usize;

            // Send ACK header (status=1, default encoding = 1 byte) BEFORE
            // reading payload — client waits for ACK before sending payload.
            stream.write_all(&[1u8]).await.unwrap();
            stream.flush().await.unwrap();

            // Read request payload
            if data_size > 0 {
                let mut req_data = vec![0u8; data_size];
                stream.read_exact(&mut req_data).await.unwrap();
            }

            // Send response header: status=1, data_size=10 (5 bytes, non-default encoding)
            let mut res_hdr = Vec::new();
            res_hdr.push(1u8);
            res_hdr.extend_from_slice(&10u32.to_be_bytes());
            stream.write_all(&res_hdr).await.unwrap();

            // Send only 5 bytes of the promised 10, then close
            stream.write_all(b"12345").await.unwrap();
            stream.flush().await.unwrap();
        });

        let mut client = ClientTL::new(addr.to_string());
        let result = client.handle_message(1, b"hello").await;

        let _ = server_handle.await;

        assert!(matches!(
            result,
            Err(Error::ConnectionClosedMidFrame {
                received: 5,
                expected: 10
            })
        ));
    }

    async fn run_mock_server_tl(
        listener: TcpListener,
        connection_count: Option<Arc<AtomicUsize>>,
        ping_count: Option<Arc<AtomicUsize>>,
    ) {
        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                if let Some(counter) = &connection_count {
                    counter.fetch_add(1, Ordering::SeqCst);
                }

                let (reader, writer) = stream.into_split();
                let mut server = ServerTL::new(reader, writer);
                server
                    .set_timeout_config(TimeoutConfig {
                        read_header: Duration::from_secs(10),
                        ..Default::default()
                    })
                    .unwrap();

                loop {
                    match server.read_command().await {
                        Ok(Some((_command, data_size))) => {
                            if data_size > 0 {
                                let _ = server.receive_data(data_size).await;
                            }
                            let _ = server.send_data(1, Some(b"OK")).await;
                        }
                        Ok(None) => {
                            // Ping handled by read_command (sent 1-byte OK response)
                            if let Some(pc) = &ping_count {
                                pc.fetch_add(1, Ordering::SeqCst);
                            }
                        }
                        Err(_) => break,
                    }
                }
            }
        });
    }

    #[tokio::test]
    async fn server_tl_ping_no_payload() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let ping_count = Arc::new(AtomicUsize::new(0));
        let ping_count_clone = ping_count.clone();

        run_mock_server_tl(listener, None, Some(ping_count_clone)).await;

        let mut client = ClientTL::new(addr.to_string());
        client.set_keep_alive(true).await;
        client
            .set_timeout_config(TimeoutConfig {
                ping_interval: Duration::from_millis(100),
                ..Default::default()
            })
            .await?;

        // Connect and manually send ping
        client.connect().await?;

        let mut stream_guard = client.stream.lock().await;
        let stream = stream_guard.as_mut().unwrap();

        let request_header = RequestHeader::new(0, 0);
        let mut buf = Vec::new();
        request_header.encode(&mut buf)?;
        stream.write_all(&buf).await?;
        stream.flush().await?;

        // Read ping response (1 byte)
        let mut response = [0u8; 1];
        stream.read_exact(&mut response).await?;
        assert_eq!(response[0], 1); // OK status

        drop(stream_guard);
        client.disconnect().await?;

        assert_eq!(ping_count.load(Ordering::SeqCst), 1);
        Ok(())
    }

    #[tokio::test]
    async fn client_ping_timer() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let ping_count = Arc::new(AtomicUsize::new(0));
        let ping_count_clone = ping_count.clone();

        run_mock_server_tl(listener, None, Some(ping_count_clone)).await;

        let mut client = ClientTL::new(addr.to_string());
        client.set_keep_alive(true).await;
        client
            .set_timeout_config(TimeoutConfig {
                ping_interval: Duration::from_millis(100),
                ..Default::default()
            })
            .await?;

        // Connect and wait for pings
        client.connect().await?;

        // Wait for ~350ms, should get at least 3 pings
        tokio::time::sleep(Duration::from_millis(350)).await;

        client.disconnect().await?;

        let count = ping_count.load(Ordering::SeqCst);
        assert!(count >= 3, "Expected at least 3 pings, got {}", count);
        Ok(())
    }

    #[tokio::test]
    async fn client_ping_not_sent_when_active() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let ping_count = Arc::new(AtomicUsize::new(0));
        let ping_count_clone = ping_count.clone();

        run_mock_server_tl(listener, None, Some(ping_count_clone)).await;

        let mut client = ClientTL::new(addr.to_string());
        client.set_keep_alive(true).await;
        client
            .set_timeout_config(TimeoutConfig {
                ping_interval: Duration::from_millis(200),
                ..Default::default()
            })
            .await?;

        // Send requests every 50ms for 500ms - should be 10 requests
        for i in 1..11 {
            client.handle_message(i, b"data").await?;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        client.disconnect().await?;

        // During active requests, no pings should be sent
        let count = ping_count.load(Ordering::SeqCst);
        assert_eq!(
            count, 0,
            "Expected no pings during active requests, got {}",
            count
        );
        Ok(())
    }

    #[test]
    fn timeout_invariant() {
        let config = TimeoutConfig {
            read_header: Duration::from_secs(10),
            ping_interval: Duration::from_secs(30),
            ..Default::default()
        };

        let result = config.validate();
        assert!(matches!(result, Err(Error::Config(_))));

        // Test valid config
        let config = TimeoutConfig {
            read_header: Duration::from_secs(60),
            ping_interval: Duration::from_secs(30),
            ..Default::default()
        };
        let result = config.validate(); // Should not log warning
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn client_tl_drop_is_fast() {
        use std::time::Instant;
        let mut client = ClientTL::new("127.0.0.1:9999".to_string()); // Non-existent server
        client.set_keep_alive(true).await;

        // Drop should complete quickly (< 100ms) without blocking
        let start = Instant::now();
        drop(client);
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_millis(100),
            "Drop took too long: {:?}",
            elapsed
        );
    }

    #[tokio::test]
    async fn connect_total_deadline_exceeds() {
        use std::time::Instant;
        // connect_total = 200 ms against an unresponsive address: the overall
        // deadline must fire before per-attempt retries are exhausted.
        let mut client = ClientTL::new("10.255.255.1:1".to_string());
        client
            .set_timeout_config(TimeoutConfig {
                connect_total: Duration::from_millis(200),
                ..Default::default()
            })
            .await
            .unwrap();
        let start = Instant::now();
        let result = client.connect().await;
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_secs(2),
            "connect took too long: {:?}",
            elapsed
        );
        assert!(matches!(result, Err(Error::Timeout(_))));
    }
    #[tokio::test]
    async fn connect_stops_stale_ping_task() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let ping_count = Arc::new(AtomicUsize::new(0));
        let ping_count_clone = ping_count.clone();

        run_mock_server_tl(listener, None, Some(ping_count_clone)).await;

        let mut client = ClientTL::new(addr.to_string());
        client.set_keep_alive(true).await;
        client
            .set_timeout_config(TimeoutConfig {
                ping_interval: Duration::from_millis(100),
                ..Default::default()
            })
            .await
            .unwrap();

        // First connect — starts ping task
        client.connect().await.unwrap();

        // Second connect — should stop old ping task and start a new one
        client.connect().await.unwrap();

        // Abort the current ping task handle
        let handle = client.ping_state.task_handle().try_lock().unwrap().take();
        assert!(handle.is_some(), "Expected a running ping task");
        handle.unwrap().abort();

        // Record ping counter after aborting
        let count_after_abort = ping_count.load(Ordering::SeqCst);

        // Wait ~300 ms (three ping intervals). Without the fix, a stale
        // task would keep pinging and the counter would grow.
        tokio::time::sleep(Duration::from_millis(300)).await;

        let count_after_sleep = ping_count.load(Ordering::SeqCst);
        assert_eq!(
            count_after_abort, count_after_sleep,
            "Stale ping task kept pinging after abort: {} -> {}",
            count_after_abort, count_after_sleep
        );

        client.disconnect().await.unwrap();
    }
}
