# wagonet — TODO

Deferred work for the open-source release, and the audit recommendations that
were deliberately rejected.

> References such as `input audit §5`, `model audit §3.3`, `general audit
> item 3`, and finding IDs like `SM-07` / `SI-09` point to internal audit
> reports that are not published in this repository. Section and item numbers
> are kept for maintainer traceability.

## Section 1: Post-release roadmap

1. **Fuzzing harnesses (cargo-fuzz)** — targets from input audit §5: `RequestHeader::decode`, `ResponseHeader::decode`, `read_exact_or_closed`, `receive_ping_response_impl`, `ServerTL/ServerTLS::read_command`, `ServerTL/ServerTLS::send_data` (withholding-ACK transport), `ClientTL/ClientTLS::receive_message_locked`, `ProtocolHandler::handle_next`, `PingState::start_ping_task`. Wire into CI. Invariants to assert: no panics, no allocation beyond `max_buffer_size`, clean state after errors.

2. **rustls migration path** — unlocks: configurable min/max TLS version, cipher-suite selection, mutual TLS (client certificates; native-tls does not expose client auth), proper `close_notify` on shutdown. Audits SM-07, model audit §2.4, §5 items 1–2.

3. **Remove the legacy ping-response format** — `receive_ping_response_impl` distinguishes 1-byte (new) vs 5-byte (pre-0.8) ping responses via a 10 ms timing probe; timing-based version detection is ambiguous (input audit §2.3). Breaking change: schedule for the next major/minor bump, keep only the 1-byte format.

4. **Evaluate synchronous `set_timeout_config`** — general audit item 3 claims the `async` is superfluous; it is not (ping-config state is behind `tokio::sync::Mutex`), but replacing those mutexes with `std::sync::Mutex` would allow a sync API. Requires deadlock review of the ping task first.

5. **Optional client `idle_timeout`** — keep-alive holds idle connections open indefinitely by design; an opt-in cap was requested (general audit item 4). Default must stay "no idle cap".

6. **Exponential backoff + jitter for connect retries** — currently fixed 1 s × up to 10 attempts under the `connect_total` deadline; fixed delays can synchronize retry storms (model audit §3.3).

7. **Zero-copy payload API** — evaluate `bytes::Buf`-based send/receive variants to avoid the payload `Vec` copy (general audit §4.3). Must not regress the pre-allocation strategy, which is a deliberate design decision.

8. **Benchmarks** — `criterion` throughput/latency suites in `benches/` (open_source_roadmap.md Phase 3).

9. **Feature flags** — optional TLS backend: `default = ["tls"]`, `tls = ["native-tls", "tokio-native-tls"]` (open_source_roadmap.md Phase 3).

10. **Contextual timeout errors** — `From<tokio::time::error::Elapsed>` maps every timeout to a generic message; audit call sites so each timeout error carries the operation context (input audit §3.5).

11. **Typed errors for legacy `Box<dyn Error>` signatures** — `Server::run` and `Server::set_secure` still return `Box<dyn Error + Send + Sync>`; migrate to `wagonet::Error` in the next breaking release. The project convention is already "no new `Box<dyn Error>` in public signatures".

12. **`wagonet::prelude`** — convenience re-export module (open_source_roadmap.md Phase 2).

13. **High-level client facade** — `call(command, data)` / `call_no_answer(command, data)` symmetric to the server framework (open_source_roadmap.md Phase 2).

14. **Observability hooks** — metrics for commands processed, errors, connection lifetime (open_source_roadmap.md Phase 3). Metrics only: connection accounting/rate limiting remain out of scope, they belong to the deployment.

15. **Full rustdoc coverage audit** — verify every public item has `///` docs before 1.0 (open TODO-list item).

16. **TLS close_notify on graceful disconnect/shutdown** — best-effort clean TLS teardown where feasible (model audit §3.4, secondary fixes).

## Section 2: Closed by design (do not re-open without a maintainer decision)

- **ACK lock-step stays** — the receiver-side ACK is a mandatory flow-control gate protecting against oversized/unwanted payloads; audit suggestions to remove it are rejected, the protocol is frozen. The DoS concern behind that suggestion is addressed without weakening the protocol: ACK waits are bounded by the dedicated `read_ack` timeout (5 s default, configurable) instead of `read_header` (60 s).
- **Payload pre-allocation stays** — buffers sized by validated `data_size`; chunked-read redesigns are rejected for performance reasons, this is a deliberate design decision. Memory DoS mitigation = configuration: `max_buffer_size × max_connections`.
- **Connection accounting / rate limiting / per-IP limits** — deployment responsibility (firewall/LB), not the library (input audit §2.2, §4.3 are answered by timeout configuration + operator infrastructure).
- **Unbounded-looking ping tasks** — one lightweight task per keep-alive connection, bounded by `max_connections`; a shared timer wheel is not justified (input audit §2.4).
- **PKCS#12 password zeroization** — caller-owned memory, caller's responsibility; documented (SM-08).
- **Renaming `ClientTL`/`ServerTL` to `ClientTCP`/`ServerTCP`** — rejected by the maintainer. The `TL` (transport level) / `TLS` (transport level secure) naming is intentional and consistent across the crate, types, module names and examples; a rename plus deprecated aliases would churn the whole public API and every downstream call site for no functional gain. The distinction is documented prominently in README.md and `docs/architecture.md` instead.

## Section 3: Release checklist (v0.9.0)

- [ ] `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test --all-targets` and `cargo test --doc` all green
- [ ] `cargo package --list` contains all required files
- [ ] `cargo publish --dry-run` passes; inspect the archive
- [ ] CHANGELOG `[Unreleased]` → `[0.9.0]` + date on publish day
- [ ] git tag `v0.9.0` after publish