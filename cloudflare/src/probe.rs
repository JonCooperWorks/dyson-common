//! Capability probing: bounded-parallel cheap reads answering which
//! Cloudflare products a token can reach.

use std::collections::BTreeSet;

use futures_util::stream::{self, StreamExt};

use crate::{Client, Error, Result, Token, path_part};

/// Maximum concurrent probe requests in flight for one `probe_capabilities` call.
const MAX_PROBE_CONCURRENCY: usize = 6;

/// Every capability key [`Client::probe_capabilities`] can return.
pub const ALL_CAPABILITIES: &[&str] = &[
    "workers",
    "containers",
    "workflows",
    "durable_objects",
    "pages",
    "d1",
    "r2",
    "kv",
    "queues",
    "hyperdrive",
    "vectorize",
    "ai",
    "ai_gateway",
    "autorag",
    "browser_rendering",
    "pipelines",
    "secrets",
    "media",
    "turnstile",
    "dns_routes",
    "tunnels",
];

struct Probe {
    capability: &'static str,
    path: String,
    query: Vec<(&'static str, String)>,
}

fn probes(account_id: &str) -> Vec<Probe> {
    let p = |capability: &'static str, path: String, query: Vec<(&'static str, String)>| Probe {
        capability,
        path,
        query,
    };
    vec![
        p(
            "workers",
            format!("/accounts/{account_id}/workers/scripts"),
            vec![],
        ),
        p(
            "containers",
            format!("/accounts/{account_id}/containers/applications"),
            vec![("per_page", "1".into())],
        ),
        p(
            "workflows",
            format!("/accounts/{account_id}/workflows"),
            vec![("per_page", "1".into())],
        ),
        p(
            "durable_objects",
            format!("/accounts/{account_id}/workers/durable_objects/namespaces"),
            vec![("per_page", "1".into())],
        ),
        p(
            "pages",
            format!("/accounts/{account_id}/pages/projects"),
            vec![("per_page", "1".into())],
        ),
        // D1 enforces `per_page >= 10`.
        p(
            "d1",
            format!("/accounts/{account_id}/d1/database"),
            vec![("per_page", "10".into())],
        ),
        p(
            "r2",
            format!("/accounts/{account_id}/r2/buckets"),
            vec![("per_page", "1".into())],
        ),
        p(
            "kv",
            format!("/accounts/{account_id}/storage/kv/namespaces"),
            vec![("per_page", "1".into())],
        ),
        p(
            "queues",
            format!("/accounts/{account_id}/queues"),
            vec![("per_page", "1".into())],
        ),
        p(
            "hyperdrive",
            format!("/accounts/{account_id}/hyperdrive/configs"),
            vec![("per_page", "1".into())],
        ),
        p(
            "vectorize",
            format!("/accounts/{account_id}/vectorize/v2/indexes"),
            vec![],
        ),
        p(
            "ai",
            format!("/accounts/{account_id}/ai/models/search"),
            vec![("per_page", "1".into())],
        ),
        p(
            "ai_gateway",
            format!("/accounts/{account_id}/ai-gateway/gateways"),
            vec![("per_page", "1".into())],
        ),
        p(
            "autorag",
            format!("/accounts/{account_id}/ai-search/instances"),
            vec![("per_page", "1".into())],
        ),
        // Non-billable read-only session listing under Browser Run (the
        // renamed Browser Rendering API; requires Browser Run / Browser
        // Rendering permission).
        p(
            "browser_rendering",
            format!("/accounts/{account_id}/browser-run/devtools/session"),
            vec![("limit", "1".into())],
        ),
        p(
            "pipelines",
            format!("/accounts/{account_id}/pipelines/v1/pipelines"),
            vec![("per_page", "1".into())],
        ),
        p(
            "secrets",
            format!("/accounts/{account_id}/secrets_store/stores"),
            vec![("per_page", "1".into())],
        ),
        // Either Cloudflare Images (`per_page >= 10`) or Stream grants `media`.
        p(
            "media",
            format!("/accounts/{account_id}/images/v2"),
            vec![("per_page", "10".into())],
        ),
        p(
            "media",
            format!("/accounts/{account_id}/stream"),
            vec![("limit", "1".into())],
        ),
        // Turnstile widgets enforces `per_page >= 5`.
        p(
            "turnstile",
            format!("/accounts/{account_id}/challenges/widgets"),
            vec![("per_page", "5".into())],
        ),
        // Zones enforces `per_page >= 5`.
        p(
            "dns_routes",
            "/zones".to_owned(),
            vec![
                ("account.id", account_id.to_owned()),
                ("per_page", "5".into()),
            ],
        ),
        p(
            "tunnels",
            format!("/accounts/{account_id}/cfd_tunnel"),
            vec![("per_page", "1".into())],
        ),
    ]
}

impl Client {
    /// Probe which Cloudflare capabilities `token` can reach on `account_id`.
    ///
    /// Runs cheap read-only probes with bounded parallelism. A 2xx (with
    /// `success != false`) or clean 404 counts as reachable; 401/403, 429,
    /// 5xx, malformed responses, or network failures omit that capability
    /// without failing the call. Only an invalid `account_id` returns `Err`.
    pub async fn probe_capabilities(
        &self,
        token: &Token,
        account_id: &str,
    ) -> Result<BTreeSet<&'static str>> {
        let account_id = path_part("account", account_id)?;
        let list = probes(account_id);

        let reachable = stream::iter(list)
            .map(|probe| async move {
                let ok = matches!(
                    self.get(token, &probe.path, &probe.query).await,
                    Ok(_) | Err(Error::NotFound)
                );
                ok.then_some(probe.capability)
            })
            .buffer_unordered(MAX_PROBE_CONCURRENCY)
            .filter_map(|cap| async move { cap })
            .collect::<BTreeSet<&'static str>>()
            .await;

        Ok(reachable)
    }
}
