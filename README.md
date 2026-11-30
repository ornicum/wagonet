# wagonet

[![Crates.io](https://img.shields.io/crates/v/wagonet.svg)](https://crates.io/crates/wagonet)
[![Documentation](https://docs.rs/wagonet/badge.svg)](https://docs.rs/wagonet)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![Build Status](https://github.com/ornicum/wagonet/actions/workflows/ci.yml/badge.svg)](https://github.com/ornicum/wagonet/actions/workflows/ci.yml)

wagonet is a general-purpose async Rust library for building request/response
services over TCP and TLS. A working server takes just a few lines of code —
write a handler, start the server, much like Go's `net/http`. The payload can
be anything: JSON, XML, plain text, protobuf, `bincode`, or raw bytes.
wagonet speaks a compact binary protocol with receiver-driven flow control
and handles the socket plumbing — connections, framing, timeouts, keep-alive,
and graceful shutdown.

Two API levels:

- **High-level framework** — `Server` + `ProtocolCommandHandler`: implement one
  trait with business logic; the framework owns the accept loop, per-connection
  tasks, connection limits, and graceful shutdown.
- **Transport level** — `ClientTL`/`ClientTLS`, `ServerTL`/`ServerTLS`: full
  control over socket lifecycle and framing.

```toml
[dependencies]
wagonet = "0.9"
```

> ⚠️ **Plain TCP is unencrypted.** `ClientTL` and `ServerTL` transmit all
> commands, payloads, and statuses in the clear. Use `ClientTLS`/`ServerTLS`
> for confidentiality and integrity on untrusted networks.

## Why wagonet?

- **General purpose.** wagonet moves bytes and doesn't care what they are:
  JSON, XML, plain text, protobuf, `bincode`, or raw frames.
- **A server in a few lines.** Implement one trait with your business logic,
  hand it to `Server`, call `run()` — the framework owns the accept loop,
  per-connection tasks, connection limits, and graceful shutdown:

  ```rust
  let mut server = Server::new("0.0.0.0:8080".to_string(), 10 * 1024 * 1024);
  server.set_protocol_command_handler_factory(|| Box::new(MyHandler));
  server.run().await
  ```

- **Lean gRPC-style transport when you want it.** You can replace the HTTP/2
  layer of a gRPC-like architecture with a compact binary protocol directly
  over TCP/TLS — no code generation, no mandatory IDL (see the
  `prost_server`/`prost_client` examples). That is one use case among many.

## Features

- Custom binary protocol with **mandatory ACK flow control** on every frame boundary
- TCP & TLS; platform TLS via `native-tls`; minimum **TLS 1.2** explicitly pinned on client and server
- Secure TLS defaults: certificate validation ON; placeholder domain rejected before any network I/O
- Keep-alive: application-level ping task + optional OS-level TCP keep-alive (`socket2`)
- Connection reuse with health-aware reconnection
- Configurable timeouts (connect, connect_total, read_header, read_ack, read_data, write, ping_write, ping_interval), validated against the `ping_interval < read_header` invariant
- Buffer protection: declared sizes validated against `max_buffer_size` (10 MiB default) **before** allocation, on both sides
- No-answer mode (fire-and-forget)
- Graceful shutdown: idempotent, watch-channel based, with drain timeout
- Typed errors (`wagonet::Error`, `#[non_exhaustive]`), `wagonet::Result<T>`
- No `unwrap`/`panic!` in production code (verified by security audits)
- Clients implement `Clone`: clones share the connection and ping task; concurrent requests are serialized by an internal in-flight lock

## Quick Start

### High-level server

`ProtocolCommandHandler` is an `async_trait`, and wagonet does not re-export it —
so this example also needs `async-trait = "0.1"` in your `Cargo.toml`.

```rust
use async_trait::async_trait;
use wagonet::protocol_structs::ResponseStatus;
use wagonet::{ProtocolCommandHandler, Result, Server};

struct EchoHandler;

#[async_trait]
impl ProtocolCommandHandler for EchoHandler {
    // One handler instance per connection; `command == 0` (ping) never
    // reaches user code — it is handled by the transport.
    async fn run(&mut self, command: u32, data: Vec<u8>) -> Result<(ResponseStatus, Vec<u8>)> {
        match command {
            1 => Ok((ResponseStatus::Ok, data)), // echo
            // Err(_) -> Error status, empty payload, connection stays open
            _ => Err(format!("unknown command: {command}").into()),
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut server = Server::new("127.0.0.1:8080".to_string(), 10 * 1024 * 1024);
    server.set_protocol_command_handler_factory(|| Box::new(EchoHandler));

    // Optional: graceful shutdown from another task (e.g. Ctrl+C)
    let shutdown_handle = server.shutdown_handle();
    tokio::spawn(async move {
        tokio::signal::ctrl_c().await.ok();
        let _ = shutdown_handle.send(true);
    });

    server.run().await
}
```

### Client (plain TCP)

```rust
use wagonet::ClientTL;

#[tokio::main]
async fn main() -> wagonet::Result<()> {
    let mut client = ClientTL::new("127.0.0.1:8080".to_string());
    client.set_keep_alive(true).await; // reuse one connection + ping keep-alive

    // Multiple requests reuse the same connection
    let response = client.handle_message(1, b"hello").await?;
    println!("Response: {:?}", String::from_utf8_lossy(&response));

    let response2 = client.handle_message(1, b"world").await?;
    println!("Response 2: {:?}", String::from_utf8_lossy(&response2));

    client.disconnect().await
}
```

### Client (TLS)

```rust
use wagonet::ClientTLS;

#[tokio::main]
async fn main() -> wagonet::Result<()> {
    let mut client = ClientTLS::new("example.org:443".to_string());

    // Certificate validation is ON by default; the real domain is required.
    client.set_domain("example.org".to_string());

    // Self-signed certs, development ONLY:
    // client.danger_accept_invalid_certs(true);

    let response = client.handle_message(1, b"hello").await?;
    println!("Response: {} bytes", response.len());
    Ok(())
}
```

### Transport-level server

```rust
use wagonet::ServerTL;
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:8080").await?;

    loop {
        let (stream, addr) = listener.accept().await?;
        let (reader, writer) = stream.into_split();
        let mut server = ServerTL::new(reader, writer);

        tokio::spawn(async move {
            loop {
                match server.read_command().await {
                    // Ping (command=0) is handled inside read_command:
                    // the ACK is sent and Ok(None) is returned.
                    Ok(Some((cmd, size))) => {
                        let data = match server.receive_data(size).await {
                            Ok(d) => d,
                            Err(_) => break,
                        };
                        if server.send_data(1, Some(&data)).await.is_err() {
                            break;
                        }
                    }
                    Ok(None) => continue,
                    Err(_) => break,
                }
            }
            println!("{addr} disconnected");
        });
    }
}
```

## Protocol

All multi-byte integers are **big-endian**.

Framing table:

| Step | Direction | Frame | Layout |
|------|-----------|-------|--------|
| 1 | Client → Server | Request header | `command: u32` + `data_size: u32` (8 bytes) |
| 2 | Server → Client | Request ACK | `status: u8` (1 byte; `1` = ready, `7` = size exceeds server limit) |
| 3 | Client → Server | Request payload | `data_size` bytes (sent only after ACK status `1`) |
| 4 | Server → Client | Response header | `status: u8` + `data_size: u32` (5 bytes) |
| 5 | Client → Server | Response ACK | `status: u8` (1 byte, `1`) |
| 6 | Server → Client | Response payload | `data_size` bytes (sent only after ACK) |

The full exchange:

```mermaid
sequenceDiagram
    participant C as Client
    participant S as Server
    C->>S: 1. Request header (8 B): command u32, data_size u32
    S->>C: 2. ACK (1 B): status=1 ready (7 = too large)
    C->>S: 3. Request payload (data_size bytes)
    Note over S: handler.run(command, data)
    S->>C: 4. Response header (5 B): status u8, data_size u32
    C->>S: 5. ACK (1 B): status=1
    S->>C: 6. Response payload (data_size bytes)
```

> The ACK is a **mandatory** part of the wire protocol — the receiver-side
> flow-control gate. Neither side streams a payload until the receiver has
> validated the declared `data_size` against its own `max_buffer_size` and
> acknowledged readiness. This is the protocol's protection against
> oversized/unwanted data. Non-wagonet peers **MUST** implement the ACK step;
> otherwise the sender blocks until the configurable `read_ack` timeout
> expires (5 s by default, deliberately shorter than `read_header`) and the
> connection is dropped.

Status codes table (`ResponseStatus`):

| Value | Name | Meaning |
|-------|------|---------|
| 0 | Unknown | Unknown/unmapped status |
| 1 | Ok | Success (also the ACK "ready" value) |
| 2 | Finish | Success; close the connection after this response |
| 3 | Error | Application error; connection stays open |
| 4 | DatabaseError | Application-defined |
| 5 | InvalidCommand | Application-defined |
| 6 | InvalidData | Application-defined |
| 7 | InvalidDataSize | Declared size exceeds `max_buffer_size` |
| 8 | InvalidDataFormat | Application-defined |
| 9 | InvalidDataValue | Application-defined |
| 10 | InvalidDomain | Application-defined |
| 11 | InvalidRequest | Application-defined |
| 12 | InvalidResponse | Application-defined |
| 13 | InvalidSignature | Application-defined |

Ping: `command = 0, data_size = 0`; the server ACKs it with a 1-byte `status = 1` response automatically inside `read_command()` (user handlers never see pings). With `set_keep_alive(true)`, a background task pings every `ping_interval`. A ping with `data_size != 0` is a protocol violation.

No-answer mode: `set_command_has_answer(false)` /
`handle_message_with_no_answer()` switches the response frame to a 1-byte
status header with no payload. ⚠️ Compatible **only** with servers that send
no response frames at all; NOT compatible with wagonet's own
`Server`/`ServerTL`/`ServerTLS` `send_data` path (audit SI-09, documented limitation).

## Configuration

`TimeoutConfig` table (all fields, with defaults):

| Field | Default | Purpose |
|-------|---------|---------|
| `connect` | 10 s | One TCP connect attempt |
| `connect_total` | 30 s | Overall deadline for the connect retry loop |
| `read_header` | 60 s | Reading a request/response header |
| `read_ack` | 5 s | Reading the 1-byte ACK that gates each payload |
| `read_data` | 60 s | Reading a payload |
| `write` | 60 s | Writing headers/payloads |
| `ping_write` | 5 s | Server-side ping response write |
| `ping_interval` | 30 s | Client keep-alive ping period |
| `keep_alive` | `None` | Optional OS-level TCP keep-alive (`KeepAliveConfig`) |

Validation of `TimeoutConfig` happens on both sides, with side-appropriate
rules. Clients validate via `set_timeout_config(...).await?`
(`TimeoutConfig::validate`); servers validate via the synchronous
`set_timeout_config(...)?` (`TimeoutConfig::validate_server`). Both return
`Error::Config` on violation and keep the previously stored configuration when
they reject. The `ping_interval < read_header` invariant is **client-only** — a
server never sends pings, it only replies to them — so `validate_server` does
not enforce it, and a strict server `read_header` needs no `ping_interval`.
`TimeoutConfig::with_ping_interval()` clamps `ping_interval < read_header`
automatically.

`KeepAliveConfig`: `time` (TCP_KEEPIDLE, default 30 s), `interval`
(TCP_KEEPINTVL, default 10 s); applied when `keep_alive` is `Some(..)` and
client keep-alive is enabled.

Server knobs: `Server::new(address, max_buffer_size)`;
`set_max_connections(n)` (default **1024**, `0` = unlimited; excess clients
wait in the OS backlog, not rejected); `set_drain_timeout(d)` (default **5 s**
graceful-shutdown drain); `set_secure(pkcs12_bytes, password)` enables TLS;
`set_timeout_config(cfg) -> Result<()>`: configures per-connection timeouts
(`read_header`, `read_ack`, etc.) for connections accepted after this call;
validated with `TimeoutConfig::validate_server`; lowering `read_header` is the
built-in Slowloris mitigation.

`set_max_buffer_size(n) -> Result<()>`: default 10 MiB; reserves capacity
up-front (`try_reserve`), keeps the previous limit on failure.

## Memory budget

Payload buffers are sized from the declared `data_size` after validation
against `max_buffer_size` — pre-allocation is an intentional performance
trade-off. Worst-case memory ≈ `max_buffer_size × max_connections`
(defaults: 10 MiB × 1024 ≈ 10 GiB). Tune both values for your deployment.

## Security

- TLS ≥ 1.2 explicitly pinned (client connector and server acceptor);
  certificate validation ON by default; placeholder domain rejected before I/O
- Platform TLS stack (`native-tls` / system OpenSSL via `tokio-native-tls`);
  minimum supported OpenSSL **3.0.x / 1.1.1w+**; cipher-suite policy follows
  the platform (native-tls does not expose cipher selection); rustls migration
  is out of scope for 0.x (audit SM-07)
- No protocol-level authentication, replay protection, or sequencing (audit
  SM-09): TLS-only guarantees; on untrusted paths without TLS add nonces and
  sequence numbers in the application layer
- PKCS#12 password zeroization is the caller's responsibility (audit SM-08):
  clear it after `set_secure` returns (e.g. `zeroize` crate)
- No mutual TLS (client certificates): `native-tls` does not expose client
  auth; tracked in `TODO.md` (rustls migration)
- Connection accounting, rate limiting, per-IP limits are the **deployment's**
  responsibility (firewall/LB), not the library's
- Slowloris guidance: the only built-in mitigation is the `read_header`
  timeout (60 s default) — lower it for untrusted networks
- ACK withholding: waits for the mandatory 1-byte ACK are bounded by the
  `read_ack` timeout (5 s default, configurable), so a non-conforming peer
  cannot occupy a server task for the full `read_header` window
- Keep-alive holds idle connections open indefinitely by design; drop the
  client to release
- Full policy and reporting: [SECURITY.md](SECURITY.md)

## API reference

### ClientTL

```rust
impl ClientTL {
    pub fn new(address: String) -> Self
    pub fn set_max_buffer_size(&mut self, buffer_size: usize) -> Result<()>
    pub fn set_command_has_answer(&mut self, command_has_answer: bool)
    pub async fn set_keep_alive(&mut self, enabled: bool)
    pub async fn set_timeout_config(&mut self, timeout_config: TimeoutConfig) -> Result<()>
    pub fn timeout_config(&self) -> &TimeoutConfig
    pub async fn connect(&mut self) -> Result<()>
    pub async fn disconnect(&mut self) -> Result<()>
    pub async fn handle_message(&mut self, command: u32, request_data: &[u8]) -> Result<Vec<u8>>
    pub async fn handle_message_with_no_answer(&mut self, command: u32, request_data: &[u8]) -> Result<Vec<u8>>
    // + Clone (shared connection and ping task)
}
```

### ClientTLS

```rust
impl ClientTLS {
    // same as ClientTL, plus:
    pub fn danger_accept_invalid_certs(&mut self, accept_invalid_certs: bool)
    pub fn set_domain(&mut self, domain: String)
    // same as ClientTL:
    pub fn new(address: String) -> Self
    pub fn set_max_buffer_size(&mut self, buffer_size: usize) -> Result<()>
    pub fn set_command_has_answer(&mut self, command_has_answer: bool)
    pub async fn set_keep_alive(&mut self, enabled: bool)
    pub async fn set_timeout_config(&mut self, timeout_config: TimeoutConfig) -> Result<()>
    pub fn timeout_config(&self) -> &TimeoutConfig
    pub async fn connect(&mut self) -> Result<()>
    pub async fn disconnect(&mut self) -> Result<()>
    pub async fn handle_message(&mut self, command: u32, request_data: &[u8]) -> Result<Vec<u8>>
    pub async fn handle_message_with_no_answer(&mut self, command: u32, request_data: &[u8]) -> Result<Vec<u8>>
}
```

### ServerTL

```rust
impl ServerTL {
    pub fn new(reader: OwnedReadHalf, writer: OwnedWriteHalf) -> Self
    pub fn set_max_buffer_size(&mut self, max_buffer_size: usize) -> Result<()>
    pub fn set_timeout_config(&mut self, timeout_config: TimeoutConfig) -> Result<()>
    pub async fn read_command(&mut self) -> Result<Option<(u32, usize)>>
    pub async fn receive_data(&mut self, buf_size: usize) -> Result<Vec<u8>>
    pub async fn send_data(&mut self, status: u8, buf: Option<&[u8]>) -> Result<()>
}
// ServerTLS is the TLS counterpart (over a pinned TLS stream).
```

### Server

```rust
impl Server {
    pub fn new(address: String, max_buffer_size: usize) -> Server
    pub fn set_secure(&mut self, identity: &[u8], password: &str) -> Result<(), Box<dyn Error + Send + Sync>>
    pub fn set_protocol_command_handler_factory<F>(&mut self, factory: F)
    where F: Fn() -> Box<dyn ProtocolCommandHandler> + Send + Sync + 'static
    pub fn set_max_connections(&mut self, max_connections: usize)
    pub fn set_drain_timeout(&mut self, duration: Duration)
    pub fn set_timeout_config(&mut self, timeout_config: TimeoutConfig) -> Result<()>
    pub fn timeout_config(&self) -> &TimeoutConfig
    pub fn shutdown(&self)
    pub fn shutdown_handle(&self) -> watch::Sender<bool>
    pub async fn run(&mut self) -> Result<(), Box<dyn Error + Send + Sync>>
}

// In this section, `Result` is `wagonet::Result<T>` (an alias for
// `std::result::Result<T, wagonet::Error>`); the two `Box<dyn Error>`
// signatures are legacy and tracked in `TODO.md`.

#[async_trait]
pub trait ProtocolCommandHandler: Send + Sync + 'static {
    async fn run(&mut self, command: u32, data: Vec<u8>) -> Result<(ResponseStatus, Vec<u8>)>;
}
```

## Architecture

See [docs/architecture.md](docs/architecture.md) for:
- Component diagrams
- Connection lifecycle state machine
- Request/response sequence diagrams
- Error handling flows
- Security analysis

## Examples

See [examples/](examples/) directory. Run any of them with
`cargo run --example <name>`:

Transport level:

- `simple_server` - Basic TCP server
- `simple_client` - Basic TCP client
- `tls_server` - TLS server
- `tls_client` - TLS client with certificate validation
- `no_answer_mode` - Fire-and-forget commands
- `ping_example` - Application-level keep-alive pings over TCP
- `ping_tls_example` - Application-level keep-alive pings over TLS

Framework:

- `high_level_server` - Echo server on the `Server` framework with a custom `ProtocolCommandHandler`
- `high_level_client` - Multiple requests over a single keep-alive connection
- `shutdown_example` - Graceful shutdown via `shutdown()` / `shutdown_handle()`

Protobuf payloads (`prost`):

- `prost_server` - gRPC-like server with `prost`-encoded messages
- `prost_client` - Protobuf encode/decode against `prost_server`

## Testing

```bash
cargo test --all-targets
cargo test --doc
# 5 test suites (75 passing, 1 ignored):
# - Unit tests (src/lib.rs): 48 tests
# - Framework tests: 18 tests
# - Integration tests: 5 tests
# - Keep-alive tests: 3 tests
# - Backward-compat tests: 2 tests (1 ignored)
# Doc-tests: 6 passing
```

## MSRV

Rust 1.88 or later (edition 2024)

## Contributing + Code of Conduct + Security Policy

- [Contributing](CONTRIBUTING.md)
- [Code of Conduct](CODE_OF_CONDUCT.md)
- [Security Policy](SECURITY.md)

## License

Licensed under either of

- MIT License ([LICENSE-MIT](LICENSE-MIT) or http://opensource.org/licenses/MIT)
- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or http://www.apache.org/licenses/LICENSE-2.0)

at your option.

## Support

<details>
<summary>Support wagonet development (crypto donations)</summary>

If wagonet saves you time, consider supporting its development. Donations help
cover maintenance and new features — any amount is appreciated.

Use the copy button on an address block, or scan its QR code with your wallet app.

**BTC**

```
bc1qxwza0dgz8hgkn7x3lkadc7kpydc0gqz9vdc0ny
```

![BTC QR](https://raw.githubusercontent.com/ornicum/wagonet/main/assets/donate/btc.png)

**ETH / USDT / USDC (ERC-20)**

```
0xCDFfC3fe54401ebb498f71A37D8f11AD03fc3b1a
```

![ERC-20 QR](https://raw.githubusercontent.com/ornicum/wagonet/main/assets/donate/eth-erc20.png)

**USDT (TRC-20)**

```
TEs1FDVUA1j2c63jQ67UuVaTYZMGYQwF2h
```

![USDT TRC-20 QR](https://raw.githubusercontent.com/ornicum/wagonet/main/assets/donate/usdt-trc20.png)

**SOL**

```
GrokXv6weLcdxQP4yYce6Y3XgqNpkin5deW5J3v8gKbk
```

![SOL QR](https://raw.githubusercontent.com/ornicum/wagonet/main/assets/donate/sol.png)

**TON**

```
UQAoypedV_5MGSdpaWkjmX4gUK1nXjcNmOtHI-SepML0Y65u
```

![TON QR](https://raw.githubusercontent.com/ornicum/wagonet/main/assets/donate/ton.png)

Send funds **only on the network listed for each address** — a transfer on any
other network may be permanently lost. Double-check the address before sending.

</details>