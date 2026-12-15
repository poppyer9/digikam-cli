# CLI-first interface over MCP in v1

We will expose all functionality through a structured CLI (`--json` output, `--dry-run`, deterministic exit codes) and omit an MCP server in v1. Terminal coding agents already invoke CLIs natively, compose them with pipes and `ssh` (for example `ssh truenas /mnt/pool/tools/digikam-cli ... --json`), and incur zero per-turn context-window schema tax compared to MCP.

## Considered Options

- **Ship both CLI and `stdio` MCP in v1:** Useful only for non-shell chat clients (such as Claude Desktop), while adding an async runtime (`tokio`) and MCP SDK dependencies to the static NAS binary.

## Consequences

- All domain logic lives in a library crate so a thin MCP wrapper (local or over `ssh` `stdio`) can be added later without redesigning the core.
- No NAS daemon, open ports, or port-forwarding are required; day-to-day agent work runs against the client's local `digikam4.db`, and NAS operations run over existing SSH access.
