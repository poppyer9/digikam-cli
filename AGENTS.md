# AGENTS.md — digikam-cli

## Project Overview

`digikam-cli` is a standalone Rust CLI for managing digiKam's Core Database (`digikam4.db`, schema v17) headlessly on a low-RAM TrueNAS appliance and across desktop clients.

## Agent Skills

- **Domain docs:** [docs/agents/domain.md](./docs/agents/domain.md) — read [GLOSSARY.md](./GLOSSARY.md) and [docs/adr/](./docs/adr/) before making design or code changes.
- **Issue tracker:** [docs/agents/issue-tracker.md](./docs/agents/issue-tracker.md) — local markdown specs and tickets under `.scratch/<feature-slug>/`.
- **Triage labels:** [docs/agents/triage-labels.md](./docs/agents/triage-labels.md).

## Key References

- [GLOSSARY.md](./GLOSSARY.md) — canonical domain language (never drift to avoided synonyms)
- [docs/SPEC.md](./docs/SPEC.md) — v1 product & testing specification
- [docs/DESIGN.md](./docs/DESIGN.md) — v1 architecture, CLI contract, and digiKam v17 compatibility rules
- [docs/TESTING.md](./docs/TESTING.md) — test tiers, placement rules, and hardening/coverage commands
- [docs/BACKLOG.md](./docs/BACKLOG.md) — deferred post-v1 features
- [docs/adr/](./docs/adr/) — architectural decision records

## Engineering Standards

- Follow seam-driven TDD and the test tier rules in [docs/TESTING.md](./docs/TESTING.md): test external behavior through the CLI entrypoint against real temporary directories and real SQLite Catalogs (no mocked SQLite or mocked filesystem). For stateful/combinatorial modules (`fs_ops`, `oplog`, `relocate`) and parsers, use property-based tests (`proptest`, see the `property-based-testing` skill) and fuzzing.
- Keep all Catalog mutations inside explicit SQLite transactions; pre-flight validate disk operations before touching files.
- Never silently write to unknown digiKam schema versions (strict schema v17 for writes unless `--force`).
- Keep dependencies minimal so the static `x86_64-unknown-linux-musl` binary stays small and low-RAM.
