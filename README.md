# digikam-cli

Headless Rust CLI for digiKam's Core Database (`digikam4.db`) — fast low-RAM NAS indexing, cross-device relocation, and agent-friendly JSON photo management.

> **Status:** v1 implemented and production-hardened (`digikam4.db` schema v17); CI enforces `fmt`, `clippy`, unit/integration/property tests, `cargo-audit`, and static `x86_64-unknown-linux-musl` release builds (see [docs/TESTING.md](./docs/TESTING.md) and [CONTRIBUTING.md](./CONTRIBUTING.md)).

## Docs

- [GLOSSARY.md](./GLOSSARY.md) — canonical domain language
- [docs/SPEC.md](./docs/SPEC.md) — v1 product & testing specification
- [docs/DESIGN.md](./docs/DESIGN.md) — v1 architecture, CLI contract, and schema mapping
- [docs/TESTING.md](./docs/TESTING.md) — test tiers, placement rules, and hardening commands
- [docs/BACKLOG.md](./docs/BACKLOG.md) — post-v1 roadmap (`split`, `merge`, `sidecar export`, `mcp`)
- [docs/adr/](./docs/adr/) — architectural decision records
- [CONTRIBUTING.md](./CONTRIBUTING.md) — contributor setup and PR expectations
