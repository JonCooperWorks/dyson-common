# dyson-cloudflare

Stateless Cloudflare v4 API client shared by Dyson products. It has no product
database, key list, scheduler, authorization, environment lookup, or policy
about where a name should point.

- `Client`: one reqwest client (no redirects, 20s default timeout, caller's
  user agent) for any number of tokens. Every call takes the `Token` it acts
  with. `with_endpoint` points it at a stand-in; products should honour such
  an override in debug builds only.
- Credentials: `Token` (trimmed, at most 256 printable ASCII characters, wiped
  on drop, `Debug` shows `hint()` only), `Secret` (wiped on drop, redacted in
  `Debug`, no `Display`/`Serialize`), and `verify` (the account-owned endpoint
  first when an account id is given, then the user-owned one).
- `accounts`: `accounts` (paged, bounded), `workers_subdomain` (`None` on 404
  or Cloudflare's "not yet registered" codes `10007`/`10063`), and
  `claim_workers_subdomain`.
- `tokens`: `permission_groups`, `create_account_token` (returning
  `CreatedToken` whose value is wiped and redacted in `Debug`), and
  `delete_account_token`.
- `r2`: `list_r2_buckets`, `create_r2_bucket`, `delete_r2_bucket` (with
  optional `cf-r2-jurisdiction` header), and `mint_r2_temp_credentials` /
  `mint_r2_temp_credentials_in` returning zeroized, redacted
  `TempR2Credentials`.
- `containers`: `mint_registry_credentials` for `registry.cloudflare.com`
  (zeroized, redacted `RegistryCredentials`), `container_applications` (paged),
  and `delete_container_application`.
- `resources`: `ResourceKind` (22 stable snake_case kinds across Workers,
  Containers, Workflows, Durable Objects, Pages, D1, R2, KV, Queues,
  Hyperdrive, Vectorize, AI Gateway, AutoRAG/AI Search, Pipelines, Secrets
  Store, Turnstile, DNS, Worker Domains/Routes, Tunnels, Images, and Stream),
  `list_resources` (paged and bounded), and `delete_resource` (404 counts as
  `Deleted::AlreadyGone`; non-deletable kinds like `durable_object_ns` return
  `Error::Invalid`).
- `probe`: `probe_capabilities` runs bounded-parallel cheap read probes and
  returns the reachable capability keys without failing the whole call on
  401/403, 429, 5xx, or network errors.
- `forward`: raw proxy method joining a validated `/...` path-and-query onto
  the configured endpoint, setting only `Authorization` (stripping any
  caller-supplied `Authorization`), following no redirects, using the caller's
  timeout, and returning the unparsed `reqwest::Response`.
- Zones, DNS records, rules, zone settings, `reconcile`, and `ai`:
  `zones`/`zone_for`, `records`/`ensure_free`/`create_record`/`update_record`/
  `delete_record`, `ensure_rule`/`hosts_expression`/`same_rule`,
  `managed_headers`/`enable_managed_header`/`bot_fight_mode`,
  `reconcile::addresses`/`reconcile::cname`, and pure Workers AI URL builders
  in `ai`.

Errors are typed (`Error::{Unreachable, Api, NotFound, Taken, Invalid,
Malformed}`). `Api` carries Cloudflare's error codes and messages; a 2xx
whose envelope says `success: false` is still `Api`. Zone, record, account,
resource, and phase ids are checked with `path_part` before they go into a
path. Transport errors leave the URL out.

All typed API methods avoid exposing `reqwest` types; only `Client::forward`
uses `reqwest` types directly (and `reqwest` is re-exported for callers of
`forward`). The client is built with an explicit Rustls provider and the
bundled webpki roots: `ring` by default, or
`default-features = false, features = ["aws-lc-rs"]` for applications that
use AWS-LC, so an application keeps one provider. No process-wide provider
is installed.

Run `cargo gc test -p dyson-cloudflare` and
`cargo gc clippy -p dyson-cloudflare --all-targets -- -D warnings` from
`dyson-common/`. The tests use a local stand-in for Cloudflare's API and need
localhost sockets. `cargo gc test -p dyson-cloudflare -- --ignored` also makes
one real TLS call to api.cloudflare.com with a made-up token.
