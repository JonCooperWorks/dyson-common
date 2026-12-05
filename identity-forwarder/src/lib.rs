//! The loopback identity forwarder: it adds a pod's workload identity token to
//! Swarm proxy calls whose client cannot.
//!
//! Stock clients (OpenAI SDKs, upstream agent harnesses) know a base URL and a
//! bearer, nothing else: they cannot add `X-Dyson-Workload-Identity`, let
//! alone re-read a token kubelet rotates every ten minutes. Their base URL
//! points here instead. The forwarder passes each request on to Swarm
//! unchanged, bearer included, and adds the header from the projected token,
//! read per request; a client-sent copy is replaced.
//!
//! Deployments that use it:
//! - Cyber microVMs (Glitch / Cyber Dyson), where the upstream comes from the
//!   VM's envelope (and can change on configure), optionally opting in to
//!   forwarding `/mcp/` paths beside `/llm/` via [`Forwarder::allowing_mcp`];
//! - the Service namespace sidecar (`dyson-identity-forwarder` binary in
//!   `dyson-swarm`), with a fixed upstream given on the command line.
//!
//! It listens on loopback only, forwards only below the upstream's own path
//! (`/llm/…`, plus `/mcp/…` only when opted in), never to a loopback upstream,
//! never following a redirect, and never sends the token anywhere but that
//! upstream.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, HeaderName, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};

/// Swarm's `WORKLOAD_IDENTITY_DIR` + `/token` (dyson-swarm-core
/// `config::runtime`), the projected token every workload pod mounts.
pub const TOKEN_FILE: &str = "/var/run/dyson/identity/token";
/// Swarm's `WORKLOAD_IDENTITY_HEADER`.
pub const HEADER: &str = "x-dyson-workload-identity";
/// A token longer than Swarm accepts is not sent.
const MAX_TOKEN_BYTES: usize = 8 * 1024;
/// Large prompts (long tool outputs) are legitimate; Swarm caps them itself.
const MAX_BODY: usize = 64 * 1024 * 1024;

/// The current token in `path`, when the pod carries one.
pub fn read_token(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let token = text.trim();
    (!token.is_empty() && token.len() <= MAX_TOKEN_BYTES).then(|| token.to_owned())
}

/// Where the forwarder finds Swarm's URL, read on every request.
pub type UpstreamSource = Box<dyn Fn() -> Result<String, &'static str> + Send + Sync>;

/// The forwarder's state: where Swarm and the token are.
pub struct Forwarder {
    upstream: UpstreamSource,
    token: PathBuf,
    client: reqwest::Client,
    /// Tests stand Swarm up on 127.0.0.1.
    allow_loopback: bool,
    /// Opt-in: also forward `/mcp/` paths beside the upstream's `/llm/` prefix.
    allow_mcp: bool,
}

impl Forwarder {
    // The only destination is the configured Swarm URL, never one from a
    // request (no SSRF guard to apply).
    #[allow(clippy::disallowed_methods)]
    pub fn new(upstream: UpstreamSource, token: PathBuf) -> Self {
        // No redirects: the bearer and token go to Swarm's URL or nowhere.
        // Swarm is reached directly (no proxy). No overall timeout:
        // completions stream for minutes.
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .unwrap_or_default();
        Self {
            upstream,
            token,
            client,
            allow_loopback: false,
            allow_mcp: false,
        }
    }

    /// A forwarder to one fixed Swarm URL (the Service sidecar).
    pub fn fixed(upstream: String, token: PathBuf) -> Self {
        Self::new(Box::new(move || Ok(upstream.clone())), token)
    }

    /// Also forward `/mcp/` paths beside the upstream's own path prefix (e.g.
    /// `/llm/`), so clients calling Swarm's MCP proxy through this forwarder
    /// carry the pod's workload identity token too. Off by default.
    #[must_use]
    pub fn allowing_mcp(mut self) -> Self {
        self.allow_mcp = true;
        self
    }

    /// Tests only: accept a loopback upstream.
    #[cfg(any(test, feature = "test-loopback"))]
    pub fn allowing_loopback(mut self) -> Self {
        self.allow_loopback = true;
        self
    }

    /// The upstream origin and path prefix, or why there is none.
    fn upstream(&self) -> Result<(url::Url, String), &'static str> {
        let raw = (self.upstream)()?;
        let url = check_upstream(&raw, self.allow_loopback)?;
        let prefix = url.path().trim_end_matches('/').to_owned();
        Ok((url, prefix))
    }
}

/// Parse an upstream URL. A loopback upstream is refused unless
/// `allow_loopback`: it could only be this forwarder or a local process,
/// never Swarm. So is one with credentials or a scheme other than HTTP(S).
pub fn check_upstream(raw: &str, allow_loopback: bool) -> Result<url::Url, &'static str> {
    let url = url::Url::parse(raw).map_err(|_| "invalid Swarm upstream")?;
    let loopback = match url.host() {
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback() || ip.is_unspecified(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback() || ip.is_unspecified(),
        None => true,
    };
    if !matches!(url.scheme(), "http" | "https")
        || (loopback && !allow_loopback)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("invalid Swarm upstream");
    }
    Ok(url)
}

/// The forwarder's routes: everything, checked in [`forward`].
pub fn router(forwarder: Arc<Forwarder>) -> axum::Router {
    axum::Router::new()
        .fallback(forward)
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .with_state(forwarder)
}

/// Request headers never passed on: hop-by-hop ones, `Host` (reqwest sets
/// the upstream's), and any identity the client sent (only the pod's own is).
fn dropped(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "host"
            | "connection"
            | "keep-alive"
            | "proxy-authorization"
            | "proxy-connection"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "content-length"
            | HEADER
    )
}

/// A path `Url::set_path` takes as written: no dot segments (plain or
/// percent-encoded), no backslashes (a separator in special URLs), no
/// encoded separators and no control characters.
fn plain_path(path: &str) -> bool {
    if path.chars().any(|c| c == '\\' || c.is_control()) {
        return false;
    }
    let lower = path.to_ascii_lowercase();
    if ["%2e", "%2f", "%5c", "%00"]
        .iter()
        .any(|e| lower.contains(e))
    {
        return false;
    }
    !path.split('/').any(|seg| seg == "." || seg == "..")
}

/// Whether `path` sits strictly under `prefix` (followed by `/`).
fn inside_prefix(path: &str, prefix: &str) -> bool {
    path.strip_prefix(prefix)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// The `/mcp` prefix paired with `upstream_prefix`: sibling `<base>/mcp` when
/// the upstream ends in `/llm`, otherwise `/mcp`.
fn mcp_prefix(upstream_prefix: &str) -> String {
    match upstream_prefix.strip_suffix("/llm") {
        Some(base) => format!("{base}/mcp"),
        None => "/mcp".to_owned(),
    }
}

/// Whether `path` sits strictly under an allowed Swarm proxy prefix.
fn allowed_path(path: &str, upstream_prefix: &str, allow_mcp: bool) -> bool {
    inside_prefix(path, upstream_prefix)
        || (allow_mcp && inside_prefix(path, &mcp_prefix(upstream_prefix)))
}

async fn forward(
    State(f): State<Arc<Forwarder>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (upstream, prefix) = match f.upstream() {
        Ok(found) => found,
        Err(why) => return (StatusCode::BAD_GATEWAY, why).into_response(),
    };
    let path = uri.path();
    // Only Swarm's own proxy surface, e.g. `/llm/openrouter/v1/...` (plus
    // `/mcp/...` when opted in).
    if !allowed_path(path, &prefix, f.allow_mcp) || !plain_path(path) {
        return (StatusCode::NOT_FOUND, "not a Swarm proxy path").into_response();
    }
    let mut target = upstream;
    target.set_path(path);
    // `set_path` normalises; whatever it made must still sit under an allowed prefix.
    if !allowed_path(target.path(), &prefix, f.allow_mcp) {
        return (StatusCode::NOT_FOUND, "not a Swarm proxy path").into_response();
    }
    target.set_query(uri.query());
    target.set_fragment(None);

    let mut request = f.client.request(method, target).body(body);
    for (name, value) in &headers {
        if !dropped(name) {
            request = request.header(name, value);
        }
    }
    if let Some(token) = read_token(&f.token) {
        request = request.header(HEADER, token);
    }
    // Errors name a status only: reqwest's text could carry the URL.
    let response = match request.send().await {
        Ok(response) => response,
        Err(e) if e.is_timeout() => return StatusCode::GATEWAY_TIMEOUT.into_response(),
        Err(_) => return StatusCode::BAD_GATEWAY.into_response(),
    };
    let mut out = Response::builder().status(response.status().as_u16());
    for (name, value) in response.headers() {
        if !dropped(name) {
            out = out.header(name.as_str(), value.as_bytes());
        }
    }
    out.body(Body::from_stream(response.bytes_stream()))
        .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
}

/// Serve the forwarder on `addr`, which must be loopback: anything else
/// would hand the pod's identity to whoever can reach the port.
pub async fn serve(addr: std::net::SocketAddr, forwarder: Arc<Forwarder>) -> std::io::Result<()> {
    if !addr.ip().is_loopback() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "the identity forwarder listens on loopback only",
        ));
    }
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(addr = %listener.local_addr()?, "identity forwarder listening");
    axum::serve(listener, router(forwarder)).await
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests;
