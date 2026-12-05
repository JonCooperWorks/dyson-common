# identity-forwarder

## Overview

The `dyson-identity-forwarder` library crate, a member of the `dyson-common`
workspace. It runs a loopback-only HTTP forwarder that attaches a pod's
projected kubelet workload identity token (`x-dyson-workload-identity`) to
Swarm proxy calls made by clients that cannot sign requests themselves. Shared
by Cyber Dyson (in-process forwarder for Strix/Mantis) and `dyson-swarm` (the
Service namespace standalone binary and legacy Glitch).

## Interface

- Constants: `TOKEN_FILE` (`/var/run/dyson/identity/token`), `HEADER` (`x-dyson-workload-identity`) [src/lib.rs]
- `read_token(path) -> Option<String>`: reads and trims the projected token (capped at 8 KiB) [src/lib.rs:read_token]
- `check_upstream(raw, allow_loopback) -> Result<url::Url, &'static str>` [src/lib.rs:check_upstream]
- `Forwarder::{new, fixed, allowing_mcp}` (and `allowing_loopback` under `cfg(any(test, feature = "test-loopback"))`) [src/lib.rs:Forwarder]
- `router(Arc<Forwarder>) -> axum::Router`, `serve(SocketAddr, Arc<Forwarder>) -> io::Result<()>` [src/lib.rs:router] [src/lib.rs:serve]

## Invariants

- `serve` refuses any non-loopback bind address (`InvalidInput`) [src/lib.rs:serve]
- `check_upstream` refuses loopback/unspecified hosts (unless `allow_loopback`), embedded credentials, and non-HTTP(S) schemes [src/lib.rs:check_upstream]
- Only paths strictly under the upstream's path prefix (e.g. `/llm/`) are forwarded by default; `/mcp/` (or sibling `<base>/mcp/`) is forwarded only when the caller opts in via `Forwarder::allowing_mcp` [src/lib.rs:allowed_path]
- `plain_path` rejects dot segments, backslashes, control characters, and percent-encoded `.`, `/`, `\`, or NUL before `Url::set_path`, and the normalised target path is re-checked against the allowlist [src/lib.rs:plain_path] [src/lib.rs:forward]
- Any client-sent `x-dyson-workload-identity` header is stripped and replaced with the pod's own token; redirects and proxies are disabled; transport errors never include upstream URLs [src/lib.rs:dropped] [src/lib.rs:forward]

Verification: `cargo gc test -p dyson-identity-forwarder` (from `dyson-common/`).
