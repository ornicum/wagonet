//! Timeout configuration values and defaults for wagonet connections.
//!
//! Defines `TimeoutConfig` (all per-connection deadline fields with defaults),
//! `KeepAliveConfig` (OS-level TCP keep-alive), and the `DEFAULT_*` constants.
//! Also provides `TimeoutConfig::validate` (client-side) and
//! `TimeoutConfig::validate_server` (server-side).
use std::time::Duration;

use crate::{Error, Result};

/// Default timeout for establishing a connection.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Default timeout for reading response/request header.
pub const DEFAULT_READ_HEADER_TIMEOUT: Duration = Duration::from_secs(60);
/// Default timeout for reading the 1-byte ACK frame that gates every payload.
pub const DEFAULT_READ_ACK_TIMEOUT: Duration = Duration::from_secs(5);
/// Default timeout for reading response/request data payload.
pub const DEFAULT_READ_DATA_TIMEOUT: Duration = Duration::from_secs(60);
/// Default timeout for writing data.
pub const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(60);
/// Default TCP keep-alive time (idle before first probe).
pub const DEFAULT_KEEP_ALIVE_TIME: Duration = Duration::from_secs(30);
/// Default TCP keep-alive interval (between probes).
pub const DEFAULT_KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(10);
/// Default interval for sending ping requests to keep the connection alive.
pub const DEFAULT_PING_INTERVAL: Duration = Duration::from_secs(30);
/// Default timeout for writing ping responses.
pub const DEFAULT_PING_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// Default maximum connect retries.
pub const DEFAULT_MAX_CONNECT_RETRIES: u8 = 10;
/// Default delay between connect retries.
pub const DEFAULT_CONNECT_RETRY_DELAY: Duration = Duration::from_secs(1);
/// Default overall deadline for the connect retry loop.
pub const DEFAULT_CONNECT_TOTAL_TIMEOUT: Duration = Duration::from_secs(30);
/// Subtraction amount (1 second) applied when clamping ping_interval.
pub const PING_CLAMP_SUBTRACTION: Duration = Duration::from_secs(1);
/// Threshold for halving read_header instead of subtracting.
pub const PING_CLAMP_HALVE_THRESHOLD: Duration = Duration::from_millis(200);
/// Divisor for halving read_header when threshold is met.
pub const PING_CLAMP_HALVE_DIVISOR: u32 = 2;
#[derive(Debug, Clone)]
/// Timeout configuration for a single connection.
///
pub struct TimeoutConfig {
    /// Timeout for establishing a single TCP connection attempt.
    /// Default: 10 seconds.
    pub connect: Duration,
    /// Timeout for reading a request/response header.
    /// Default: 60 seconds.
    pub read_header: Duration,
    /// Timeout for reading the 1-byte ACK frame a peer must return before a
    /// payload is streamed.
    ///
    /// The ACK is a mandatory step of the wire protocol and is produced by the
    /// receiver as soon as it has validated the declared `data_size`, so this
    /// window is deliberately much shorter than `read_header`: a peer that
    /// withholds the ACK would otherwise tie up the task for the whole
    /// `read_header` duration. Raise it only for very high-latency links.
    /// Default: 5 seconds.
    pub read_ack: Duration,
    /// Timeout for reading response/request data payload.
    /// Default: 60 seconds.
    pub read_data: Duration,
    /// Timeout for writing data.
    /// Default: 60 seconds.
    pub write: Duration,
    /// Optional OS-level TCP keep-alive configuration.
    /// Default: `None` (keep-alive disabled).
    pub keep_alive: Option<KeepAliveConfig>,
    /// Overall deadline for the connect retry loop.
    /// Default: 30 seconds.
    pub connect_total: Duration,
    /// Timeout for writing ping responses.
    /// Default: 5 seconds.
    pub ping_write: Duration,
    /// Interval for sending ping requests to keep the connection alive.
    /// Default: 30 seconds. Must be less than read_header to be effective.
    pub ping_interval: Duration,
}

/// Configuration for OS-level TCP keep-alive.
///
/// Applied when `keep_alive` is `Some(..)` and client keep-alive is enabled.
#[derive(Debug, Clone)]
pub struct KeepAliveConfig {
    /// TCP keep-alive time (idle before first probe).
    /// Default: 30 seconds.
    pub time: Duration,
    /// TCP keep-alive interval (between probes).
    /// Default: 10 seconds.
    pub interval: Duration,
}

impl Default for KeepAliveConfig {
    fn default() -> Self {
        Self {
            time: DEFAULT_KEEP_ALIVE_TIME,
            interval: DEFAULT_KEEP_ALIVE_INTERVAL,
        }
    }
}

impl Default for TimeoutConfig {
    fn default() -> Self {
        Self {
            connect: DEFAULT_CONNECT_TIMEOUT,
            read_header: DEFAULT_READ_HEADER_TIMEOUT,
            read_ack: DEFAULT_READ_ACK_TIMEOUT,
            read_data: DEFAULT_READ_DATA_TIMEOUT,
            write: DEFAULT_WRITE_TIMEOUT,
            keep_alive: None,
            connect_total: DEFAULT_CONNECT_TOTAL_TIMEOUT,
            ping_write: DEFAULT_PING_WRITE_TIMEOUT,
            ping_interval: DEFAULT_PING_INTERVAL,
        }
    }
}

impl TimeoutConfig {
    /// Validate a configuration intended for the **client** side.
    ///
    /// Returns `Error::Config` when any deadline checked by
    /// [`TimeoutConfig::validate_server`] is zero, when `connect_total` is zero
    /// (the connect retry loop would have no budget), or when
    /// `ping_interval >= read_header` — pings would then be unable to keep the
    /// connection alive inside the peer's header-read window.
    pub fn validate(&self) -> Result<()> {
        self.validate_server()?;
        if self.connect_total == Duration::ZERO {
            return Err(Error::Config(
                "connect_total must be greater than zero".to_string(),
            ));
        }
        if self.ping_interval >= self.read_header {
            return Err(Error::Config(format!(
                "TimeoutConfig invariant violated: ping_interval ({:?}) >= read_header ({:?}). \
                Pings may not prevent server-side connection timeout.",
                self.ping_interval, self.read_header
            )));
        }
        Ok(())
    }

    /// Validate a configuration intended for the **server** side.
    ///
    /// A server never initiates pings — it only replies to them, using
    /// `ping_write` — and it never dials out, so `ping_interval`, `connect` and
    /// `connect_total` are unused server-side. The `ping_interval < read_header`
    /// invariant is therefore a client concern and is deliberately **not**
    /// enforced here: enforcing it would make a legitimately strict server
    /// (`read_header` of a few hundred milliseconds) impossible to configure
    /// without also setting a `ping_interval` the server never reads.
    ///
    /// Returns `Error::Config` when `ping_write` or `read_ack` is zero, because a
    /// zero deadline can never succeed.
    pub fn validate_server(&self) -> Result<()> {
        if self.ping_write == Duration::ZERO {
            return Err(Error::Config(
                "ping_write must be greater than zero".to_string(),
            ));
        }
        if self.read_ack == Duration::ZERO {
            return Err(Error::Config(
                "read_ack must be greater than zero".to_string(),
            ));
        }
        Ok(())
    }

    /// Set ping_interval with automatic clamping to maintain invariant.
    /// If interval >= read_header, it will be clamped to read_header - 1s
    /// (or read_header / 2 if read_header is small).
    pub fn with_ping_interval(mut self, interval: Duration) -> Self {
        self.ping_interval = interval;
        // Clamp to maintain ping_interval < read_header
        if self.ping_interval >= self.read_header {
            if self.read_header > Duration::ZERO {
                let clamped = self.read_header.saturating_sub(PING_CLAMP_SUBTRACTION);
                self.ping_interval = if clamped == Duration::ZERO
                    && self.read_header >= PING_CLAMP_HALVE_THRESHOLD
                {
                    self.read_header / PING_CLAMP_HALVE_DIVISOR
                } else {
                    clamped
                };
            } else {
                self.ping_interval = Duration::ZERO;
            }
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn with_ping_interval_clamps_when_interval_ge_read_header() {
        // Test that ping_interval is clamped when >= read_header
        let config = TimeoutConfig::default().with_ping_interval(Duration::from_secs(60)); // read_header default is 60s

        // Should be clamped to read_header - 1s = 59s
        assert_eq!(config.ping_interval, Duration::from_secs(59));
    }

    #[test]
    fn with_ping_interval_clamps_to_half_when_read_header_small() {
        // Test that ping_interval is clamped to read_header / 2 when read_header < 2s
        let config = TimeoutConfig {
            read_header: Duration::from_millis(500),
            ..Default::default()
        }
        .with_ping_interval(Duration::from_secs(10)); // 10s > 500ms

        // Should be clamped to 500ms / 2 = 250ms
        assert_eq!(config.ping_interval, Duration::from_millis(250));
    }

    #[test]
    fn with_ping_interval_does_not_change_when_valid() {
        // Test that valid ping_interval is not changed
        let config = TimeoutConfig::default().with_ping_interval(Duration::from_secs(30)); // 30s < 60s

        assert_eq!(config.ping_interval, Duration::from_secs(30));
    }

    #[test]
    fn default_read_ack_is_shorter_than_read_header() {
        let config = TimeoutConfig::default();
        assert_eq!(config.read_ack, DEFAULT_READ_ACK_TIMEOUT);
        assert_eq!(config.read_ack, Duration::from_secs(5));
        // The whole point of a dedicated ACK deadline: a peer withholding the
        // ACK must not occupy the task for the full read_header window.
        assert!(config.read_ack < config.read_header);
    }

    #[test]
    fn validate_returns_error_when_read_ack_is_zero() {
        let config = TimeoutConfig {
            read_ack: Duration::ZERO,
            ..Default::default()
        };
        let err = config.validate().unwrap_err();
        assert!(err.to_string().contains("read_ack"));
    }

    #[test]
    fn validate_returns_ok_when_valid() {
        let config = TimeoutConfig::default();
        let result = config.validate();
        assert!(result.is_ok());
    }

    #[test]
    fn validate_returns_error_when_invalid() {
        let config = TimeoutConfig {
            read_header: Duration::from_secs(10),
            ping_interval: Duration::from_secs(20),
            ..Default::default()
        };
        let result = config.validate();
        assert!(result.is_err());

        // Check error message
        let err = result.unwrap_err();
        let err_str = err.to_string();
        assert!(err_str.contains("ping_interval"));
        assert!(err_str.contains("read_header"));
    }

    #[test]
    fn validate_returns_error_when_equal() {
        // When ping_interval == read_header, it's invalid
        let config = TimeoutConfig {
            read_header: Duration::from_secs(10),
            ping_interval: Duration::from_secs(10),
            ..Default::default()
        };
        let result = config.validate();
        assert!(result.is_err());
    }
    #[test]
    fn validate_server_allows_strict_read_header() {
        // Regression: a strict server-side read_header must not be rejected just
        // because the default ping_interval (30 s) exceeds it. The server never
        // sends pings, so that invariant does not apply to it.
        let config = TimeoutConfig {
            read_header: Duration::from_millis(500),
            ..Default::default()
        };
        assert!(config.validate_server().is_ok());
        // The same config is still invalid for a client, which does send pings.
        assert!(config.validate().is_err());
    }

    #[test]
    fn validate_server_ignores_client_only_connect_total() {
        let config = TimeoutConfig {
            connect_total: Duration::ZERO,
            ..Default::default()
        };
        assert!(config.validate_server().is_ok());
        assert!(config.validate().is_err());
    }

    #[test]
    fn validate_server_rejects_zero_ping_write() {
        let config = TimeoutConfig {
            ping_write: Duration::ZERO,
            ..Default::default()
        };
        let err = config.validate_server().unwrap_err();
        assert!(err.to_string().contains("ping_write"));
    }

    #[test]
    fn validate_server_rejects_zero_read_ack() {
        let config = TimeoutConfig {
            read_ack: Duration::ZERO,
            ..Default::default()
        };
        let err = config.validate_server().unwrap_err();
        assert!(err.to_string().contains("read_ack"));
    }
}
