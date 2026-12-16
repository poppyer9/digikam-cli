# Contributing to `digikam-cli`

Thank you for your interest in contributing to `digikam-cli`.

## Before You Start

Read the core project docs first so changes stay aligned with the architecture and domain language:

- [GLOSSARY.md](./GLOSSARY.md) — canonical domain vocabulary (avoid listed synonyms in code, CLI help, and docs)
- [docs/DESIGN.md](./docs/DESIGN.md) — architecture, CLI contract, and digiKam v17 schema rules
- [docs/SPEC.md](./docs/SPEC.md) — v1 product specification
- [docs/adr/](./docs/adr/) — architectural decision records
- [docs/TESTING.md](./docs/TESTING.md) — test tiers, placement rules, and verification commands

## Development Setup

Requirements:
- Rust toolchain (Edition 2021, `rustfmt`, `clippy`)
- Optional: `exiftool` (for live external E2E tests), `cargo-nextest`, `cargo-llvm-cov`, `cargo-mutants`, `cargo-fuzz`

Run the fast verification suite locally:

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## Engineering Expectations

- **Seam-driven testing:** Test observable CLI behavior against real temporary directories and real SQLite **Catalogs** (see [docs/TESTING.md](./docs/TESTING.md) for where unit, property, integration, and `#[ignore]` E2E tests belong).
- **Data safety first:** Keep all **Catalog** writes inside explicit SQLite transactions (`BEGIN IMMEDIATE`), pre-flight validate filesystem mutations before touching files on disk, and preserve **Operation Journal** reversibility.
- **Schema compatibility:** Never silently write to unknown digiKam schema versions (strict schema v17 for writes unless `--force`).
- **Minimal dependencies:** Keep `Cargo.toml` lean so the static `x86_64-unknown-linux-musl` binary remains small and low-RAM for NAS appliances.

## Pull Requests & Commits

- Keep PRs focused on a single bug fix, feature, or hardening pass.
- Write commit messages with enough standalone context (why, what changed, scope) for a human reviewer.
- Ensure `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test` pass before opening a PR.
- Do not commit local artifacts (`target/`, `*.db`, `lcov.info`, `.scratch/`).
