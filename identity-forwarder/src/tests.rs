//! The loopback forwarder against a stand-in Swarm on 127.0.0.1.

use std::sync::{Arc, Mutex};

use axum::http::HeaderMap;

use super::*;

type Seen = Arc<Mutex<Vec<(String, Option<String>, Option<String>)>>>;

async fn swarm() -> (u16, Seen) {
    let seen: Seen = Arc::default();
    let record = seen.clone();
    let app = axum::Router::new().fallback(move |uri: Uri, headers: HeaderMap| {
        let record = record.clone();
        async move {
            let header = |name: &str| {
                headers
                    .get(name)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned)
            };
            record
                .lock()
                .unwrap()
                .push((uri.to_string(), header("authorization"), header(HEADER)));
            StatusCode::OK
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (port, seen)
}

async fn spawn(forwarder: Forwarder) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router(Arc::new(forwarder)))
            .await
            .unwrap();
    });
    format!("http://{addr}")
}

/// A stock client's call (bearer only) reaches the fixed upstream with the
/// pod's token added and a forged copy replaced; other paths (including
/// `/mcp/` by default) go nowhere.
#[tokio::test]
async fn a_fixed_upstream_gets_the_pods_identity() {
    let dir = std::env::temp_dir().join(format!("dif-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let token = dir.join("token");
    std::fs::write(&token, "eyJ.pod.sig\n").unwrap();
    let (port, seen) = swarm().await;
    let base =
        spawn(Forwarder::fixed(format!("http://127.0.0.1:{port}/llm"), token).allowing_loopback())
            .await;
    let client = reqwest::Client::new();
    let ok = client
        .post(format!("{base}/llm/openrouter/v1/chat/completions"))
        .bearer_auth("pt_x")
        .header(HEADER, "forged")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200);
    let outside = client.get(format!("{base}/mcp/x/y")).send().await.unwrap();
    assert_eq!(outside.status(), 404);
    assert_eq!(
        seen.lock().unwrap().clone(),
        [(
            "/llm/openrouter/v1/chat/completions".to_owned(),
            Some("Bearer pt_x".to_owned()),
            Some("eyJ.pod.sig".to_owned()),
        )]
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// Opting in with `allowing_mcp` forwards `/mcp/` beside `/llm/` with the
/// pod's identity token while still blocking every other prefix and traversal.
#[tokio::test]
async fn allowing_mcp_forwards_mcp_paths_strictly() {
    let dir = std::env::temp_dir().join(format!("dif-mcp-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let token = dir.join("token");
    std::fs::write(&token, "eyJ.pod.mcp\n").unwrap();
    let (port, seen) = swarm().await;
    let base = spawn(
        Forwarder::fixed(format!("http://127.0.0.1:{port}/llm"), token)
            .allowing_mcp()
            .allowing_loopback(),
    )
    .await;
    let client = reqwest::Client::new();

    // Both `/llm/` and `/mcp/` reach Swarm with the pod's identity token and
    // any forged identity header replaced.
    let llm = client
        .post(format!("{base}/llm/openrouter/v1/chat/completions"))
        .bearer_auth("pt_llm")
        .header(HEADER, "forged")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(llm.status(), 200);

    let mcp = client
        .post(format!("{base}/mcp/inst-1/github?k=1"))
        .bearer_auth("pt_mcp")
        .header(HEADER, "forged")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(mcp.status(), 200);

    // Other prefixes, bare `/mcp`, sibling prefix lookalikes, and traversal
    // attempts (plain, encoded, backslash) are all refused.
    for target in [
        "/",
        "/mcp",
        "/mcpx/inst-1/github",
        "/mcp-other/x",
        "//mcp/inst-1/github",
        "/llm",
        "/llmx/v1/models",
        "/v1/instances",
        "/artifacts/a",
        "/services/s",
        "/admin/secret",
        "/mcp/../admin",
        "/mcp/%2e%2e/admin",
        "/mcp/%2E%2E/admin",
        "/mcp/.%2e/admin",
        "/mcp/x/%2e%2e/%2e%2e/admin",
        "/mcp/x\\..\\..\\admin",
        "/mcp/./x",
        "/mcp/a%2fb",
        "/mcp/a%5cb",
        "/mcp/a%00b",
        "/llm/../mcp/inst-1/github",
        "/mcp/../llm/openrouter/v1/models",
    ] {
        let status = raw_get(&base, target).await;
        assert_eq!(status, 404, "{target} must be refused");
    }

    assert_eq!(
        seen.lock().unwrap().clone(),
        [
            (
                "/llm/openrouter/v1/chat/completions".to_owned(),
                Some("Bearer pt_llm".to_owned()),
                Some("eyJ.pod.mcp".to_owned()),
            ),
            (
                "/mcp/inst-1/github?k=1".to_owned(),
                Some("Bearer pt_mcp".to_owned()),
                Some("eyJ.pod.mcp".to_owned()),
            ),
        ]
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// When the upstream URL sits under a base path (`<base>/llm`), `allowing_mcp`
/// scopes MCP forwarding to the sibling `<base>/mcp/` and refuses root `/mcp/`.
#[tokio::test]
async fn allowing_mcp_preserves_upstream_base_prefix() {
    let dir = std::env::temp_dir().join(format!("dif-mcp-base-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let token = dir.join("token");
    std::fs::write(&token, "eyJ.pod.base\n").unwrap();
    let (port, seen) = swarm().await;
    let base = spawn(
        Forwarder::fixed(format!("http://127.0.0.1:{port}/swarm/llm"), token)
            .allowing_mcp()
            .allowing_loopback(),
    )
    .await;
    assert_eq!(raw_get(&base, "/swarm/llm/openrouter/v1/models").await, 200);
    assert_eq!(raw_get(&base, "/swarm/mcp/inst-1/github").await, 200);
    assert_eq!(raw_get(&base, "/mcp/inst-1/github").await, 404);
    assert_eq!(raw_get(&base, "/llm/openrouter/v1/models").await, 404);
    let paths: Vec<_> = seen.lock().unwrap().iter().map(|s| s.0.clone()).collect();
    assert_eq!(
        paths,
        [
            "/swarm/llm/openrouter/v1/models",
            "/swarm/mcp/inst-1/github"
        ]
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// The sidecar binary refuses a loopback, credentialed or non-HTTP upstream
/// at start; a real Swarm address passes.
#[test]
fn upstreams_are_checked() {
    for bad in [
        "http://127.0.0.1:6081/llm",
        "http://localhost/llm",
        "http://[::1]/llm",
        "http://0.0.0.0/llm",
        "http://u:p@10.96.0.80:8080/llm",
        "file:///etc/passwd",
        "not a url",
    ] {
        assert!(check_upstream(bad, false).is_err(), "{bad}");
    }
    assert!(check_upstream("http://10.96.0.80:8080/llm", false).is_ok());
}

#[tokio::test]
async fn the_forwarder_listens_on_loopback_only() {
    let forwarder = Arc::new(Forwarder::fixed(
        "http://10.96.0.80:8080/llm".into(),
        "/none".into(),
    ));
    let error = serve("0.0.0.0:0".parse().unwrap(), forwarder)
        .await
        .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
}

/// Sends `GET <target>` verbatim (no client-side URL normalisation) and
/// returns the status code.
async fn raw_get(base: &str, target: &str) -> u16 {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let addr = base.trim_start_matches("http://");
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let request = format!("GET {target} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    stream.read_to_end(&mut out).await.unwrap();
    let text = String::from_utf8_lossy(&out);
    text.split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

/// SEC-05: encoded or backslash dot segments must not climb out of the
/// upstream's `/llm` prefix once `Url::set_path` normalises them.
#[tokio::test]
async fn encoded_dot_segments_cannot_leave_the_prefix() {
    let dir = std::env::temp_dir().join(format!("dif-dots-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let token = dir.join("token");
    std::fs::write(&token, "eyJ.pod.sig\n").unwrap();
    let (port, seen) = swarm().await;
    let base =
        spawn(Forwarder::fixed(format!("http://127.0.0.1:{port}/llm"), token).allowing_loopback())
            .await;
    for target in [
        "/llm/%2e%2e/admin",
        "/llm/%2E%2E/admin",
        "/llm/.%2e/admin",
        "/llm/x/%2e%2e/%2e%2e/admin",
        "/llm/x\\..\\..\\admin",
        "/llm/./x",
        "/llm/a%2fb",
        "/llm/a%5cb",
    ] {
        let status = raw_get(&base, target).await;
        assert_eq!(status, 404, "{target} must be refused");
    }
    let leaked: Vec<_> = seen.lock().unwrap().iter().map(|s| s.0.clone()).collect();
    assert!(leaked.is_empty(), "requests escaped to {leaked:?}");
    // An ordinary path still goes through.
    assert_eq!(raw_get(&base, "/llm/openrouter/v1/models").await, 200);
    let _ = std::fs::remove_dir_all(dir);
}
