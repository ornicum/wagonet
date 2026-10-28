# wagonet Security Policy

## Supported Versions

| Version | Supported          |
|---------|--------------------|
| 0.9.x   | :white_check_mark: Supported |
| < 0.9.0 | :x: Not supported          |

## Vulnerability Reporting

If you discover a security issue in this library, **do not open a public GitHub issue**.

Instead, report it via [GitHub private vulnerability reporting](https://github.com/ornicum/wagonet/security/advisories). The maintainer aims to acknowledge reports within 7 days.

## Scope / Threat Model Summary

### TLS is the sole security boundary

TLS is provided via `native-tls` (platform OpenSSL / SChannel / SecureTransport). wagonet explicitly pins a minimum TLS **1.2** on both the client connector and server acceptor. Certificate validation is **ON by default**; connecting with the placeholder domain is rejected.

### Plain TCP types transmit cleartext

The types `ClientTL` and `ServerTL` transmit everything in cleartext. **Never use these on untrusted networks.**

### Wire protocol has no application-layer guarantees

The wire protocol provides **NO** application-layer authentication, replay protection, or sequencing (audit item **SM-09**). Applications on untrusted paths without TLS must add nonces and sequence numbers themselves.

### Mandatory ACK flow control

Every header is acknowledged by the receiver before the corresponding payload is sent. Payload sizes are validated against `max_buffer_size` on both sides. Non-wagonet peers **MUST** implement the ACK step.

Waiting for an ACK is bounded by the `read_ack` timeout (**5 s** by default, user-configurable), not by the much longer `read_header` timeout. A peer that reads a header but withholds the ACK therefore cannot occupy a connection task for a minute.

### Memory budget

Worst-case memory ≈ `max_buffer_size` (default **10 MiB**) × `max_connections` (default **1024**). Tune both for your deployment; pre-allocation is intentional for performance.

### Connection accounting, rate limiting, and per-IP limits

These are the responsibility of the deployment (firewall / load balancer), not the library.

### PKCS#12 password zeroization

PKCS#12 password zeroization is the caller's responsibility (audit **SM-08**). Clear the password at application level after `Server::set_secure` returns (e.g. using the `zeroize` crate).

### Mutual TLS (client certificates) is not available

`native-tls` does not expose client-certificate authentication. A rustls migration is on the roadmap (see TODO.md).

## Security Audits

wagonet has been reviewed by internal security-input, threat-model and general
architecture audits. The finding identifiers referenced in this policy and
elsewhere in the documentation (`SM-07`, `SM-08`, `SM-09`, `SM-12`, `SI-09`,
...) come from those reports. The reports themselves are internal working
documents and are **not published in this repository**.

Every finding is accounted for in exactly one of three ways:

- **Fixed** — recorded in [CHANGELOG.md](CHANGELOG.md) under `[Unreleased]`.
- **Documented with rationale** — in this policy, in the Security section of
  [README.md](README.md), and in the Security Considerations of
  [docs/architecture.md](docs/architecture.md).
- **Deferred or rejected** — tracked in [TODO.md](TODO.md): the post-release
  roadmap lists deferred work, and its "Closed by design" section lists the
  audit recommendations that were deliberately **not** implemented, each with
  the reason.

Nothing is silently dropped: if a finding is not fixed, it is documented or
tracked.