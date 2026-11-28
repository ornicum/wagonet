//! TLS client with connection reuse, ping keep-alive, certificate validation,
//! and configurable timeouts.
//!
//! Use this when you need encrypted transport with full control over the socket
//! lifecycle. Certificate validation is enabled by default and `set_domain()` is
//! required for SNI; `danger_accept_invalid_certs` is for testing only.
//! Per-connection deadlines are configured with
//! [`crate::timeout_config::TimeoutConfig`].

use native_tls::TlsConnector as NativeTlsConnector;
use socket2::SockRef;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio_native_tls::{TlsConnector, TlsStream};
use tracing::{error, warn};

use crate::Result;
use crate::common::DEFAULT_MAX_BUFFER_SIZE;
use crate::ping::PingState;
use crate::request_header::RequestHeader;
use crate::response_header::ResponseHeader;
use crate::timeout_config::{
    DEFAULT_CONNECT_RETRY_DELAY, DEFAULT_MAX_CONNECT_RETRIES, TimeoutConfig,
};

/// TLS client with connection reuse, ping keep-alive, certificate validation,
/// and configurable timeouts.
///
/// TLS is provided by `native-tls` / `tokio-native-tls` with certificate
/// validation enabled by default (`accept_invalid_certs: false`) and SNI set via
/// [`ClientTLS::set_domain`]. Also supports application-level ping keep-alive,
/// OS-level TCP keep-alive probes via `socket2`, no-answer mode, and a validated
/// buffer limit. See [`TimeoutConfig`] for every configurable deadline and its
/// default.
///
/// # Example
/// ```rust,no_run
/// use wagonet::{ClientTLS, timeout_config::{TimeoutConfig, KeepAliveConfig}};
/// use std::time::Duration;
///
/// #[tokio::main]
/// async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
///     let mut client = ClientTLS::new("example.org:443".to_string());
///
///     // TLS certificate validation is ON by default
///     client.set_domain("example.org".to_string());
///
///     // For self-signed certs in development only:
///     // client.danger_accept_invalid_certs(true);
///
///     // Application-level keep-alive (ping task); unrelated to the OS-level
///     // TCP keep-alive configured below.
///     client.set_keep_alive(true).await;
///
///     // Override only what you need; every other field keeps its default.
///     client.set_timeout_config(TimeoutConfig {
///         // OS-level TCP keep-alive probes (TCP_KEEPIDLE / TCP_KEEPINTVL).
///         keep_alive: Some(KeepAliveConfig {
///             time: Duration::from_secs(60),
///             interval: Duration::from_secs(15),
///         }),
///         ping_interval: Duration::from_secs(30),
///         ..Default::default()
///     }).await?;
///
///     let response = client.handle_message(1, b"hello").await?;
///     println!("Response: {:?}", String::from_utf8_lossy(&response));
///
///     Ok(())
/// }
/// ```
#[derive(Debug)]
pub struct ClientTLS {
    accept_invalid_certs: bool,
    address: String,
    domain: String,
    // When keep_alive is enabled, stream is shared with the ping task via Arc<Mutex>.
    // When keep_alive is disabled, the Mutex is still used but no ping task runs.
    tls_stream: Arc<Mutex<Option<TlsStream<TcpStream>>>>,
    command_has_answer: bool,
    buffer: Vec<u8>,
    max_buffer_size: usize,
    timeout_config: TimeoutConfig,
    keep_alive: bool,
    /// Ping state for background keep-alive task.
    ping_state: Arc<PingState>,
}

impl Clone for ClientTLS {
    /// Cloning shares the same underlying connection and ping task with the
    /// original (both are `Arc`-based), so a `ClientTLS` can be cheaply shared
    /// across tasks. Concurrent requests from clones are serialized by the
    /// internal in-flight lock. The scratch buffer is *not* shared: each clone
    /// starts with an empty buffer and reserves capacity on first use.
    fn clone(&self) -> Self {
        Self {
            accept_invalid_certs: self.accept_invalid_certs,
            address: self.address.clone(),
            domain: self.domain.clone(),
            tls_stream: Arc::clone(&self.tls_stream),
            command_has_answer: self.command_has_answer,
            buffer: Vec::new(),
            max_buffer_size: self.max_buffer_size,
            timeout_config: self.timeout_config.clone(),
            keep_alive: self.keep_alive,
            ping_state: Arc::clone(&self.ping_state),
        }
    }
}

/// Placeholder domain assigned to a fresh `ClientTLS` when the caller has not
/// yet called `set_domain()`. Connecting with this placeholder and strict
/// certificate validation enabled would validate the wrong hostname, so
/// `connect()` rejects it up front.
const PLACEHOLDER_DOMAIN: &str = "example.org";
impl ClientTLS {
    /// Create a new TLS client with the given address (e.g., "example.org:443").
    ///
    /// Certificate validation is enabled by default. The domain defaults to the
    /// placeholder `"example.org"`; you **must** call [`set_domain`](Self::set_domain)
    /// with the real server hostname before connecting when certificate validation
    /// is enabled (the default), otherwise `connect()` returns an error.
    pub fn new(address: String) -> Self {
        let timeout_config = TimeoutConfig::default();
        let ping_config = crate::ping::PingConfig {
            interval: timeout_config.ping_interval,
            enabled: timeout_config.ping_interval > Duration::ZERO,
        };
        Self {
            accept_invalid_certs: false,
            address,
            domain: PLACEHOLDER_DOMAIN.to_string(),
            tls_stream: Arc::new(Mutex::new(None)),
            command_has_answer: true,
            buffer: Vec::with_capacity(DEFAULT_MAX_BUFFER_SIZE),
            max_buffer_size: DEFAULT_MAX_BUFFER_SIZE,
            timeout_config,
            keep_alive: false,
            ping_state: PingState::new(ping_config, TimeoutConfig::default()),
        }
    }

    /// Set maximum buffer size for incoming responses (default: 10 MiB).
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

    /// **DANGER** Disables ALL certificate validation. Never use in production; local testing with self-signed certs only.
    ///
    /// Allow invalid TLS certificates (self-signed, expired, wrong host).
    /// Default is `false` (strict validation).
    pub fn danger_accept_invalid_certs(&mut self, accept_invalid_certs: bool) {
        self.accept_invalid_certs = accept_invalid_certs;
    }

    /// Set the domain name for SNI and certificate verification.
    ///
    /// Must match the server's certificate CommonName or SAN.
    ///
    /// **Mandatory when certificate validation is enabled** (the default): a fresh
    /// `ClientTLS` starts with the placeholder domain `"example.org"`, and
    /// [`connect`](Self::connect) will return [`Error::Config`](crate::Error::Config)
    /// before any network I/O if `set_domain` has not been called and
    /// [`danger_accept_invalid_certs`](Self::danger_accept_invalid_certs) is not set.
    pub fn set_domain(&mut self, domain: String) {
        self.domain = domain;
    }

    /// Enable/disable connection reuse (keep-alive).
    /// When enabled, the TLS connection stays open after a request for reuse.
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
            *self.tls_stream.lock().await = None;
        }
        self.keep_alive = enabled;
        let config_arc = self.ping_state.config();
        let mut config = config_arc.lock().await;
        config.enabled = enabled && config.interval > Duration::ZERO;
    }

    /// Set the timeout configuration. See [`TimeoutConfig`] for every field and
    /// its default.
    pub async fn set_timeout_config(&mut self, timeout_config: TimeoutConfig) -> Result<()> {
        // Use builder to automatically clamp ping_interval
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

    /// Explicitly establish a TLS connection with retry logic.
    ///
    /// Retries up to 10 times with 1s delay between attempts.
    /// Called automatically by `handle_message` if not already connected.
    ///
    /// **Domain required:** if `self.domain` is still the placeholder
    /// `"example.org"` (i.e. [`set_domain`](Self::set_domain) was never called)
    /// and certificate validation is enabled, this returns
    /// [`Error::Config`](crate::Error::Config) immediately, before any network I/O.
    /// Call [`danger_accept_invalid_certs`](Self::danger_accept_invalid_certs)(true)
    /// to bypass this check for local testing with self-signed certs.
    pub async fn connect(&mut self) -> Result<()> {
        if self.domain == PLACEHOLDER_DOMAIN && !self.accept_invalid_certs {
            return Err(crate::Error::Config(
                "TLS domain not set: call set_domain() before connecting".into(),
            ));
        }

        let connect_total = self.timeout_config.connect_total;
        tokio::time::timeout(connect_total, async {
            let mut connector = NativeTlsConnector::builder();
            connector.danger_accept_invalid_certs(self.accept_invalid_certs);
            // Explicitly pin the minimum TLS version. native-tls already
            // defaults to TLS 1.2; pinning makes the guarantee explicit and
            // protects against future default changes in the backend.
            // Cipher-suite policy follows the platform TLS stack: native-tls
            // does not expose cipher selection (audit SM-07).
            connector.min_protocol_version(Some(native_tls::Protocol::Tlsv12));
            let connector = connector.build()?;
            let connector = TlsConnector::from(connector);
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
                        let tls_stream = connector.connect(self.domain.as_str(), stream).await?;
                        *self.tls_stream.lock().await = Some(tls_stream);

                        // Stop any existing ping task before starting a new one
                        self.ping_state.stop_ping_task();

                        // Start ping task if keep_alive is enabled
                        if self.keep_alive && self.ping_state.is_enabled().await {
                            self.ping_state
                                .clone()
                                .start_ping_task(self.tls_stream.clone())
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
                tokio::time::sleep(DEFAULT_CONNECT_RETRY_DELAY).await;
                tries += 1;
            }
            if self.tls_stream.lock().await.is_none() && tries >= DEFAULT_MAX_CONNECT_RETRIES {
                error!("Connection error, max retries reached");
                return Err("Connection error, max retries reached".into());
            }
            Ok(())
        })
        .await
        .map_err(|_| crate::Error::Timeout("connect total deadline exceeded".into()))?
    }
    /// Gracefully close the TLS connection.
    /// Sends shutdown and clears the internal stream.
    ///
    /// **Note:** This method stops the background ping task by calling
    /// `stop_ping_task()`.
    pub async fn disconnect(&mut self) -> Result<()> {
        // Stop ping task first
        self.ping_state.stop_ping_task();

        let mut stream_guard = self.tls_stream.lock().await;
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
        stream: &mut TlsStream<TcpStream>,
        command: u32,
        data_size: u32,
        timeout: Duration,
        buffer: &mut Vec<u8>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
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
                return Err("Timeout sending request header".into());
            }
        }

        stream.flush().await?;
        buffer.clear();
        Ok(())
    }

    async fn send_response_header_locked(
        stream: &mut TlsStream<TcpStream>,
        status: u8,
        data_size: u32,
        timeout: Duration,
        buffer: &mut Vec<u8>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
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
                return Err("Timeout sending response header".into());
            }
        }

        stream.flush().await?;
        buffer.clear();
        Ok(())
    }

    async fn receive_response_header_locked(
        stream: &mut TlsStream<TcpStream>,
        is_default: bool,
        command_has_answer: bool,
        read_timeout: Duration,
        max_buffer_size: usize,
        buffer: &mut Vec<u8>,
    ) -> Result<ResponseHeader, Box<dyn std::error::Error + Send + Sync>> {
        let result_buf_size = ResponseHeader::encoded_len(is_default, command_has_answer);
        buffer.resize(result_buf_size, 0);

        match tokio::time::timeout(read_timeout, stream.read_exact(buffer)).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                warn!("Receiving request header error: {e}");
                return Err(e.into());
            }
            Err(_) => {
                warn!("Response header receive timeout");
                return Err("Timeout waiting for response header".into());
            }
        }

        let decode_as_default = is_default || !command_has_answer;
        let response_header =
            ResponseHeader::decode(&mut buffer.as_slice(), decode_as_default, max_buffer_size)?;
        buffer.clear();
        Ok(response_header)
    }

    async fn send_message_locked(
        stream: &mut TlsStream<TcpStream>,
        command: u32,
        data: &[u8],
        timeout_config: &TimeoutConfig,
        command_has_answer: bool,
        max_buffer_size: usize,
        buffer: &mut Vec<u8>,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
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
            return Err(format!("Request rejected by server: status {}", ack_header.status).into());
        }

        match tokio::time::timeout(timeout_config.write, stream.write_all(data)).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                warn!("Sending message error: {e}");
                return Err(e.into());
            }
            Err(_) => {
                warn!("Sending message timeout");
                return Err("Timeout sending message data".into());
            }
        }

        stream.flush().await?;
        buffer.clear();
        Ok(())
    }

    async fn receive_message_locked(
        stream: &mut TlsStream<TcpStream>,
        timeout_config: &TimeoutConfig,
        command_has_answer: bool,
        max_buffer_size: usize,
        buffer: &mut Vec<u8>,
    ) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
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
            return Err(format!("Response status is not Ok: {status}").into());
        }

        if data_size > max_buffer_size {
            return Err("Data size is more then max buffer size".into());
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
                return Err(e.into());
            }
            Err(_) => {
                warn!("Message receive timeout");
                return Err("Timeout waiting for message data".into());
            }
        }

        Ok(buffer.to_vec())
    }

    /// Send a request and receive a response (primary API).
    ///
    /// Behavior:
    /// - If `keep_alive=true` and a connection exists, reuses it.
    /// - Otherwise establishes a new TLS connection.
    /// - Sends request header + data, reads response header + data.
    /// - On failure: clears the stream and returns the error.
    ///   Callers must implement their own retry logic if needed.
    /// - Returns response payload bytes.
    pub async fn handle_message(&mut self, command: u32, request_data: &[u8]) -> Result<Vec<u8>> {
        if !self.keep_alive || self.tls_stream.lock().await.is_none() {
            self.connect().await?;
        }

        // Acquire in-flight lock for the entire request-response cycle
        let _in_flight_guard = self.ping_state.acquire_in_flight().await;
        let mut stream_guard = self.tls_stream.lock().await;
        let stream = match stream_guard.as_mut() {
            Some(s) => s,
            None => return Err("Not connected".into()),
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
    client: &'a mut ClientTLS,
}

impl Drop for NoAnswerGuard<'_> {
    fn drop(&mut self) {
        self.client.command_has_answer = true;
    }
}

impl Drop for ClientTLS {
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
    use crate::protocol_structs::Command;
    use crate::request_header::RequestHeader;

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
    fn no_answer_guard_restores_flag_on_drop() {
        use super::NoAnswerGuard;
        let mut client = ClientTLS::new("127.0.0.1:0".to_string());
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
        use super::NoAnswerGuard;
        use crate::ClientTLS;
        let mut client = ClientTLS::new("127.0.0.1:0".to_string());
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

    use crate::ClientTLS;
    use crate::Error;

    #[tokio::test]
    async fn connect_without_domain_returns_config_error() {
        // Fresh client has placeholder domain; connect must fail before any
        // network I/O when certificate validation is enabled.
        let mut client = ClientTLS::new("127.0.0.1:1".to_string());
        let result = client.connect().await;
        assert!(matches!(result, Err(Error::Config(_))));
    }
}
