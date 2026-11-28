# wagonet Architecture

## Overview

wagonet exposes two API levels:

- **High-level framework**: `Server` + `ProtocolCommandHandler` + a per-connection `ConnectionHandler` task. The server accepts TCP (or TLS) connections, spawns one task per connection, and drives the binary request/response protocol; the application only implements command handling.
- **Transport level**: `ClientTL`/`ClientTLS` and `ServerTL`/`ServerTLS`, for direct fine-grained control of individual connections without the server framework.

The payload format is user-defined: wagonet frames messages (header, declared `data_size`, payload) and leaves interpretation to the application. Keep-alive / connection reuse is covered in the sections below.

## Components

```mermaid
graph TB
    subgraph ServerSide["Server side (high-level framework)"]
        Server["Server"]
        Listener["TcpListener"]
        Acceptor["TlsAcceptor, optional via set_secure (PKCS#12 identity)"]
        Factory["ProtocolCommandHandler factory"]
        Sem["Semaphore: max_connections (default 1024, 0 = unlimited)"]
        Watch["shutdown watch channel"]
        Drain["drain_timeout (default 5 s)"]
        CH["ConnectionHandler: one spawned task per connection"]
        PH["ProtocolHandler"]
        TR["Transport trait"]
        STL["ServerTL (plain TCP)"]
        STLS["ServerTLS (TLS)"]
    end

    subgraph ClientSide["Client side (transport level)"]
        App["Application code"]
        CTL["ClientTL / ClientTLS"]
        PS["PingState: background ping task"]
        Stream["shared stream: Arc + Mutex + Option"]
        InFlight["in_flight mutex: serializes ping vs request"]
    end

    Server --> Listener
    Server --> Acceptor
    Server --> Factory
    Server --> Sem
    Server --> Watch
    Server --> Drain
    Server -->|"accept, then spawn task"| CH
    CH -->|"runs handle_next in a loop"| PH
    PH -->|"read_command, receive_data, handler.run, send_response"| TR
    TR -.->|"implemented by"| STL
    TR -.->|"implemented by"| STLS
    CH -->|"plain TCP transport"| STL
    CH -->|"TLS transport"| STLS

    App -->|"handle_message()"| CTL
    CTL -->|"lazy connect with retry"| Stream
    PS -->|"pings every ping_interval"| Stream
    CTL -->|"held around each request"| InFlight
    PS -->|"try_lock, skips cycle if busy"| InFlight
    Stream <-->|"binary protocol frames"| STL
```

Component notes:

- **`Server`** owns the `TcpListener`, an optional `TlsAcceptor` (enabled via `set_secure` from a PKCS#12 identity), the `ProtocolCommandHandler` factory (invoked once per connection), a `Semaphore` limiting concurrency to `max_connections` (default 1024, `0` = unlimited), a shutdown `watch` channel, `drain_timeout` (default 5 s), and a `TimeoutConfig` applied to every accepted connection.
- **`ConnectionHandler`** is the per-connection spawned task; it runs the `ProtocolHandler::handle_next` loop and applies the `Server`'s `max_buffer_size` and `TimeoutConfig` to the transport it builds (`ServerTL` or `ServerTLS`); a configuration the transport rejects fails that single connection with `Error::Config` rather than the whole server. Application handler errors become an `Error` status response and the connection stays open; transport errors close the connection.
- **`ProtocolHandler`** orchestrates `read_command` → `receive_data` → `handler.run` → `send_response` over the `Transport` trait, which is implemented by `ServerTL` and `ServerTLS`.
- **`ClientTL`/`ClientTLS`** connect lazily on first use, retrying up to `DEFAULT_MAX_CONNECT_RETRIES = 10` times at a fixed 1 s delay, with the whole loop bounded by `connect_total`. A `PingState` background task shares the stream via `Arc<Mutex<Option<Stream>>>`, and an `in_flight` mutex serializes pings against requests. `Clone` shares the connection and the ping task.
- **Keep-alive (TCP level)**: when keep-alive is enabled, `ClientTL` configures OS-level TCP keep-alive probes via `socket2` (`TcpKeepalive` with `time`/`interval` from `KeepAliveConfig`, i.e. `TCP_KEEPIDLE`/`TCP_KEEPINTVL`); without it, the connection serves a single request and is then shut down.

## Connection Lifecycle

```mermaid
stateDiagram-v2
    [*] --> Created: ClientTL / ClientTLS constructed
    Created --> Connecting: handle_message() or connect()
    Connecting --> Connected: TCP connect + optional TLS
    Connected --> Connected: keep_alive=true & handle_message()
    Connected --> Disconnecting: disconnect() called
    Disconnecting --> Disconnected: shutdown() + stream=None
    Disconnected --> [*]
```

## Wire Protocol

All integers big-endian. The wire protocol uses a bidirectional ACK lock-step:

| Direction | Frame | Size | Description |
|---|---|---|---|
| Client → Server | Request Header | 8 B | `command: u32`, `data_size: u32` |
| Server → Client | Request ACK | 1 B | `status`: `1` = ready, `7` = size exceeds server `max_buffer_size` |
| Client → Server | Request Payload | `data_size` B | Stream of payload bytes |
| Server → Client | Response Header | 5 B | `status: u8`, `data_size: u32` |
| Client → Server | Response ACK | 1 B | `status = 1`; sent before status validation |
| Server → Client | Response Payload | `data_size` B | Stream of response bytes |
| Either | Ping | 8 B | `command = 0, data_size = 0`; server auto-ACKs with `status = 1` |
| Either | No-answer | 1 B | Default header only, no payload. Incompatible with wagonet's `send_data` path. |

### Sequence Diagram

```mermaid
sequenceDiagram
    participant App
    participant ClientTL
    participant Socket
    participant Server

    App->>ClientTL: handle_message(cmd, data)
    alt connection exists
        ClientTL->>ClientTL: reuse stream
    else no connection
        ClientTL->>Socket: connect() + setsockopt keepalive
        Socket->>Server: TCP SYN
        Server-->>Socket: TCP SYN-ACK
        Socket-->>ClientTL: connected
    end
    ClientTL->>Server: request header (8 B): command u32, data_size u32
    Server-->>ClientTL: request ACK (status 1 = ready, or 7 = size exceeds max_buffer_size)
    alt size exceeds max_buffer_size
        ClientTL-->>App: ResponseError, abort
    else ACK received (status 1)
        ClientTL->>Server: request payload (data_size bytes)
        Server->>ClientTL: response header (status: u8, data_size: u32)
        ClientTL->>Server: response ACK (status = 1, sent before validation)
        Server->>ClientTL: response payload
    end
    alt ping (command = 0, data_size = 0)
        Note right of Server: server auto-ACKs with status = 1, returns Ok(None)
    else no-answer mode (command_has_answer = false)
        Note right of Server: 1-byte default header, no payload
    end
```

Status codes: reference `ResponseStatus` (0 = Unknown, 1 = Ok, 2 = Finish — closes connection after response, 3 = Error, 4–13 = application-defined, 7 = InvalidDataSize used by the transport).

## Error Handling & Retry Logic

```mermaid
flowchart TD
    Start["handle_message called"] --> Connected{"keep_alive && stream.is_some?"}
    Connected -->|Yes| Reuse["Reuse existing connection"]
    Connected -->|No| Connect["connect()"]
    Reuse --> SendRecv["try_send_receive"]
    Connect --> SendRecv
    SendRecv --> Success{"OK?"}
    Success -->|Yes| Return["Return response"]
    Success -->|No| Error["Return error"]

    subgraph NoRetry["No built-in retry"]
    RetryNote["Retrying is the caller's responsibility"]
    end
```

## Server Shutdown Sequence

1. `Server::shutdown()` or `shutdown_handle()` sends signal via watch channel.
2. Accept loop breaks on next iteration (or immediately for `shutdown_handle`).
3. `run()` waits up to `drain_timeout` for in-flight connection tasks to finish.
4. Tasks still running after drain timeout are `abort()`ed.
5. File descriptors are closed via `Drop` (note: no TLS `close_notify` on abort; tracked in TODO.md).

## Key Implementation Details

### TimeoutConfig / KeepAliveConfig

The field list, the defaults and the per-field rationale live in exactly one
place: the `TimeoutConfig` rustdoc in `src/timeout_config.rs`, rendered on
docs.rs. The default table for readers is in `README.md` under
**Configuration**. Neither is repeated here on purpose — duplicated lists are
what drift out of sync with the code.

Validation is side-aware. `TimeoutConfig::validate()` is used by clients and
enforces the zero-deadline checks plus `ping_interval < read_header`.
`TimeoutConfig::validate_server()` is used by `ServerTL` / `ServerTLS` and
enforces only the zero-deadline checks: a server never initiates pings and never
dials out, so `ping_interval`, `connect` and `connect_total` do not apply to it.

### Usage Example

List only the fields you actually want to change; everything else keeps its
default through `..Default::default()`.

**Server** — the high-level framework. `Server::set_timeout_config` is
synchronous and validates with `TimeoutConfig::validate_server`, so a strict
`read_header` needs no `ping_interval`: a server never initiates pings.
`ProtocolCommandHandler` is an `async_trait`, and wagonet does not re-export it,
so your own `Cargo.toml` needs `async-trait = "0.1"` alongside `wagonet`.

```rust
use async_trait::async_trait;
use wagonet::protocol_structs::ResponseStatus;
use wagonet::{ProtocolCommandHandler, Result, Server, TimeoutConfig};
use std::time::Duration;

struct EchoHandler;

#[async_trait]
impl ProtocolCommandHandler for EchoHandler {
    // `command == 0` is the keep-alive ping; the transport answers it
    // automatically, so it never reaches this method.
    async fn run(&mut self, command: u32, data: Vec<u8>) -> Result<(ResponseStatus, Vec<u8>)> {
        match command {
            1 => Ok((ResponseStatus::Ok, data)), // echo the payload back
            _ => Err(format!("unknown command: {command}").into()),
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut server = Server::new("127.0.0.1:8080".to_string(), 10 * 1024 * 1024);
    server.set_protocol_command_handler_factory(|| Box::new(EchoHandler));

    // Stricter header read on an untrusted network (Slowloris mitigation).
    // Rejected with Error::Config if unusable; the previous config survives.
    server.set_timeout_config(TimeoutConfig {
        read_header: Duration::from_secs(10),
        ..Default::default()
    })?;

    server.run().await
}
```

The same configuration applies at the transport level:
`ServerTL::set_timeout_config` and `ServerTLS::set_timeout_config` are
synchronous and validated identically.

**Client** — connect and call. `ClientTL::set_timeout_config` is `async` and
validates with `TimeoutConfig::validate`, which additionally enforces
`ping_interval < read_header`.

```rust
use wagonet::{ClientTL, KeepAliveConfig, TimeoutConfig};
use std::time::Duration;

#[tokio::main]
async fn main() -> wagonet::Result<()> {
    let mut client = ClientTL::new("127.0.0.1:8080".to_string());

    // Application-level keep-alive: a background task pings the server every
    // `ping_interval` so an idle connection is not dropped by the server's
    // `read_header` timeout. Unrelated to the OS-level TCP keep-alive below.
    client.set_keep_alive(true).await;

    client.set_timeout_config(TimeoutConfig {
        // Budget for reading a response header; the client's own `read_ack`
        // (5 s by default) bounds the wait for the server's request ACK.
        read_header: Duration::from_secs(10),
        // Must stay below `read_header`; `TimeoutConfig::with_ping_interval()`
        // clamps it automatically if you would rather not compute it.
        ping_interval: Duration::from_secs(5),
        // OS-level TCP keep-alive probes (TCP_KEEPIDLE / TCP_KEEPINTVL).
        keep_alive: Some(KeepAliveConfig {
            time: Duration::from_secs(60),
            interval: Duration::from_secs(15),
        }),
        ..Default::default()
    }).await?;

    // Multiple requests reuse the same connection.
    let resp1 = client.handle_message(1, b"hello").await?;
    let resp2 = client.handle_message(2, b"world").await?;
    println!("{} bytes, then {} bytes", resp1.len(), resp2.len());

    client.disconnect().await
}
```

## Security Considerations

1. **TLS Validation**: `ClientTLS::new()` defaults to `accept_invalid_certs: false` - certificate validation enabled by default
2. **No Health-Check Byte Consumption**: Removed problematic health-check that consumed wire bytes
3. **Connection lifecycle**: Stream is cleared on failure; caller is responsible for retries
4. **Resource Cleanup**: `disconnect()` clears stream on both success and error paths
5. **No Secrets in Logs**: All logging uses fixed strings and error codes only
6. **Minimum TLS environment**: wagonet relies on the platform TLS stack (`native-tls` / system OpenSSL via `tokio-native-tls`); it does not vendor a TLS implementation. Minimum supported OpenSSL is **3.0.x / 1.1.1w+**. Cipher-suite policy follows platform defaults, and the minimum protocol version is pinned to TLS 1.2 (see item 11); a rustls migration is out of scope for 0.x (audit SM-07).
7. **No protocol-level authentication, replay protection, or sequencing**: the wire protocol provides none of these guarantees of its own; they are TLS-only. Applications on untrusted paths without TLS must add nonces and sequence numbers themselves (audit SM-09).
8. **Keep-alive holds idle connections indefinitely**: the ping keep-alive intentionally keeps connections open as long as pings succeed; there is no idle cap by design (WONTFIX-by-design). Applications needing an idle timeout should drop the client (September audit item).
9. **No-answer mode limitation**: `set_command_has_answer(false)` is compatible only with servers that send no response frames at all; it is **not** compatible with wagonet's own `Server`/`ServerTL`/`ServerTLS` `send_data` path, which sends a response-header ACK (audit SI-09, documented limitation until a wire flag is designed).
10. **Shutdown idempotency**: `Server::shutdown()` and `shutdown_handle()` are idempotent; a send failure when no receiver remains is logged at `tracing::debug!` rather than silently dropped (audit SM-12).
11. **Minimum TLS 1.2 pinned**: Explicitly pinned via `min_protocol_version(Some(Protocol::Tlsv12))` on the client connector and server acceptor (native-tls already defaults to TLS 1.2; the explicit pin protects against backend default changes).
12. **Memory budget**: Worst case ≈ `max_buffer_size` (10 MiB default) × `max_connections` (1024 default). Pre-allocation sized by the declared `data_size` after validation is an intentional performance trade-off and a frozen design decision — it is not to be redesigned into chunked reads.
13. **Slowloris**: Built-in mitigation is the `read_header` timeout for header reads and the shorter `read_ack` timeout for the ACK phase; lower them on untrusted networks; rate limiting is a deployment concern.
14. **Mandatory ACK contract**: The wire protocol requires an ACK in both directions at every step (request ACK and response ACK); without it, the protocol deadlocks (see Wire protocol section). Each ACK wait is bounded by the configurable `read_ack` timeout (5 s by default) rather than the longer `read_header` window, which is what limits the impact of a peer that withholds the ACK.
