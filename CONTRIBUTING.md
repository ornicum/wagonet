# wagonet Contributing

## Prerequisites

- stable Rust >= **1.88** (edition 2024) — matches `rust-version` in `Cargo.toml` and the MSRV job in CI

## Required Checks Before Submitting a PR

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo test --doc
cargo package --list
```

## Code Style Rules

- No `unwrap()`, `expect()`, or `panic!()` in production code (tests only).
- Use `tracing` for logging; no `println!` or `eprintln!` in `src`.
- Return typed `wagonet::Error` via `crate::Result`.
- Keep public API documented with `///` doc comments.
- Update `CHANGELOG.md` under `[Unreleased]` for user-visible changes.

## PR Process

1. Fork the repository.
2. Create a topic branch (`git checkout -b feature/foo` or `git checkout -b fix/bar`).
3. Keep PRs small and focused.
4. Add tests for fixes.
5. Reference related issues in the PR description (e.g. `Closes #123`).

## License

This project is dual-licensed under **MIT** OR **Apache-2.0**.

Contributions are licensed under the same terms: by submitting a PR, you agree that your contributions are dual-licensed under the MIT OR Apache-2.0 license with no additional conditions.

## Code of Conduct

Please read and follow the [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).