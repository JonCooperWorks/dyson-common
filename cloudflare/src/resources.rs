//! Account and zone resource inventory and teardown across Cloudflare products.

use std::str::FromStr;

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Client, Error, Result, Token, path_part};

const DEFAULT_PER_PAGE: u32 = 50;
/// Pages projects enforces `per_page <= 10` in Cloudflare's API.
const PAGES_PER_PAGE: u32 = 10;
const MAX_PAGES: u32 = 20;
const MAX_RESOURCES: usize = 1_000;

/// A kind of Cloudflare resource that Swarm can inventory and tear down.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    Worker,
    ContainerApp,
    Workflow,
    DurableObjectNs,
    PagesProject,
    D1,
    R2Bucket,
    KvNamespace,
    Queue,
    Hyperdrive,
    VectorizeIndex,
    AiGateway,
    Autorag,
    Pipeline,
    SecretsStore,
    TurnstileWidget,
    DnsRecord,
    WorkerDomain,
    WorkerRoute,
    Tunnel,
    Image,
    StreamVideo,
}

impl ResourceKind {
    /// Every supported resource kind, in canonical order.
    pub const ALL: &'static [Self] = &[
        Self::Worker,
        Self::ContainerApp,
        Self::Workflow,
        Self::DurableObjectNs,
        Self::PagesProject,
        Self::D1,
        Self::R2Bucket,
        Self::KvNamespace,
        Self::Queue,
        Self::Hyperdrive,
        Self::VectorizeIndex,
        Self::AiGateway,
        Self::Autorag,
        Self::Pipeline,
        Self::SecretsStore,
        Self::TurnstileWidget,
        Self::DnsRecord,
        Self::WorkerDomain,
        Self::WorkerRoute,
        Self::Tunnel,
        Self::Image,
        Self::StreamVideo,
    ];

    /// Stable snake_case identifier for persistence and APIs.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Worker => "worker",
            Self::ContainerApp => "container_app",
            Self::Workflow => "workflow",
            Self::DurableObjectNs => "durable_object_ns",
            Self::PagesProject => "pages_project",
            Self::D1 => "d1",
            Self::R2Bucket => "r2_bucket",
            Self::KvNamespace => "kv_namespace",
            Self::Queue => "queue",
            Self::Hyperdrive => "hyperdrive",
            Self::VectorizeIndex => "vectorize_index",
            Self::AiGateway => "ai_gateway",
            Self::Autorag => "autorag",
            Self::Pipeline => "pipeline",
            Self::SecretsStore => "secrets_store",
            Self::TurnstileWidget => "turnstile_widget",
            Self::DnsRecord => "dns_record",
            Self::WorkerDomain => "worker_domain",
            Self::WorkerRoute => "worker_route",
            Self::Tunnel => "tunnel",
            Self::Image => "image",
            Self::StreamVideo => "stream_video",
        }
    }

    /// Parse a snake_case kind name produced by [`Self::as_str`].
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "worker" => Some(Self::Worker),
            "container_app" => Some(Self::ContainerApp),
            "workflow" => Some(Self::Workflow),
            "durable_object_ns" => Some(Self::DurableObjectNs),
            "pages_project" => Some(Self::PagesProject),
            "d1" => Some(Self::D1),
            "r2_bucket" => Some(Self::R2Bucket),
            "kv_namespace" => Some(Self::KvNamespace),
            "queue" => Some(Self::Queue),
            "hyperdrive" => Some(Self::Hyperdrive),
            "vectorize_index" => Some(Self::VectorizeIndex),
            "ai_gateway" => Some(Self::AiGateway),
            "autorag" => Some(Self::Autorag),
            "pipeline" => Some(Self::Pipeline),
            "secrets_store" => Some(Self::SecretsStore),
            "turnstile_widget" => Some(Self::TurnstileWidget),
            "dns_record" => Some(Self::DnsRecord),
            "worker_domain" => Some(Self::WorkerDomain),
            "worker_route" => Some(Self::WorkerRoute),
            "tunnel" => Some(Self::Tunnel),
            "image" => Some(Self::Image),
            "stream_video" => Some(Self::StreamVideo),
            _ => None,
        }
    }

    /// Whether listing or deleting this kind requires a `zone` id.
    pub const fn requires_zone(self) -> bool {
        matches!(self, Self::DnsRecord | Self::WorkerRoute)
    }
}

impl std::fmt::Display for ResourceKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ResourceKind {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        Self::parse(s).ok_or_else(|| Error::Invalid(format!("unknown resource kind: {s}")))
    }
}

/// One resource discovered in a Cloudflare account or zone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteResource {
    pub kind: ResourceKind,
    /// What Cloudflare addresses the resource by (name for Workers, R2
    /// buckets, Pages projects, Vectorize indexes, and Workflows; id/uuid
    /// otherwise).
    pub id: String,
    pub name: String,
    pub zone_id: Option<String>,
}

/// Outcome of [`Client::delete_resource`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Deleted {
    /// Cloudflare deleted the resource.
    Deleted,
    /// Cloudflare answered 404: the resource was already gone.
    AlreadyGone,
}

fn require_zone(kind: ResourceKind, zone: Option<&str>) -> Result<&str> {
    let zone =
        zone.ok_or_else(|| Error::Invalid(format!("zone id is required for {}", kind.as_str())))?;
    path_part("zone", zone)
}

fn extract_str(row: &Value, field: &str) -> Option<String> {
    row[field]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

impl Client {
    /// List resources of `kind` in `account_id` (and `zone` for zone-scoped
    /// kinds, or to filter `worker_domain`), bounded at 20 pages / 1000 items.
    pub async fn list_resources(
        &self,
        token: &Token,
        account_id: &str,
        kind: ResourceKind,
        zone: Option<&str>,
    ) -> Result<Vec<RemoteResource>> {
        let account_id = path_part("account", account_id)?;
        let zone = match zone {
            Some(z) => Some(path_part("zone", z)?),
            None => None,
        };

        let mut out = match kind {
            ResourceKind::Worker => {
                let path = format!("/accounts/{account_id}/workers/scripts");
                self.list_unpaged(token, &path, &[], |row| {
                    let id = extract_str(row, "id")?;
                    Some(RemoteResource {
                        kind,
                        name: id.clone(),
                        id,
                        zone_id: None,
                    })
                })
                .await?
            }
            ResourceKind::ContainerApp => self
                .container_applications(token, account_id)
                .await?
                .into_iter()
                .map(|app| RemoteResource {
                    kind,
                    id: app.id,
                    name: app.name,
                    zone_id: None,
                })
                .collect(),
            ResourceKind::Workflow => {
                let path = format!("/accounts/{account_id}/workflows");
                self.list_paged(token, &path, &[], DEFAULT_PER_PAGE, |row| {
                    let name = extract_str(row, "name")?;
                    Some(RemoteResource {
                        kind,
                        id: name.clone(),
                        name,
                        zone_id: None,
                    })
                })
                .await?
            }
            ResourceKind::DurableObjectNs => {
                let path = format!("/accounts/{account_id}/workers/durable_objects/namespaces");
                self.list_paged(token, &path, &[], DEFAULT_PER_PAGE, |row| {
                    let id = extract_str(row, "id")?;
                    let name = extract_str(row, "name")
                        .or_else(|| extract_str(row, "class"))
                        .unwrap_or_else(|| id.clone());
                    Some(RemoteResource {
                        kind,
                        id,
                        name,
                        zone_id: None,
                    })
                })
                .await?
            }
            ResourceKind::PagesProject => {
                let path = format!("/accounts/{account_id}/pages/projects");
                self.list_paged(token, &path, &[], PAGES_PER_PAGE, |row| {
                    let name = extract_str(row, "name")?;
                    Some(RemoteResource {
                        kind,
                        id: name.clone(),
                        name,
                        zone_id: None,
                    })
                })
                .await?
            }
            ResourceKind::D1 => {
                let path = format!("/accounts/{account_id}/d1/database");
                self.list_paged(token, &path, &[], DEFAULT_PER_PAGE, |row| {
                    let id = extract_str(row, "uuid")?;
                    let name = extract_str(row, "name").unwrap_or_else(|| id.clone());
                    Some(RemoteResource {
                        kind,
                        id,
                        name,
                        zone_id: None,
                    })
                })
                .await?
            }
            ResourceKind::R2Bucket => self
                .list_r2_buckets(token, account_id, None)
                .await?
                .into_iter()
                .map(|b| RemoteResource {
                    kind,
                    id: b.name.clone(),
                    name: b.name,
                    zone_id: None,
                })
                .collect(),
            ResourceKind::KvNamespace => {
                let path = format!("/accounts/{account_id}/storage/kv/namespaces");
                self.list_paged(token, &path, &[], DEFAULT_PER_PAGE, |row| {
                    let id = extract_str(row, "id")?;
                    let name = extract_str(row, "title").unwrap_or_else(|| id.clone());
                    Some(RemoteResource {
                        kind,
                        id,
                        name,
                        zone_id: None,
                    })
                })
                .await?
            }
            ResourceKind::Queue => {
                let path = format!("/accounts/{account_id}/queues");
                self.list_paged(token, &path, &[], DEFAULT_PER_PAGE, |row| {
                    let id = extract_str(row, "queue_id")?;
                    let name = extract_str(row, "queue_name").unwrap_or_else(|| id.clone());
                    Some(RemoteResource {
                        kind,
                        id,
                        name,
                        zone_id: None,
                    })
                })
                .await?
            }
            ResourceKind::Hyperdrive => {
                let path = format!("/accounts/{account_id}/hyperdrive/configs");
                self.list_paged(token, &path, &[], DEFAULT_PER_PAGE, |row| {
                    let id = extract_str(row, "id")?;
                    let name = extract_str(row, "name").unwrap_or_else(|| id.clone());
                    Some(RemoteResource {
                        kind,
                        id,
                        name,
                        zone_id: None,
                    })
                })
                .await?
            }
            ResourceKind::VectorizeIndex => {
                let path = format!("/accounts/{account_id}/vectorize/v2/indexes");
                self.list_unpaged(token, &path, &[], |row| {
                    let name = extract_str(row, "name")?;
                    Some(RemoteResource {
                        kind,
                        id: name.clone(),
                        name,
                        zone_id: None,
                    })
                })
                .await?
            }
            ResourceKind::AiGateway => {
                let path = format!("/accounts/{account_id}/ai-gateway/gateways");
                self.list_paged(token, &path, &[], DEFAULT_PER_PAGE, |row| {
                    let id = extract_str(row, "id")?;
                    Some(RemoteResource {
                        kind,
                        name: id.clone(),
                        id,
                        zone_id: None,
                    })
                })
                .await?
            }
            ResourceKind::Autorag => {
                // AutoRAG was folded into AI Search; `/ai-search/instances` is
                // the account-wide list (the newer `/namespaces/{ns}/instances`
                // endpoint requires knowing each namespace up front).
                let path = format!("/accounts/{account_id}/ai-search/instances");
                self.list_paged(token, &path, &[], DEFAULT_PER_PAGE, |row| {
                    let id = extract_str(row, "id")?;
                    Some(RemoteResource {
                        kind,
                        name: id.clone(),
                        id,
                        zone_id: None,
                    })
                })
                .await?
            }
            ResourceKind::Pipeline => {
                let path = format!("/accounts/{account_id}/pipelines/v1/pipelines");
                self.list_paged(token, &path, &[], DEFAULT_PER_PAGE, |row| {
                    let id = extract_str(row, "id")?;
                    let name = extract_str(row, "name").unwrap_or_else(|| id.clone());
                    Some(RemoteResource {
                        kind,
                        id,
                        name,
                        zone_id: None,
                    })
                })
                .await?
            }
            ResourceKind::SecretsStore => {
                let path = format!("/accounts/{account_id}/secrets_store/stores");
                self.list_paged(token, &path, &[], DEFAULT_PER_PAGE, |row| {
                    let id = extract_str(row, "id")?;
                    let name = extract_str(row, "name").unwrap_or_else(|| id.clone());
                    Some(RemoteResource {
                        kind,
                        id,
                        name,
                        zone_id: None,
                    })
                })
                .await?
            }
            ResourceKind::TurnstileWidget => {
                let path = format!("/accounts/{account_id}/challenges/widgets");
                self.list_paged(token, &path, &[], DEFAULT_PER_PAGE, |row| {
                    let id = extract_str(row, "sitekey")?;
                    let name = extract_str(row, "name").unwrap_or_else(|| id.clone());
                    Some(RemoteResource {
                        kind,
                        id,
                        name,
                        zone_id: None,
                    })
                })
                .await?
            }
            ResourceKind::DnsRecord => {
                let zone_id = require_zone(kind, zone)?;
                let path = format!("/zones/{zone_id}/dns_records");
                self.list_paged(token, &path, &[], DEFAULT_PER_PAGE, |row| {
                    let id = extract_str(row, "id")?;
                    let name = extract_str(row, "name").unwrap_or_else(|| id.clone());
                    Some(RemoteResource {
                        kind,
                        id,
                        name,
                        zone_id: Some(zone_id.to_owned()),
                    })
                })
                .await?
            }
            ResourceKind::WorkerDomain => {
                let path = format!("/accounts/{account_id}/workers/domains");
                let mut query = Vec::new();
                if let Some(zone_id) = zone {
                    query.push(("zone_id", zone_id.to_owned()));
                }
                self.list_unpaged(token, &path, &query, |row| {
                    let id = extract_str(row, "id")?;
                    let name = extract_str(row, "hostname").unwrap_or_else(|| id.clone());
                    Some(RemoteResource {
                        kind,
                        id,
                        name,
                        zone_id: extract_str(row, "zone_id"),
                    })
                })
                .await?
            }
            ResourceKind::WorkerRoute => {
                let zone_id = require_zone(kind, zone)?;
                let path = format!("/zones/{zone_id}/workers/routes");
                self.list_unpaged(token, &path, &[], |row| {
                    let id = extract_str(row, "id")?;
                    let name = extract_str(row, "pattern").unwrap_or_else(|| id.clone());
                    Some(RemoteResource {
                        kind,
                        id,
                        name,
                        zone_id: Some(zone_id.to_owned()),
                    })
                })
                .await?
            }
            ResourceKind::Tunnel => {
                // Exclude soft-deleted tunnels from inventory.
                let path = format!("/accounts/{account_id}/cfd_tunnel");
                let extra = [("is_deleted", "false".to_owned())];
                self.list_paged(token, &path, &extra, DEFAULT_PER_PAGE, |row| {
                    let id = extract_str(row, "id")?;
                    let name = extract_str(row, "name").unwrap_or_else(|| id.clone());
                    Some(RemoteResource {
                        kind,
                        id,
                        name,
                        zone_id: None,
                    })
                })
                .await?
            }
            ResourceKind::Image => self.list_images(token, account_id).await?,
            ResourceKind::StreamVideo => {
                let path = format!("/accounts/{account_id}/stream");
                let query = [("limit", MAX_RESOURCES.to_string())];
                self.list_unpaged(token, &path, &query, |row| {
                    let id = extract_str(row, "uid")?;
                    let name = row["meta"]["name"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| id.clone());
                    Some(RemoteResource {
                        kind,
                        id,
                        name,
                        zone_id: None,
                    })
                })
                .await?
            }
        };

        out.truncate(MAX_RESOURCES);
        Ok(out)
    }

    /// Delete one resource by `id`. A remote 404 returns
    /// [`Deleted::AlreadyGone`]. Kinds Cloudflare exposes no delete endpoint
    /// for (such as `durable_object_ns`) fail with [`Error::Invalid`].
    pub async fn delete_resource(
        &self,
        token: &Token,
        account_id: &str,
        kind: ResourceKind,
        id: &str,
        zone: Option<&str>,
    ) -> Result<Deleted> {
        let account_id = path_part("account", account_id)?;
        let id = path_part(kind.as_str(), id)?;

        let path = match kind {
            ResourceKind::DurableObjectNs => {
                return Err(Error::Invalid(
                    "Cloudflare has no API to delete durable_object_ns; delete the owning Worker instead"
                        .into(),
                ));
            }
            ResourceKind::Worker => format!("/accounts/{account_id}/workers/scripts/{id}"),
            ResourceKind::ContainerApp => {
                format!("/accounts/{account_id}/containers/applications/{id}")
            }
            ResourceKind::Workflow => format!("/accounts/{account_id}/workflows/{id}"),
            ResourceKind::PagesProject => format!("/accounts/{account_id}/pages/projects/{id}"),
            ResourceKind::D1 => format!("/accounts/{account_id}/d1/database/{id}"),
            ResourceKind::R2Bucket => format!("/accounts/{account_id}/r2/buckets/{id}"),
            ResourceKind::KvNamespace => {
                format!("/accounts/{account_id}/storage/kv/namespaces/{id}")
            }
            ResourceKind::Queue => format!("/accounts/{account_id}/queues/{id}"),
            ResourceKind::Hyperdrive => format!("/accounts/{account_id}/hyperdrive/configs/{id}"),
            ResourceKind::VectorizeIndex => {
                format!("/accounts/{account_id}/vectorize/v2/indexes/{id}")
            }
            ResourceKind::AiGateway => format!("/accounts/{account_id}/ai-gateway/gateways/{id}"),
            ResourceKind::Autorag => format!("/accounts/{account_id}/ai-search/instances/{id}"),
            ResourceKind::Pipeline => {
                format!("/accounts/{account_id}/pipelines/v1/pipelines/{id}")
            }
            ResourceKind::SecretsStore => {
                format!("/accounts/{account_id}/secrets_store/stores/{id}")
            }
            ResourceKind::TurnstileWidget => {
                format!("/accounts/{account_id}/challenges/widgets/{id}")
            }
            ResourceKind::DnsRecord => {
                let zone_id = require_zone(kind, zone)?;
                format!("/zones/{zone_id}/dns_records/{id}")
            }
            ResourceKind::WorkerDomain => format!("/accounts/{account_id}/workers/domains/{id}"),
            ResourceKind::WorkerRoute => {
                let zone_id = require_zone(kind, zone)?;
                format!("/zones/{zone_id}/workers/routes/{id}")
            }
            ResourceKind::Tunnel => format!("/accounts/{account_id}/cfd_tunnel/{id}"),
            ResourceKind::Image => format!("/accounts/{account_id}/images/v1/{id}"),
            ResourceKind::StreamVideo => format!("/accounts/{account_id}/stream/{id}"),
        };

        // A Worker that others bind to, or that holds Durable Objects, is only
        // deleted with `force`; whoever asked has already confirmed.
        let query: &[(&str, String)] = if kind == ResourceKind::Worker {
            &[("force", "true".to_owned())]
        } else {
            &[]
        };
        match self.call(token, Method::DELETE, &path, query, None).await {
            Ok(_) => Ok(Deleted::Deleted),
            Err(Error::NotFound) => Ok(Deleted::AlreadyGone),
            Err(error) => Err(error),
        }
    }

    async fn list_unpaged<F>(
        &self,
        token: &Token,
        path: &str,
        query: &[(&str, String)],
        mut parse: F,
    ) -> Result<Vec<RemoteResource>>
    where
        F: FnMut(&Value) -> Option<RemoteResource>,
    {
        let body = self.get(token, path, query).await?;
        let mut out = Vec::new();
        if let Some(rows) = body["result"].as_array() {
            for row in rows {
                if let Some(item) = parse(row) {
                    out.push(item);
                    if out.len() >= MAX_RESOURCES {
                        break;
                    }
                }
            }
        }
        Ok(out)
    }

    async fn list_paged<F>(
        &self,
        token: &Token,
        path: &str,
        extra_query: &[(&str, String)],
        per_page: u32,
        mut parse: F,
    ) -> Result<Vec<RemoteResource>>
    where
        F: FnMut(&Value) -> Option<RemoteResource>,
    {
        let mut out = Vec::new();
        for page in 1..=MAX_PAGES {
            let mut query = Vec::with_capacity(extra_query.len() + 2);
            query.extend_from_slice(extra_query);
            query.push(("per_page", per_page.to_string()));
            query.push(("page", page.to_string()));

            let body = self.get(token, path, &query).await?;
            let rows = body["result"].as_array().cloned().unwrap_or_default();
            for row in &rows {
                if let Some(item) = parse(row) {
                    out.push(item);
                    if out.len() >= MAX_RESOURCES {
                        return Ok(out);
                    }
                }
            }
            if !crate::client::has_more_pages(page, per_page, rows.len(), &body["result_info"]) {
                break;
            }
        }
        Ok(out)
    }

    async fn list_images(&self, token: &Token, account_id: &str) -> Result<Vec<RemoteResource>> {
        let path = format!("/accounts/{account_id}/images/v2");
        let mut out = Vec::new();
        let mut continuation: Option<String> = None;

        for _ in 0..MAX_PAGES {
            let mut query = vec![("per_page", DEFAULT_PER_PAGE.to_string())];
            if let Some(ref token_str) = continuation {
                query.push(("continuation_token", token_str.clone()));
            }
            let body = self.get(token, &path, &query).await?;
            let rows = body["result"]["images"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            for row in &rows {
                if let Some(id) = extract_str(row, "id") {
                    let name = extract_str(row, "filename").unwrap_or_else(|| id.clone());
                    out.push(RemoteResource {
                        kind: ResourceKind::Image,
                        id,
                        name,
                        zone_id: None,
                    });
                    if out.len() >= MAX_RESOURCES {
                        return Ok(out);
                    }
                }
            }
            let next = body["result"]["continuation_token"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if rows.is_empty() || next.is_none() || next == continuation {
                break;
            }
            continuation = next;
        }
        Ok(out)
    }
}
