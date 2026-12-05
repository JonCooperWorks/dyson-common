# native-history

## Overview

The `dyson-native-history` crate, a member of the `dyson-common` workspace. It
provides read-only, symlink-safe discovery and readers for the SQLite native
histories maintained by Strix (`agents.db`, table `agent_messages`) and Mantis
(`sessions.db`, table `events`), shared between `dyson` (Cyber Dyson's ledger
importer and history projection) and `dyson-swarm` (`dyson-sidecar`).

## Interface

- `discovery`: `actual_dir`, `directories`, `strix_databases`, `mantis_databases`, `nested_mantis_scans`, `SourceDatabase`, `NestedScan` [src/discovery.rs]
- `strix`: `normalize_created_at`, `read_projection`, `read_batch`, `tool_parts`, `StrixCursor`, `StrixRow`, `StrixBatch` [src/strix.rs]
- `mantis`: `read_projection`, `read_batch`, `tool_parts`, `MantisCursor`, `MantisRow`, `MantisBatch` [src/mantis.rs]
- `tools`: `Source`, `NativeSession`, `NativeTime`, `ResultDigest`, `ToolPart`, `PartKind`, `CallStatus`, `ToolCall`, `Gap`, `GapReason`, `Side`, `Extracted`, `Pairer`, `Paired`, `pair_all`, `EXCERPT_CHARS` [src/tools.rs]
- Root: `BatchLimits`, `SkippedRow`, `SkipReason`, plus re-exports from `discovery` [src/lib.rs]

## Invariants

- Every SQLite database is opened read-only (`read_only(true)`), WAL-aware, with `trusted_schema=OFF` and `query_only=ON`, and requires a real table (views are refused) [src/lib.rs:open_read_only] [src/lib.rs:require_table]
- Discovery rejects symlinks at every directory boundary and at the database file itself [src/discovery.rs:actual_dir] [src/discovery.rs:state_database]
- Whole-table projections (`read_projection`) fail past 20,000 rows or 32 MiB of payload; incremental reads (`read_batch`) bound rows and bytes via `BatchLimits` and report oversize/unreadable rows in `skipped` [src/strix.rs] [src/mantis.rs]
- Tool calls and results pair by `(session, call_id)` only; ID-less or duplicate parts are reported as `Gap`s [src/tools.rs:Pairer]

Verification: `cargo gc test -p dyson-native-history` (from `dyson-common/`).
