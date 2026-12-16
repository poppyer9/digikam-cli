# Testing Guide

This document defines how tests are classified, where new tests belong, and which verification commands run at each stage of development in `digikam-cli`.

---

## Test Tiers

Because `digikam-cli` is a standalone Rust CLI backed by SQLite and the local filesystem, tests are organized by **speed, external dependencies, and workflow cadence**:

| Tier | Classification | Location | What belongs here | Default run |
|---|---|---|---|---|
| **1** | Unit & Fast Property | `src/*.rs` (`#[cfg(test)]`) or `tests/prop_*.rs` | Pure parsers (`metadata/{image,video,xmp}`, `fingerprint`, URL decoding), fault injection on private internals (e.g. `fs_ops::execute_disk_plan`), `proptest` invariants | `cargo test` |
| **2** | CLI Seam Integration | `tests/01..NN_*.rs` | Real compiled `digikam-cli` binary against real `tempfile` directories and real SQLite **Catalogs**, stubbed `exiftool`, `SQLITE_BUSY` and permission-error paths | `cargo test` |
| **3** | Heavy / External E2E | `tests/e2e_*.rs` (`#[ignore]`) | Live host `exiftool`, large-scale (50k+ **Item**) performance & RAM-cap checks, shadow-**Catalog** interoperability against desktop digiKam | `cargo test -- --ignored` |
| **4** | Deep Audits | `fuzz/fuzz_targets/*.rs` + Cargo subcommands | `cargo-fuzz` on media/Sidecar parsers, `cargo-mutants` on safety-critical mutation paths, `cargo-llvm-cov` + `diff-cover` | Per-PR / pre-release |

---

## Where to Put a New Test

1. **Default to Tier 2 (`tests/NN_*.rs`)** — Prefer testing observable behavior through the compiled CLI binary against real temporary directories and real SQLite **Catalogs** (no mocked SQLite or mocked filesystem).
2. **Use Tier 1 (`#[cfg(test)]` or `tests/prop_*.rs`)** when a test needs access to private internals (such as mid-batch disk rollback fault injection), tests a pure parser directly, or runs randomized `proptest` cases.
   - Keep default `proptest` case counts fast (`64–128`) so `cargo test` stays under a few seconds; increase via `PROPTEST_CASES=2000` in pre-release or CI runs.
3. **Quarantine into Tier 3 (`#[ignore]`)** anything that requires an external binary (`exiftool`, desktop digiKam), a large fixture, or >2s runtime so the inner TDD loop remains fast and deterministic everywhere.

---

## Workflow Cadence & Commands

### Inner TDD Loop (every edit)

Runs Tiers 1 and 2 with strict lint checks:

```bash
cargo test
# or, if cargo-nextest is installed:
cargo nextest run

cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

### Per-Ticket / Pre-PR (delta coverage)

Prefer **delta coverage on changed lines** over chasing a global percentage target:

```bash
cargo llvm-cov --lcov --output-path lcov.info
uvx diff-cover lcov.info --compare-branch=main
```

Optional quick terminal summary:

```bash
cargo llvm-cov --summary-only
```

### Pre-Release & High-Risk Audits

Run these before cutting a release or after substantial changes to `src/fs_ops.rs`, `src/oplog.rs`, `src/relocate.rs`, `src/schema/guard.rs`, or `src/metadata/`:

```bash
# 1. Expanded property-based tests
PROPTEST_CASES=2000 cargo test

# 2. Heavy / external E2E tests (requires optional host tools/fixtures)
cargo test -- --ignored

# 3. Mutation testing on high-risk safety modules
cargo mutants --file src/fs_ops.rs
cargo mutants --file src/oplog.rs
cargo mutants --file src/schema/guard.rs

# 4. Fuzzing untrusted binary/XML parsers (requires nightly + cargo-fuzz)
cargo +nightly fuzz run <target> -- -max_total_time=600

# 5. Supply-chain & release-target checks
cargo audit
cargo build --release --target x86_64-unknown-linux-musl
```

---

## Priority Hardening Targets

When adding non-trivial tests to `digikam-cli`, focus on failure modes that can corrupt a **Catalog** or lose media files:

- **Differential / Interop (Tier 3):** Run `doctor`, `scan`, `relocate`, and `move`/`rename`/`undo` against a *copy* of a real `digikam4.db`, then open it in desktop digiKam to verify zero unexpected rescans, clean trigger behavior, and exact **Content Fingerprint** parity.
- **State-Machine `proptest` (Tier 1):**
  - Random sequences of `move`, `rename` (including swap/cycle chains), `relocate`, and `undo` — invariant: disk state matches the **Catalog**, zero **Items** lost, and `doctor` passes after every step.
  - **Operation Journal** reversibility (`undo(apply(S)) == S`), out-of-order `undo` rejection, and undo-of-undo reinstatement.
  - **Relocation** URL percent-encoding/decoding across spaces, Unicode, `%`, `&`, trailing slashes, and case sensitivity.
- **Parser Fuzzing (Tier 4):** `src/metadata/{image,video,xmp}.rs` and `src/fingerprint.rs` must never panic or OOM on malformed/truncated camera files or **Sidecars**.
- **Operational Faults (Tier 2 & 3):** Stubbed `exiftool` failures (timeout, malformed JSON, non-zero exit), concurrent SQLite readers (`SQLITE_BUSY`), read-only directories/**Catalogs**, and low-RAM RSS ceilings for TrueNAS deployments.
