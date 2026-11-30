# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.9.4] - 2026-11-30

### Fixed

- **Mermaid diagrams in `docs/architecture.md` failed to render on GitHub.**
  Three separate syntax errors, each fatal to its diagram:
  - `[*] --> Created: ClientTL::new()` in the lifecycle `stateDiagram-v2` — a
    transition label ends at the first colon, so `::` aborted the parse.
  - a `;` inside a `Note` in the request/response `sequenceDiagram` — `;` is a
    statement separator, so the remainder of the note was parsed as a new
    statement and the diagram failed.
  - unquoted parentheses in `flowchart` node labels, e.g. `Connect[connect()]`
    and `RetryNote[Note: ...; ...]`. Every label in that flowchart is now
    quoted, which is the form that tolerates parentheses, colons and
    semicolons.

- README: fixed the TLS client Quick Start example (`Ok()` → `Ok(())`; the
  old form does not compile) and corrected the Testing section: 5 binary
  test suites with 75 passing + 1 ignored, plus 6 doc-tests (previously
  claimed "6 test suites" while listing five and omitting doc-tests).
  Counts verified against actual `cargo test --all-targets` / `cargo test --doc`
  runs.

### Added

- **`.github/scripts/validate_mermaid.cjs`** — validates every mermaid block in
  the published markdown with mermaid's own parser rather than pattern matching,
  and runs in CI as the `mermaid diagrams` job. Pattern checks had already
  missed all three errors above, so the parser is now the authority. With no
  arguments it scans every published markdown file, so diagrams added later are
  covered without editing CI; internal working documents are excluded.
- `.gitignore`: `node_modules/`, used only by the local diagram validator.
- README: collapsible **Support** section at the bottom of the page with crypto
  donation addresses (USDT TRC-20, ETH/USDT/USDC ERC-20, BTC, SOL, TON) and scannable
  QR codes, collapsed by default. All addresses passed checksum verification and
  every QR was round-trip decoded before publication.
- `.github/FUNDING.yml`: crypto-only `custom` link to the README Support section,
  enabling the GitHub **Sponsor** button without any fiat platform.
- `assets/donate/`: QR code PNGs for the five donation addresses.

### Changed

- README: reworked the opening and positioning. The page now presents
  wagonet as a general-purpose async request/response library: any payload
  (JSON, XML, plain text, protobuf, `bincode`, raw bytes), a high-level
  server in a few lines of code (Go `net/http` style, with a minimal
  three-line snippet). The gRPC comparison moved into "Why wagonet?" as one
  optional use case — replacing the HTTP/2 layer with a lean binary
  protocol — instead of leading the page or defining the library.
- Crate description aligned with the new general-purpose positioning:
  `Cargo.toml` and the crate-root rustdoc now read "General-purpose async
  Rust library for request/response services over TCP/TLS with a compact
  binary protocol" instead of "High-performance async TCP/TLS transport
  library with custom protocol". This is the text shown on crates.io and
  docs.rs.

## [0.9.3] - 2026-11-28

### Fixed

- **`ClientTL` doc example did nothing.** It called the `async fn` setters
  `set_keep_alive` and `set_timeout_config` without `.await`, so both futures
  were created and immediately dropped: keep-alive was never enabled and the
  timeout configuration was never applied. The block is `rust,no_run`, so it
  still compiled and the defect was invisible to `cargo test --doc`.
- **`ClientTLS` doc example discarded its `Result`.** `set_timeout_config(…).await;`
  was missing the `?`, so a rejected configuration was silently ignored instead
  of propagated.
- **Duplicated `# Features` block in the `ClientTL` rustdoc**, which rendered the
  same list twice on docs.rs.

### Documentation

- Corrected the stale timeout field lists on `ClientTL`, `ClientTLS` and their
  `set_timeout_config` methods: `read_ack`, `connect_total`, `ping_write` and
  `ping_interval` were missing.
- `docs/architecture.md` usage example listed all nine `TimeoutConfig` fields
  with values identical to their defaults, teaching nothing and implying every
  field must be set. It now overrides only what matters via
  `..Default::default()`, keeps `ping_interval < read_header` satisfied, and
  distinguishes the application-level ping from OS-level TCP keep-alive.
- `docs/architecture.md` usage example showed only a client, with the server
  side deferred to a cross-reference. It now shows the high-level `Server`
  example first — including the synchronous, `validate_server`-checked
  `Server::set_timeout_config` — followed by the client.
- Documented that `ProtocolCommandHandler` is an `async_trait` which wagonet does
  **not** re-export, so a `async-trait` dependency is required in the consumer's
  own `Cargo.toml`. Without this note the high-level server example fails to
  compile with `unresolved import async_trait`. Noted in both `README.md` and
  `docs/architecture.md`.
- Unit corrected from "10 MB" to **10 MiB** in seven places across `src/`,
  matching `README.md`, `SECURITY.md` and `docs/architecture.md`.

### Added

- **Docs consistency guards** (`.github/scripts/check_docs_consistency.py`, run
  by the CI `check` job). Every defect fixed in this release was a *copy* of a
  fact drifting away from its source, so the duplicates are now enforced rather
  than merely corrected once. The guards fail the build on: an MSRV in
  `README.md` or `CONTRIBUTING.md` that disagrees with `rust-version` in
  `Cargo.toml`; a hardcoded Rust toolchain in CI; `MB` where the value is
  `10 MiB`; a doc example calling `set_keep_alive` / `set_timeout_config` /
  `set_max_buffer_size` that ends in a bare `;`, silently dropping the future or
  the `Result`; a heading duplicated inside one doc block; and any reference to
  an internal-only file from a published file.

### Changed

- **Duplicated documentation removed so each fact has one source of truth.**
  `docs/architecture.md` no longer reproduces the `TimeoutConfig` struct and the
  twelve `DEFAULT_*` values — those live in the `timeout_config` rustdoc, with
  the reader-facing table in `README.md`. The `# Features` lists on `ClientTL`
  and `ClientTLS` no longer enumerate timeout fields (they went stale twice);
  the crate-root feature list no longer restates field names or numeric
  defaults; the OpenSSL support matrix is stated once, in `SECURITY.md`.
- The CI `msrv` job now reads the toolchain version from `Cargo.toml`
  (`rust-version`) instead of hardcoding it, so the declared MSRV and the
  verified MSRV can no longer diverge.

Documentation and CI only: no API or behaviour change.

## [0.9.2] - 2026-11-28

### Documentation

- **Crate-level Quick Start rewritten.** The docs.rs front page showed only a
  client connecting to `127.0.0.1:8080`, with no server defined anywhere on the
  page, so the example could not be run as written. It also opened with timeout
  and keep-alive configuration boilerplate before the first request. The Quick
  Start now shows the high-level `Server` framework first — the primary API —
  followed by a minimal client, and points at the `timeout_config` module instead
  of inlining configuration.
- Clarified that `set_keep_alive` enables the **application-level ping task**,
  which is distinct from OS-level TCP keep-alive (`KeepAliveConfig`); the two were
  previously shown together without distinction.
- Replaced the vague "symmetric client/server logic" feature bullet with the
  actual guarantee: every type has matching plain-TCP and TLS variants
  (`ClientTL`/`ClientTLS`, `ServerTL`/`ServerTLS`) sharing the same API.
- `CONTRIBUTING.md`: corrected the stated MSRV from 1.85 to **1.88**. The old
  value contradicted `Cargo.toml`, `README.md` and the CI MSRV job, and a
  contributor following it would hit `E0658` errors from `let`-chains.

Documentation-only release: no API or behaviour change.

## [0.9.1] - 2026-11-28

### Documentation

- **Crate-level documentation corrections**: fixed the Quick Start example in `src/lib.rs` which called async `set_keep_alive` and `set_timeout_config` without `.await` (keep-alive was never enabled, config never applied); corrected the false claim that wagonet does not enforce a minimum TLS version (TLS 1.2 is pinned on both client connector and server acceptor); updated the stale timeout/feature list to include `read_ack`, `connect_total`, `ping_write`, `ping_interval`, plus the mandatory ACK flow control and the high-level `Server` framework.
- **Added module and item documentation**: `//!` module docs for `client_tl`, `client_tls`, `server_tl`, `server_tls`, `protocol_structs`, and `timeout_config`; doc comments on previously undocumented public items across the public API.
- **Enabled `#![warn(missing_docs)]`**: undocumented public items now fail CI via `cargo clippy --all-targets -- -D warnings`.

### Fixed

- **Removed dead commented-out License block** from `src/lib.rs` that rendered nowhere.

## [0.9.0] - 2026-11-27


### Security Fixes

- **OOM via unbounded data_size (CRITICAL)**: `RequestHeader::decode` and `ResponseHeader::decode` now validate `data_size` against the connection's `max_buffer_size` (configurable via `set_max_buffer_size`) before any allocation, returning `Error::BufferOverflow` if exceeded. This prevents DoS via malicious oversized payloads. The separate `max_data_size` field was removed to avoid confusing duplication with `max_buffer_size`.

- **Ping old-format DoS (HIGH)**: Server now rejects Ping commands (command=0) with `data_size != 0` with `Error::Protocol("Ping must have data_size=0")`. Previously, a malicious ping response with large `data_size` could force the client to read/discard up to 4 GiB of data.

- **Non-blocking Drop (HIGH)**: `PingState::stop_ping_task()` is now synchronous (was `async fn` with 5s timeout wait). `Drop` implementations for `ClientTL` and `ClientTLS` no longer block - they only set the stop flag and abort the task handle. This eliminates potential deadlock when dropping clients in async contexts.

- **ACK-withholding stall (MEDIUM)**: waits for the mandatory 1-byte ACK now use a dedicated `TimeoutConfig::read_ack` deadline (5 s by default) instead of `read_header` (60 s). This applies in both directions: `ServerTL::send_data` / `ServerTLS::send_data` waiting for the client's response ACK, and `ClientTL` / `ClientTLS` waiting for the server's request ACK. Previously a peer that read a response header but never ACKed could occupy a server task for the full 60 s. The ACK step itself is unchanged and remains mandatory; only its deadline is new, and it is user-configurable.

### Documentation

- **Minimum TLS environment (SM-07)**: document that wagonet relies on the platform TLS stack (`native-tls` / system OpenSSL); minimum supported OpenSSL is 3.0.x / 1.1.1w+; cipher and TLS-version policy follow platform defaults; rustls migration out of scope for 0.x.
- **PKCS#12 password zeroization (SM-08)**: document `set_secure` password handling is the caller's responsibility; the library does not zeroize caller-owned memory; recommend application-layer secret handling (e.g. `zeroize`).
- **No protocol-level authentication/replay/sequencing (SM-09)**: document the wire protocol provides none of these guarantees of its own; they are TLS-only; applications on untrusted paths without TLS must add nonces/sequence numbers themselves.
- **Shutdown idempotency + checked send (SM-12)**: `Server::shutdown()` now logs a `tracing::debug!` message when signaled with no active receivers instead of silently dropping; document shutdown is idempotent on `shutdown()` and `shutdown_handle()`.
- **No-answer mode compatibility limitation (SI-09)**: document that `set_command_has_answer` / `handle_message_with_no_answer` are compatible only with servers that send no response frames at all; not compatible with wagonet's own `Server`/`ServerTL`/`ServerTLS` `send_data` path; documented limitation until a wire flag is designed.
- **Keep-alive indefinite WONTFIX-by-design**: document the ping keep-alive intentionally holds idle connections open indefinitely with no idle cap; applications needing an idle timeout should drop the client.
### Refactoring

- **Removed `max_data_size` from `TimeoutConfig`**: The duplicate `max_data_size` field (which duplicated `max_buffer_size` semantics) has been removed. Data size limits now use the connection's `max_buffer_size` exclusively, configurable via `set_max_buffer_size()`. This eliminates confusion where users could increase buffer size but data would still be rejected at 10 MB.

### Breaking Changes

- **`TimeoutConfig` gained a `read_ack` field**: exhaustive struct literals must list it.

  **Migration:**

  ```rust
  // OLD CODE (does not compile: missing field `read_ack`):
  let cfg = TimeoutConfig {
      connect: Duration::from_secs(10),
      read_header: Duration::from_secs(60),
      read_data: Duration::from_secs(60),
      write: Duration::from_secs(60),
      keep_alive: None,
      connect_total: Duration::from_secs(30),
      ping_write: Duration::from_secs(5),
      ping_interval: Duration::from_secs(30),
  };

  // NEW CODE: add `read_ack`, or use `..Default::default()`:
  let cfg = TimeoutConfig {
      read_ack: Duration::from_secs(5),
      ..Default::default()
  };
  ```

- **`read_command` return type changed**: `Result<(u32, usize)>` → `Result<Option<(u32, usize)>>`
  
  The function now automatically handles Ping (command=0, data_size=0) internally:
  - Sends 1-byte ACK response
  - Returns `Ok(None)` to caller
  - Caller simply continues the loop

  **Migration:**

  ```rust
  // OLD CODE (does not compile):
  while let Ok((cmd, size)) = server.read_command().await {
      let data = server.receive_data(size).await?;
      server.send_data(0, Some(&data)).await?;
  }

  // NEW CODE:
  while let Some((cmd, size)) = server.read_command().await? {
      let data = server.receive_data(size).await?;
      server.send_data(0, Some(&data)).await?;
  }
  // Ping (command=0) is handled automatically:
  // - ACK is sent inside read_command
  // - None is returned
  // - Loop simply continues
  ```

- **`PingState` fields privatized**: All 6 fields (`last_activity`, `in_flight`, `task_handle`, `should_stop`, `config`, `timeout_config`) are now private. Added getters (`last_activity()`, `in_flight()`, `config()`, `timeout_config()`, `should_stop()`, `task_handle()`) and mutation methods (`set_should_stop()`, `take_task_handle()`).

- **`TimeoutConfig::validate()` return type changed**: `()` → `Result<()>`. Now returns `Error::Config` when invariant `ping_interval < read_header` is violated.

- **`TimeoutConfig::with_ping_interval()` added**: New builder method with automatic clamping to maintain `ping_interval < read_header`.

- **`set_timeout_config()` return type changed**: `()` → `Result<()>`. May return `Error::Config` if validation fails.

  **Migration for PingState/TimeoutConfig:**

  ```rust
  // OLD CODE (does not compile):
  ping_state.config.lock().await.enabled = true;
  timeout_config.validate();  // ignoring result
  client.set_timeout_config(config).await;

  // NEW CODE:
  let mut config = ping_state.config().lock().await;
  config.enabled = true;  // via getter
  timeout_config.validate()?;  // must check result
  client.set_timeout_config(config).await?;
  ```
- **`ServerTL::set_timeout_config` and `ServerTLS::set_timeout_config`**: `()` → `Result<()>`. Both now call `TimeoutConfig::validate_server()` and remain **synchronous**; a rejected configuration leaves the previous one in effect. Server-side validation skips the client-only `ping_interval < read_header` invariant, because a server never initiates pings.

  **Migration:**

  ```rust
  // OLD CODE (does not compile):
  server.set_timeout_config(cfg);

  // NEW CODE:
  server.set_timeout_config(cfg)?;   // or .unwrap() in examples and tests
  ```

- **`set_max_buffer_size()` return type changed**: `()` → `Result<()>`. Now returns `Error::Config` when the buffer reservation cannot be satisfied (e.g. `usize::MAX`), instead of panicking. The object keeps its previous limit on failure.

  **Migration:**

  ```rust
  // OLD CODE (does not compile):
  client.set_max_buffer_size(usize::MAX);

  // NEW CODE:
  client.set_max_buffer_size(usize::MAX)?; // or .expect(...)
  ```

### Added

- `TimeoutConfig::read_ack` and `DEFAULT_READ_ACK_TIMEOUT` (5 s): dedicated, user-configurable deadline for reading the 1-byte ACK frame that gates every payload. `TimeoutConfig::validate()` rejects a zero value with `Error::Config`. Raise it only for very high-latency links.
- Unit tests `default_read_ack_is_shorter_than_read_header` and `validate_returns_error_when_read_ack_is_zero` (`timeout_config`)
- Unit test `server_tl_send_data_ack_timeout_uses_read_ack` (`server_tl`) and `send_message_ack_timeout_uses_read_ack` (`client_tl`): both assert that a peer withholding the ACK is bounded by `read_ack` (200 ms in the test) rather than by `read_header` (30 s in the test)
- Unit test `server_tl_regular_command` verifying `read_command` returns `Ok(Some(...))` for regular (non-ping) commands
- Unit test `server_tls_ping_no_payload` verifying `read_command` returns `Ok(None)` for Ping
- Unit tests for `TimeoutConfig::with_ping_interval()` clamping behavior
- Unit tests for `TimeoutConfig::validate()` error cases
- Unit test `pingstate_set_should_stop_and_take_task_handle` for new `PingState` methods

- `TimeoutConfig::validate_server()` — validates only the invariants that
  apply to a server (non-zero `ping_write` and `read_ack`). Used by
  `ServerTL::set_timeout_config` / `ServerTLS::set_timeout_config`.
  `TimeoutConfig::validate()` remains the client-side validator and now
  delegates to `validate_server()` before adding the `connect_total` and
  `ping_interval < read_header` checks, so its behaviour for clients is
  unchanged.
- `Server::set_timeout_config(TimeoutConfig) -> Result<()>` — the high-level
  framework can now configure timeouts; validated with
  `TimeoutConfig::validate_server()` and propagated to every connection
  accepted afterwards, for both plain TCP and TLS.
- `Server::timeout_config()` — getter for the currently configured value.
### Fixed

- Panic race condition in `ClientTL` and `ClientTLS` (`.unwrap()` after `is_none()` check replaced with proper error handling)
- Error type unification in `ClientTLS` (all methods now return `crate::Result` instead of `Box<dyn Error + Send + Sync>`)
- `#[must_use]` added to public functions where appropriate
- `#[non_exhaustive]` added to public enums (`Command`, `ResponseStatus`); `Error` already had it

- Server `set_timeout_config` no longer silently accepts a configuration that `TimeoutConfig::validate()` rejects; previously a server stored it and failed later at runtime with a misleading `Error::Timeout`.

- server-side `set_timeout_config` no longer applies the client-only `ping_interval < read_header` invariant, which made a strict server `read_header` unconfigurable and caused `ping_example` and `ping_tls_example` to panic at startup.
- Framework users previously had no way to configure timeouts at all — `Server`
  always ran its connections on `TimeoutConfig::default()`, so the documented
  advice to lower `read_header` on untrusted networks was impossible to follow
  without dropping to the transport-level API.
### Removed

- Unreachable `command == 0` checks inside `while let Some(...)` loops in examples and test helpers
- Test `pingstate_fields_are_private` (was ineffective — privacy enforced by compiler)