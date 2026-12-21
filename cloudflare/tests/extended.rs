//! Tests for accounts, tokens, R2, Containers, cross-product resource
//! inventory/teardown, capability probing, redacted Debug, and raw forwarding
//! against a local axum stand-in.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::IntoResponse,
    routing::{any, delete, get, post},
};
use dyson_cloudflare::{
    ALL_CAPABILITIES, Client, Deleted, Error, JURISDICTION_HEADER, RemoteResource, ResourceKind,
    Secret, TempR2Request, Token,
};
use serde_json::{Value, json};

const TOKEN: &str = "cf-test-token-extended-0001";
const ACCOUNT: &str = "acc1234567890abcdef";
const ZONE: &str = "zone1234567890abcdef";

#[derive(Default)]
struct StateData {
    subdomain: Option<String>,
    subdomain_error_code: Option<i64>,
    deleted_paths: Vec<String>,
    gone_paths: BTreeSet<String>,
    r2_jurisdictions_seen: Vec<Option<String>>,
    last_request_body: Option<Value>,
    probe_overrides: BTreeMap<String, (StatusCode, Value)>,
}

type Shared = Arc<Mutex<StateData>>;
type Answer = (StatusCode, Json<Value>);

fn ok(result: Value) -> Answer {
    (
        StatusCode::OK,
        Json(json!({"success": true, "errors": [], "result": result})),
    )
}

fn missing() -> Answer {
    (
        StatusCode::NOT_FOUND,
        Json(json!({"success": false, "errors": [{"code": 7003, "message": "Not found"}]})),
    )
}

fn check_auth(headers: &HeaderMap) -> Option<Answer> {
    let expected = format!("Bearer {TOKEN}");
    let values: Vec<&str> = headers
        .get_all("authorization")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect();
    if values == [expected.as_str()] {
        None
    } else {
        Some((
            StatusCode::FORBIDDEN,
            Json(json!({"success": false, "errors": [{"code": 9109, "message": "Invalid token"}]})),
        ))
    }
}

async fn accounts_list(Query(q): Query<BTreeMap<String, String>>, headers: HeaderMap) -> Answer {
    if let Some(no) = check_auth(&headers) {
        return no;
    }
    let page: u32 = q.get("page").and_then(|p| p.parse().ok()).unwrap_or(1);
    assert_eq!(q.get("per_page").map(String::as_str), Some("50"));
    // Uses total_count + per_page without total_pages (matching Cloudflare's OpenAPI).
    let rows = match page {
        1 => json!([{"id": "acc-1", "name": "Alpha"}]),
        2 => json!([{"id": "acc-2", "name": "Beta"}]),
        _ => json!([]),
    };
    (
        StatusCode::OK,
        Json(json!({
            "success": true,
            "errors": [],
            "result": rows,
            "result_info": {"page": page, "per_page": 1, "count": 1, "total_count": 2},
        })),
    )
}

async fn subdomain_get(State(state): State<Shared>, headers: HeaderMap) -> Answer {
    if let Some(no) = check_auth(&headers) {
        return no;
    }
    let s = state.lock().unwrap();
    if let Some(code) = s.subdomain_error_code {
        return (
            StatusCode::BAD_REQUEST,
            Json(
                json!({"success": false, "errors": [{"code": code, "message": "not registered"}]}),
            ),
        );
    }
    match &s.subdomain {
        Some(sub) => ok(json!({"subdomain": sub})),
        None => missing(),
    }
}

async fn subdomain_put(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Answer {
    if let Some(no) = check_auth(&headers) {
        return no;
    }
    let sub = body["subdomain"].as_str().unwrap().to_owned();
    let mut s = state.lock().unwrap();
    s.subdomain = Some(sub.clone());
    s.subdomain_error_code = None;
    ok(json!({"subdomain": sub}))
}

async fn permission_groups(
    Query(q): Query<BTreeMap<String, String>>,
    headers: HeaderMap,
) -> Answer {
    if let Some(no) = check_auth(&headers) {
        return no;
    }
    let page: u32 = q.get("page").and_then(|p| p.parse().ok()).unwrap_or(1);
    let rows = match page {
        1 => {
            json!([{"id": "pg-1", "name": "Workers Scripts Write", "scopes": ["com.cloudflare.api.account"]}])
        }
        2 => {
            json!([{"id": "pg-2", "name": "DNS Write", "scopes": ["com.cloudflare.api.account.zone"]}])
        }
        _ => json!([]),
    };
    (
        StatusCode::OK,
        Json(json!({
            "success": true,
            "errors": [],
            "result": rows,
            "result_info": {"page": page, "per_page": 1, "count": 1, "total_count": 2},
        })),
    )
}

async fn create_token(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Answer {
    if let Some(no) = check_auth(&headers) {
        return no;
    }
    state.lock().unwrap().last_request_body = Some(body);
    ok(json!({
        "id": "tok-new-1",
        "value": "super-secret-minted-token-value-9999",
    }))
}

async fn delete_token(
    State(state): State<Shared>,
    Path((acc, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Answer {
    if let Some(no) = check_auth(&headers) {
        return no;
    }
    state
        .lock()
        .unwrap()
        .deleted_paths
        .push(format!("/accounts/{acc}/tokens/{id}"));
    ok(json!({"id": id}))
}

async fn r2_buckets_list(
    State(state): State<Shared>,
    Query(q): Query<BTreeMap<String, String>>,
    headers: HeaderMap,
) -> Answer {
    if let Some(no) = check_auth(&headers) {
        return no;
    }
    let jur = headers
        .get(JURISDICTION_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    state
        .lock()
        .unwrap()
        .r2_jurisdictions_seen
        .push(jur.clone());
    let cursor = q.get("cursor").map(String::as_str);
    match cursor {
        None => (
            StatusCode::OK,
            Json(json!({
                "success": true,
                "errors": [],
                "result": {"buckets": [{"name": "bucket-a", "jurisdiction": jur.as_deref().unwrap_or("default")}]},
                "result_info": {"cursor": "cur-2"},
            })),
        ),
        Some("cur-2") => (
            StatusCode::OK,
            Json(json!({
                "success": true,
                "errors": [],
                "result": {"buckets": [{"name": "bucket-b", "jurisdiction": jur.as_deref().unwrap_or("default")}]},
                "result_info": {"cursor": ""},
            })),
        ),
        _ => ok(json!({"buckets": []})),
    }
}

async fn r2_buckets_create(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Answer {
    if let Some(no) = check_auth(&headers) {
        return no;
    }
    let jur = headers
        .get(JURISDICTION_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let mut s = state.lock().unwrap();
    s.r2_jurisdictions_seen.push(jur.clone());
    s.last_request_body = Some(body.clone());
    ok(json!({
        "name": body["name"],
        "location": body["locationHint"],
        "jurisdiction": jur.unwrap_or_else(|| "default".into()),
    }))
}

async fn r2_temp_creds(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Answer {
    if let Some(no) = check_auth(&headers) {
        return no;
    }
    let jur = headers
        .get(JURISDICTION_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let mut s = state.lock().unwrap();
    s.r2_jurisdictions_seen.push(jur);
    s.last_request_body = Some(body);
    ok(json!({
        "accessKeyId": "AKIA_TEMP_1234",
        "secretAccessKey": "r2-top-secret-access-key-xyz",
        "sessionToken": "r2-top-secret-session-token-abc",
    }))
}

async fn registry_creds(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Answer {
    if let Some(no) = check_auth(&headers) {
        return no;
    }
    state.lock().unwrap().last_request_body = Some(body);
    // Real Cloudflare endpoint returns 201 Created.
    (
        StatusCode::CREATED,
        Json(json!({
            "success": true,
            "errors": [],
            "result": {
                "username": "v1",
                "password": "eyJ.registry-super-secret-jwt.sig",
            }
        })),
    )
}

async fn container_apps_list(
    Query(q): Query<BTreeMap<String, String>>,
    headers: HeaderMap,
) -> Answer {
    if let Some(no) = check_auth(&headers) {
        return no;
    }
    match q.get("page_token").map(String::as_str) {
        None => (
            StatusCode::OK,
            Json(json!({
                "success": true,
                "errors": [],
                "result": [{"id": "app-1", "name": "api-box", "instances": 2, "max_instances": 5}],
                "result_info": {"next_page_token": "tok-2"},
            })),
        ),
        Some("tok-2") => (
            StatusCode::OK,
            Json(json!({
                "success": true,
                "errors": [],
                "result": [{"id": "app-2", "name": "worker-box"}],
                "result_info": {},
            })),
        ),
        _ => ok(json!([])),
    }
}

async fn record_delete(state: &Shared, path: String, headers: &HeaderMap) -> Answer {
    if let Some(no) = check_auth(headers) {
        return no;
    }
    if let Some(jur) = headers
        .get(JURISDICTION_HEADER)
        .and_then(|v| v.to_str().ok())
    {
        state
            .lock()
            .unwrap()
            .r2_jurisdictions_seen
            .push(Some(jur.to_owned()));
    }
    let mut s = state.lock().unwrap();
    if s.gone_paths.contains(&path) {
        return missing();
    }
    s.deleted_paths.push(path);
    ok(json!({}))
}

async fn list_resource_endpoint(
    State(state): State<Shared>,
    headers: HeaderMap,
    uri: axum::http::Uri,
    Query(q): Query<BTreeMap<String, String>>,
) -> Answer {
    if let Some(no) = check_auth(&headers) {
        return no;
    }
    let path = uri.path();
    if let Some((status, body)) = state.lock().unwrap().probe_overrides.get(path).cloned() {
        return (status, Json(body));
    }
    let page: u32 = q.get("page").and_then(|p| p.parse().ok()).unwrap_or(1);

    if path == "/accounts/acc_many/d1/database" {
        return (
            StatusCode::OK,
            Json(json!({
                "success": true,
                "errors": [],
                "result": [{"uuid": format!("d1-{page}"), "name": format!("db-{page}")}],
                "result_info": {"page": page, "total_pages": 100},
            })),
        );
    }

    if path.ends_with("/workers/scripts") {
        ok(json!([{"id": "my-worker"}]))
    } else if path.ends_with("/workflows") {
        let rows = if page == 1 {
            json!([{"id": "wf-uuid-1", "name": "wf-one"}])
        } else {
            json!([{"id": "wf-uuid-2", "name": "wf-two"}])
        };
        (
            StatusCode::OK,
            Json(
                json!({"success": true, "errors": [], "result": rows, "result_info": {"page": page, "total_pages": 2}}),
            ),
        )
    } else if path.ends_with("/workers/durable_objects/namespaces") {
        ok(json!([{"id": "do-ns-1", "name": "chat-room", "class": "ChatRoom"}]))
    } else if path.ends_with("/pages/projects") {
        // Pages enforces per_page <= 10.
        let per_page: u32 = q.get("per_page").and_then(|v| v.parse().ok()).unwrap_or(10);
        assert!(per_page <= 10, "pages per_page exceeded 10: {per_page}");
        ok(json!([{"id": "pg-uuid", "name": "docs-site"}]))
    } else if path.ends_with("/d1/database") {
        let per_page: u32 = q.get("per_page").and_then(|v| v.parse().ok()).unwrap_or(10);
        assert!(per_page >= 10, "d1 per_page below 10: {per_page}");
        ok(json!([{"uuid": "d1-uuid-1", "name": "app-db"}]))
    } else if path.ends_with("/storage/kv/namespaces") {
        ok(json!([{"id": "kv-1", "title": "sessions"}]))
    } else if path.ends_with("/queues") {
        ok(json!([{"queue_id": "q-1", "queue_name": "jobs"}]))
    } else if path.ends_with("/hyperdrive/configs") {
        ok(json!([{"id": "hd-1", "name": "pg-pool"}]))
    } else if path.ends_with("/vectorize/v2/indexes") {
        ok(json!([{"name": "docs-embeddings"}]))
    } else if path.ends_with("/ai-gateway/gateways") {
        ok(json!([{"id": "main-gateway"}]))
    } else if path.ends_with("/ai-search/instances") {
        ok(json!([{"id": "kb-rag"}]))
    } else if path.ends_with("/pipelines/v1/pipelines") {
        ok(json!([{"id": "pipe-1", "name": "events-pipe"}]))
    } else if path.ends_with("/secrets_store/stores") {
        ok(json!([{"id": "store-1", "name": "prod-secrets"}]))
    } else if path.ends_with("/challenges/widgets") {
        let per_page: u32 = q.get("per_page").and_then(|v| v.parse().ok()).unwrap_or(5);
        assert!(per_page >= 5, "turnstile per_page below 5: {per_page}");
        ok(json!([{"sitekey": "0x4AAAAAAA_widget", "name": "login-widget"}]))
    } else if path.ends_with("/dns_records") {
        ok(json!([{"id": "dns-1", "name": "api.example.com", "type": "A", "content": "1.2.3.4"}]))
    } else if path.ends_with("/workers/domains") {
        let z = q.get("zone_id").cloned().unwrap_or_else(|| ZONE.to_owned());
        ok(json!([{"id": "wd-1", "hostname": "app.example.com", "zone_id": z}]))
    } else if path.ends_with("/workers/routes") {
        ok(json!([{"id": "wr-1", "pattern": "example.com/api/*", "script": "my-worker"}]))
    } else if path.ends_with("/cfd_tunnel") {
        if let Some(is_del) = q.get("is_deleted") {
            assert_eq!(is_del, "false");
        }
        ok(json!([{"id": "tun-1", "name": "home-tunnel"}]))
    } else if path.ends_with("/images/v2") {
        let per_page: u32 = q.get("per_page").and_then(|v| v.parse().ok()).unwrap_or(10);
        assert!(per_page >= 10, "images/v2 per_page below 10: {per_page}");
        match q.get("continuation_token").map(String::as_str) {
            None => ok(json!({
                "images": [{"id": "img-1", "filename": "logo.png"}],
                "continuation_token": "img-next",
            })),
            Some("img-next") => ok(json!({
                "images": [{"id": "img-2", "filename": "hero.webp"}],
            })),
            _ => ok(json!({"images": []})),
        }
    } else if path.ends_with("/stream") {
        ok(json!([{"uid": "vid-1", "meta": {"name": "demo.mp4"}}]))
    } else if path.ends_with("/ai/models/search") || path.ends_with("/browser-run/devtools/session")
    {
        ok(json!([]))
    } else if path == "/zones" {
        let per_page: u32 = q.get("per_page").and_then(|v| v.parse().ok()).unwrap_or(5);
        assert!(per_page >= 5, "zones per_page below 5: {per_page}");
        ok(json!([{"id": ZONE, "name": "example.com", "status": "active"}]))
    } else {
        missing()
    }
}

async fn delete_fallback(
    State(state): State<Shared>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> Answer {
    record_delete(&state, uri.path().to_owned(), &headers).await
}

async fn forward_echo(
    method: axum::http::Method,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    let auths: Vec<String> = headers
        .get_all("authorization")
        .iter()
        .filter_map(|v| v.to_str().ok().map(str::to_owned))
        .collect();
    let custom = headers
        .get("x-custom-proxy")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    (
        StatusCode::ACCEPTED,
        Json(json!({
            "method": method.as_str(),
            "path_and_query": uri.path_and_query().map(|pq| pq.as_str()).unwrap_or(""),
            "auths": auths,
            "custom": custom,
            "body": String::from_utf8_lossy(&body),
        })),
    )
}

async fn forward_redirect() -> impl IntoResponse {
    let mut headers = HeaderMap::new();
    headers.insert("location", HeaderValue::from_static("/forward/echo"));
    (StatusCode::FOUND, headers, "redirecting")
}

async fn forward_slow() -> impl IntoResponse {
    tokio::time::sleep(Duration::from_millis(300)).await;
    (StatusCode::OK, "too slow")
}

async fn forward_raw_error() -> impl IntoResponse {
    (StatusCode::IM_A_TEAPOT, "plain non-json teapot body")
}

async fn start_server() -> (Client, Shared) {
    let state = Shared::default();
    let app = Router::new()
        .route("/accounts", get(accounts_list))
        .route(
            "/accounts/{acc}/workers/subdomain",
            get(subdomain_get).put(subdomain_put),
        )
        .route(
            "/accounts/{acc}/tokens/permission_groups",
            get(permission_groups),
        )
        .route("/accounts/{acc}/tokens", post(create_token))
        .route("/accounts/{acc}/tokens/{id}", delete(delete_token))
        .route(
            "/accounts/{acc}/r2/buckets",
            get(r2_buckets_list).post(r2_buckets_create),
        )
        .route(
            "/accounts/{acc}/r2/temp-access-credentials",
            post(r2_temp_creds),
        )
        .route(
            "/accounts/{acc}/containers/registries/registry.cloudflare.com/credentials",
            post(registry_creds),
        )
        .route(
            "/accounts/{acc}/containers/applications",
            get(container_apps_list),
        )
        .route("/forward/echo", any(forward_echo))
        .route("/forward/echo/{*tail}", any(forward_echo))
        .route("/client/v4/forward/echo", any(forward_echo))
        .route("/forward/redirect", get(forward_redirect))
        .route("/forward/slow", get(forward_slow))
        .route("/forward/raw-error", get(forward_raw_error))
        .route(
            "/{*rest}",
            get(list_resource_endpoint).delete(delete_fallback),
        )
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (Client::with_endpoint(&base, "dyson-cloudflare-test"), state)
}

fn token() -> Token {
    Token::new(TOKEN).unwrap()
}

#[tokio::test]
async fn accounts_paging_and_workers_subdomain_lifecycle() {
    let (client, state) = start_server().await;
    let t = token();

    let accounts = client.accounts(&t).await.unwrap();
    assert_eq!(accounts.len(), 2);
    assert_eq!(accounts[0].id, "acc-1");
    assert_eq!(accounts[1].name, "Beta");

    // 404 -> None.
    assert_eq!(client.workers_subdomain(&t, ACCOUNT).await.unwrap(), None);

    // Cloudflare "not yet registered" codes 10007 and 10063 -> None.
    for code in [10007, 10063] {
        state.lock().unwrap().subdomain_error_code = Some(code);
        assert_eq!(client.workers_subdomain(&t, ACCOUNT).await.unwrap(), None);
    }

    // Other API error codes propagate.
    state.lock().unwrap().subdomain_error_code = Some(99999);
    assert!(matches!(
        client.workers_subdomain(&t, ACCOUNT).await,
        Err(Error::Api { status: 400, .. })
    ));

    // Claiming normalizes to lowercase and makes GET return Some.
    let claimed = client
        .claim_workers_subdomain(&t, ACCOUNT, " My-Swarm ")
        .await
        .unwrap();
    assert_eq!(claimed, "my-swarm");
    assert_eq!(
        client
            .workers_subdomain(&t, ACCOUNT)
            .await
            .unwrap()
            .as_deref(),
        Some("my-swarm")
    );

    // Invalid subdomain names are refused before asking Cloudflare.
    for bad in ["", "-bad", "bad-", "has.dot", "../evil"] {
        assert!(matches!(
            client.claim_workers_subdomain(&t, ACCOUNT, bad).await,
            Err(Error::Invalid(_))
        ));
    }
}

#[tokio::test]
async fn account_tokens_permission_groups_create_delete_and_redaction() {
    let (client, state) = start_server().await;
    let t = token();

    let groups = client.permission_groups(&t, ACCOUNT).await.unwrap();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].name, "Workers Scripts Write");
    assert_eq!(groups[1].scopes, ["com.cloudflare.api.account.zone"]);

    let policies =
        json!([{"effect": "allow", "permission_groups": [{"id": "pg-1"}], "resources": {}}]);
    let created = client
        .create_account_token(
            &t,
            ACCOUNT,
            "agent-ephemeral",
            &policies,
            Some("2027-01-01T00:00:00Z"),
        )
        .await
        .unwrap();
    assert_eq!(created.id, "tok-new-1");
    assert_eq!(
        created.value.expose(),
        "super-secret-minted-token-value-9999"
    );

    // Debug must NEVER contain the token value or even its last four chars.
    let dbg = format!("{created:?}");
    assert!(dbg.contains("tok-new-1"), "{dbg}");
    assert!(!dbg.contains("super-secret"), "{dbg}");
    assert!(!dbg.contains("9999"), "{dbg}");

    let sent = state.lock().unwrap().last_request_body.clone().unwrap();
    assert_eq!(sent["name"], "agent-ephemeral");
    assert_eq!(sent["expires_on"], "2027-01-01T00:00:00Z");

    // Validation failures before network.
    assert!(matches!(
        client
            .create_account_token(&t, ACCOUNT, "   ", &policies, None)
            .await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        client
            .create_account_token(&t, ACCOUNT, "ok", &json!({}), None)
            .await,
        Err(Error::Invalid(_))
    ));

    client
        .delete_account_token(&t, ACCOUNT, &created.id)
        .await
        .unwrap();
    assert_eq!(
        state.lock().unwrap().deleted_paths,
        [format!("/accounts/{ACCOUNT}/tokens/tok-new-1")]
    );
}

#[tokio::test]
async fn r2_buckets_jurisdiction_and_temp_credentials() {
    let (client, state) = start_server().await;
    let t = token();

    let buckets = client
        .list_r2_buckets(&t, ACCOUNT, Some("eu"))
        .await
        .unwrap();
    assert_eq!(
        buckets.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(),
        ["bucket-a", "bucket-b"]
    );
    assert_eq!(buckets[0].jurisdiction.as_deref(), Some("eu"));
    assert_eq!(
        state.lock().unwrap().r2_jurisdictions_seen,
        [Some("eu".to_owned()), Some("eu".to_owned())]
    );

    let made = client
        .create_r2_bucket(&t, ACCOUNT, "bucket-c", Some("weur"), Some("eu"))
        .await
        .unwrap();
    assert_eq!(made.name, "bucket-c");
    assert_eq!(made.location.as_deref(), Some("weur"));
    assert_eq!(made.jurisdiction.as_deref(), Some("eu"));

    client
        .delete_r2_bucket(&t, ACCOUNT, "bucket-c", Some("eu"))
        .await
        .unwrap();
    assert!(
        state
            .lock()
            .unwrap()
            .deleted_paths
            .contains(&format!("/accounts/{ACCOUNT}/r2/buckets/bucket-c"))
    );

    // Invalid jurisdiction rejected before hitting Cloudflare.
    assert!(matches!(
        client
            .list_r2_buckets(&t, ACCOUNT, Some("eu\r\nX-Inject: 1"))
            .await,
        Err(Error::Invalid(_))
    ));

    let req = TempR2Request {
        bucket: "bucket-a".into(),
        parent_access_key_id: "parent-ak-1".into(),
        permission: "object-read-write".into(),
        prefixes: vec!["tenant-1/".into()],
        ttl_seconds: 900,
    };
    let creds = client
        .mint_r2_temp_credentials(&t, ACCOUNT, &req)
        .await
        .unwrap();
    assert_eq!(creds.access_key_id, "AKIA_TEMP_1234");
    assert_eq!(
        creds.secret_access_key.expose(),
        "r2-top-secret-access-key-xyz"
    );
    assert_eq!(
        creds.session_token.expose(),
        "r2-top-secret-session-token-abc"
    );

    let sent = state.lock().unwrap().last_request_body.clone().unwrap();
    assert_eq!(sent["bucket"], "bucket-a");
    assert_eq!(sent["parentAccessKeyId"], "parent-ak-1");
    assert_eq!(sent["permission"], "object-read-write");
    assert_eq!(sent["prefixes"], json!(["tenant-1/"]));
    assert_eq!(sent["ttlSeconds"], 900);

    // Empty prefixes is omitted from the request payload.
    let req_no_prefix = TempR2Request {
        prefixes: vec![],
        ..req
    };
    client
        .mint_r2_temp_credentials_in(&t, ACCOUNT, &req_no_prefix, Some("eu"))
        .await
        .unwrap();
    let sent = state.lock().unwrap().last_request_body.clone().unwrap();
    assert!(sent.get("prefixes").is_none(), "{sent}");

    // Redacted Debug on both the struct and individual secret fields.
    let dbg = format!("{creds:?}");
    assert!(dbg.contains("AKIA_TEMP_1234"), "{dbg}");
    assert!(!dbg.contains("r2-top-secret-access-key"), "{dbg}");
    assert!(!dbg.contains("r2-top-secret-session-token"), "{dbg}");
    assert_eq!(format!("{:?}", creds.secret_access_key), "[REDACTED]");
    assert_eq!(format!("{:?}", creds.session_token), "[REDACTED]");
}

#[tokio::test]
async fn containers_registry_credentials_and_applications() {
    let (client, state) = start_server().await;
    let t = token();

    let creds = client
        .mint_registry_credentials(&t, ACCOUNT, 15, true, true)
        .await
        .unwrap();
    assert_eq!(creds.username, "v1");
    assert_eq!(creds.password.expose(), "eyJ.registry-super-secret-jwt.sig");

    let sent = state.lock().unwrap().last_request_body.clone().unwrap();
    assert_eq!(sent["expiration_minutes"], 15);
    assert_eq!(sent["permissions"], json!(["pull", "push"]));

    // Redacted Debug.
    let dbg = format!("{creds:?}");
    assert!(dbg.contains("v1"), "{dbg}");
    assert!(!dbg.contains("registry-super-secret"), "{dbg}");
    assert_eq!(format!("{:?}", creds.password), "[REDACTED]");

    // Invalid arguments refused locally.
    assert!(matches!(
        client
            .mint_registry_credentials(&t, ACCOUNT, 0, true, false)
            .await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        client
            .mint_registry_credentials(&t, ACCOUNT, 10, false, false)
            .await,
        Err(Error::Invalid(_))
    ));

    // Paged container application list via next_page_token.
    let apps = client.container_applications(&t, ACCOUNT).await.unwrap();
    assert_eq!(apps.len(), 2);
    assert_eq!(apps[0].id, "app-1");
    assert_eq!(apps[0].instances, Some(2));
    assert_eq!(apps[1].name, "worker-box");

    client
        .delete_container_application(&t, ACCOUNT, "app-1")
        .await
        .unwrap();
    assert!(state.lock().unwrap().deleted_paths.contains(&format!(
        "/accounts/{ACCOUNT}/containers/applications/app-1"
    )));
}

#[test]
fn resource_kind_names_and_secret_debug_are_stable_and_redacted() {
    let expected = [
        (ResourceKind::Worker, "worker"),
        (ResourceKind::ContainerApp, "container_app"),
        (ResourceKind::Workflow, "workflow"),
        (ResourceKind::DurableObjectNs, "durable_object_ns"),
        (ResourceKind::PagesProject, "pages_project"),
        (ResourceKind::D1, "d1"),
        (ResourceKind::R2Bucket, "r2_bucket"),
        (ResourceKind::KvNamespace, "kv_namespace"),
        (ResourceKind::Queue, "queue"),
        (ResourceKind::Hyperdrive, "hyperdrive"),
        (ResourceKind::VectorizeIndex, "vectorize_index"),
        (ResourceKind::AiGateway, "ai_gateway"),
        (ResourceKind::Autorag, "autorag"),
        (ResourceKind::Pipeline, "pipeline"),
        (ResourceKind::SecretsStore, "secrets_store"),
        (ResourceKind::TurnstileWidget, "turnstile_widget"),
        (ResourceKind::DnsRecord, "dns_record"),
        (ResourceKind::WorkerDomain, "worker_domain"),
        (ResourceKind::WorkerRoute, "worker_route"),
        (ResourceKind::Tunnel, "tunnel"),
        (ResourceKind::Image, "image"),
        (ResourceKind::StreamVideo, "stream_video"),
    ];
    assert_eq!(ResourceKind::ALL.len(), expected.len());
    for (kind, name) in expected {
        assert_eq!(kind.as_str(), name);
        assert_eq!(ResourceKind::parse(name), Some(kind));
        assert_eq!(kind.to_string(), name);
        assert_eq!(name.parse::<ResourceKind>().unwrap(), kind);
        assert_eq!(serde_json::to_string(&kind).unwrap(), format!("\"{name}\""));
    }
    assert_eq!(ResourceKind::parse("unknown_thing"), None);

    let secret = Secret::new("top-secret-material");
    assert_eq!(secret.expose(), "top-secret-material");
    assert_eq!(&*secret, "top-secret-material");
    assert_eq!(format!("{secret:?}"), "[REDACTED]");
    assert!(!format!("{secret:?}").contains("top-secret"));
}

#[tokio::test]
async fn list_and_delete_cover_every_resource_kind_and_404_as_gone() {
    let (client, state) = start_server().await;
    let t = token();

    // Expected first listed resource and expected DELETE path for each kind.
    let cases: Vec<(ResourceKind, Option<&str>, RemoteResource, Option<String>)> = vec![
        (
            ResourceKind::Worker,
            None,
            RemoteResource {
                kind: ResourceKind::Worker,
                id: "my-worker".into(),
                name: "my-worker".into(),
                zone_id: None,
            },
            Some(format!("/accounts/{ACCOUNT}/workers/scripts/my-worker")),
        ),
        (
            ResourceKind::ContainerApp,
            None,
            RemoteResource {
                kind: ResourceKind::ContainerApp,
                id: "app-1".into(),
                name: "api-box".into(),
                zone_id: None,
            },
            Some(format!("/accounts/{ACCOUNT}/containers/applications/app-1")),
        ),
        (
            ResourceKind::Workflow,
            None,
            RemoteResource {
                kind: ResourceKind::Workflow,
                id: "wf-one".into(),
                name: "wf-one".into(),
                zone_id: None,
            },
            Some(format!("/accounts/{ACCOUNT}/workflows/wf-one")),
        ),
        (
            ResourceKind::DurableObjectNs,
            None,
            RemoteResource {
                kind: ResourceKind::DurableObjectNs,
                id: "do-ns-1".into(),
                name: "chat-room".into(),
                zone_id: None,
            },
            None,
        ),
        (
            ResourceKind::PagesProject,
            None,
            RemoteResource {
                kind: ResourceKind::PagesProject,
                id: "docs-site".into(),
                name: "docs-site".into(),
                zone_id: None,
            },
            Some(format!("/accounts/{ACCOUNT}/pages/projects/docs-site")),
        ),
        (
            ResourceKind::D1,
            None,
            RemoteResource {
                kind: ResourceKind::D1,
                id: "d1-uuid-1".into(),
                name: "app-db".into(),
                zone_id: None,
            },
            Some(format!("/accounts/{ACCOUNT}/d1/database/d1-uuid-1")),
        ),
        (
            ResourceKind::R2Bucket,
            None,
            RemoteResource {
                kind: ResourceKind::R2Bucket,
                id: "bucket-a".into(),
                name: "bucket-a".into(),
                zone_id: None,
            },
            Some(format!("/accounts/{ACCOUNT}/r2/buckets/bucket-a")),
        ),
        (
            ResourceKind::KvNamespace,
            None,
            RemoteResource {
                kind: ResourceKind::KvNamespace,
                id: "kv-1".into(),
                name: "sessions".into(),
                zone_id: None,
            },
            Some(format!("/accounts/{ACCOUNT}/storage/kv/namespaces/kv-1")),
        ),
        (
            ResourceKind::Queue,
            None,
            RemoteResource {
                kind: ResourceKind::Queue,
                id: "q-1".into(),
                name: "jobs".into(),
                zone_id: None,
            },
            Some(format!("/accounts/{ACCOUNT}/queues/q-1")),
        ),
        (
            ResourceKind::Hyperdrive,
            None,
            RemoteResource {
                kind: ResourceKind::Hyperdrive,
                id: "hd-1".into(),
                name: "pg-pool".into(),
                zone_id: None,
            },
            Some(format!("/accounts/{ACCOUNT}/hyperdrive/configs/hd-1")),
        ),
        (
            ResourceKind::VectorizeIndex,
            None,
            RemoteResource {
                kind: ResourceKind::VectorizeIndex,
                id: "docs-embeddings".into(),
                name: "docs-embeddings".into(),
                zone_id: None,
            },
            Some(format!(
                "/accounts/{ACCOUNT}/vectorize/v2/indexes/docs-embeddings"
            )),
        ),
        (
            ResourceKind::AiGateway,
            None,
            RemoteResource {
                kind: ResourceKind::AiGateway,
                id: "main-gateway".into(),
                name: "main-gateway".into(),
                zone_id: None,
            },
            Some(format!(
                "/accounts/{ACCOUNT}/ai-gateway/gateways/main-gateway"
            )),
        ),
        (
            ResourceKind::Autorag,
            None,
            RemoteResource {
                kind: ResourceKind::Autorag,
                id: "kb-rag".into(),
                name: "kb-rag".into(),
                zone_id: None,
            },
            Some(format!("/accounts/{ACCOUNT}/ai-search/instances/kb-rag")),
        ),
        (
            ResourceKind::Pipeline,
            None,
            RemoteResource {
                kind: ResourceKind::Pipeline,
                id: "pipe-1".into(),
                name: "events-pipe".into(),
                zone_id: None,
            },
            Some(format!("/accounts/{ACCOUNT}/pipelines/v1/pipelines/pipe-1")),
        ),
        (
            ResourceKind::SecretsStore,
            None,
            RemoteResource {
                kind: ResourceKind::SecretsStore,
                id: "store-1".into(),
                name: "prod-secrets".into(),
                zone_id: None,
            },
            Some(format!("/accounts/{ACCOUNT}/secrets_store/stores/store-1")),
        ),
        (
            ResourceKind::TurnstileWidget,
            None,
            RemoteResource {
                kind: ResourceKind::TurnstileWidget,
                id: "0x4AAAAAAA_widget".into(),
                name: "login-widget".into(),
                zone_id: None,
            },
            Some(format!(
                "/accounts/{ACCOUNT}/challenges/widgets/0x4AAAAAAA_widget"
            )),
        ),
        (
            ResourceKind::DnsRecord,
            Some(ZONE),
            RemoteResource {
                kind: ResourceKind::DnsRecord,
                id: "dns-1".into(),
                name: "api.example.com".into(),
                zone_id: Some(ZONE.into()),
            },
            Some(format!("/zones/{ZONE}/dns_records/dns-1")),
        ),
        (
            ResourceKind::WorkerDomain,
            Some(ZONE),
            RemoteResource {
                kind: ResourceKind::WorkerDomain,
                id: "wd-1".into(),
                name: "app.example.com".into(),
                zone_id: Some(ZONE.into()),
            },
            Some(format!("/accounts/{ACCOUNT}/workers/domains/wd-1")),
        ),
        (
            ResourceKind::WorkerRoute,
            Some(ZONE),
            RemoteResource {
                kind: ResourceKind::WorkerRoute,
                id: "wr-1".into(),
                name: "example.com/api/*".into(),
                zone_id: Some(ZONE.into()),
            },
            Some(format!("/zones/{ZONE}/workers/routes/wr-1")),
        ),
        (
            ResourceKind::Tunnel,
            None,
            RemoteResource {
                kind: ResourceKind::Tunnel,
                id: "tun-1".into(),
                name: "home-tunnel".into(),
                zone_id: None,
            },
            Some(format!("/accounts/{ACCOUNT}/cfd_tunnel/tun-1")),
        ),
        (
            ResourceKind::Image,
            None,
            RemoteResource {
                kind: ResourceKind::Image,
                id: "img-1".into(),
                name: "logo.png".into(),
                zone_id: None,
            },
            Some(format!("/accounts/{ACCOUNT}/images/v1/img-1")),
        ),
        (
            ResourceKind::StreamVideo,
            None,
            RemoteResource {
                kind: ResourceKind::StreamVideo,
                id: "vid-1".into(),
                name: "demo.mp4".into(),
                zone_id: None,
            },
            Some(format!("/accounts/{ACCOUNT}/stream/vid-1")),
        ),
    ];

    assert_eq!(cases.len(), ResourceKind::ALL.len());

    // Multi-page checks on workflows (page/total_pages) and images (continuation_token).
    let wfs = client
        .list_resources(&t, ACCOUNT, ResourceKind::Workflow, None)
        .await
        .unwrap();
    assert_eq!(
        wfs.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ["wf-one", "wf-two"]
    );
    let imgs = client
        .list_resources(&t, ACCOUNT, ResourceKind::Image, None)
        .await
        .unwrap();
    assert_eq!(
        imgs.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ["img-1", "img-2"]
    );

    // Paging is bounded (stops at 20 pages even when server claims 100).
    let bounded = client
        .list_resources(&t, "acc_many", ResourceKind::D1, None)
        .await
        .unwrap();
    assert_eq!(bounded.len(), 20);

    for (kind, zone, expected_first, expected_delete_path) in cases {
        let items = client
            .list_resources(&t, ACCOUNT, kind, zone)
            .await
            .unwrap_or_else(|e| panic!("list {kind}: {e}"));
        assert_eq!(items[0], expected_first, "list mismatch for {kind}");

        match expected_delete_path {
            None => {
                assert!(matches!(
                    client
                        .delete_resource(&t, ACCOUNT, kind, &expected_first.id, zone)
                        .await,
                    Err(Error::Invalid(_))
                ));
            }
            Some(path) => {
                let res = client
                    .delete_resource(&t, ACCOUNT, kind, &expected_first.id, zone)
                    .await
                    .unwrap_or_else(|e| panic!("delete {kind}: {e}"));
                assert_eq!(res, Deleted::Deleted, "delete {kind}");
                assert!(
                    state.lock().unwrap().deleted_paths.contains(&path),
                    "expected delete path {path} for {kind}"
                );

                // Remote 404 counts as AlreadyGone.
                state.lock().unwrap().gone_paths.insert(path);
                let gone = client
                    .delete_resource(&t, ACCOUNT, kind, &expected_first.id, zone)
                    .await
                    .unwrap();
                assert_eq!(gone, Deleted::AlreadyGone, "404-as-gone for {kind}");
            }
        }
    }

    // Zone-scoped kinds reject missing zone.
    for kind in [ResourceKind::DnsRecord, ResourceKind::WorkerRoute] {
        assert!(matches!(
            client.list_resources(&t, ACCOUNT, kind, None).await,
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            client
                .delete_resource(&t, ACCOUNT, kind, "id-1", None)
                .await,
            Err(Error::Invalid(_))
        ));
    }

    // Non-404 errors on delete (e.g. 403) propagate instead of counting as AlreadyGone.
    let wrong = Token::new("cf-wrong-token-9999").unwrap();
    assert!(matches!(
        client
            .delete_resource(&wrong, ACCOUNT, ResourceKind::Worker, "my-worker", None)
            .await,
        Err(Error::Api { status: 403, .. })
    ));
}

#[tokio::test]
async fn probe_classifies_200_404_401_403_429_5xx_and_network_errors() {
    let (client, state) = start_server().await;
    let t = token();

    // All 21 capabilities reachable when server answers 200.
    let all = client.probe_capabilities(&t, ACCOUNT).await.unwrap();
    let expected_all: BTreeSet<&str> = ALL_CAPABILITIES.iter().copied().collect();
    assert_eq!(all, expected_all);
    assert_eq!(all.len(), 21);

    // Override specific endpoints to exercise every status class.
    {
        let mut s = state.lock().unwrap();
        // Clean 404 -> still reachable (e.g., product not yet initialized).
        s.probe_overrides.insert(
            format!("/accounts/{ACCOUNT}/r2/buckets"),
            (
                StatusCode::NOT_FOUND,
                json!({"success": false, "errors": [{"code": 10006, "message": "not enabled"}]}),
            ),
        );
        // 401 -> absent.
        s.probe_overrides.insert(
            format!("/accounts/{ACCOUNT}/d1/database"),
            (
                StatusCode::UNAUTHORIZED,
                json!({"success": false, "errors": [{"code": 10000, "message": "unauthorized"}]}),
            ),
        );
        // 403 -> absent.
        s.probe_overrides.insert(
            format!("/accounts/{ACCOUNT}/queues"),
            (
                StatusCode::FORBIDDEN,
                json!({"success": false, "errors": [{"code": 9109, "message": "forbidden"}]}),
            ),
        );
        // 429 -> absent, does not fail the call.
        s.probe_overrides.insert(
            format!("/accounts/{ACCOUNT}/hyperdrive/configs"),
            (
                StatusCode::TOO_MANY_REQUESTS,
                json!({"success": false, "errors": [{"code": 971, "message": "rate limited"}]}),
            ),
        );
        // 503 -> absent, does not fail the call.
        s.probe_overrides.insert(
            format!("/accounts/{ACCOUNT}/pipelines/v1/pipelines"),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                json!({"success": false, "errors": []}),
            ),
        );
        // 200 with success: false -> absent.
        s.probe_overrides.insert(
            format!("/accounts/{ACCOUNT}/ai/models/search"),
            (
                StatusCode::OK,
                json!({"success": false, "errors": [{"code": 10000, "message": "auth"}]}),
            ),
        );
        // Media: Images 403 but Stream 200 -> media still present!
        s.probe_overrides.insert(
            format!("/accounts/{ACCOUNT}/images/v2"),
            (
                StatusCode::FORBIDDEN,
                json!({"success": false, "errors": []}),
            ),
        );
    }

    let partial = client.probe_capabilities(&t, ACCOUNT).await.unwrap();
    assert!(partial.contains("r2"), "404 should count as reachable");
    assert!(partial.contains("media"), "stream alone should grant media");
    assert!(partial.contains("browser_rendering"));
    assert!(partial.contains("durable_objects"));
    assert!(partial.contains("workflows"));
    assert!(!partial.contains("d1"), "401 should be absent");
    assert!(!partial.contains("queues"), "403 should be absent");
    assert!(!partial.contains("hyperdrive"), "429 should be absent");
    assert!(!partial.contains("pipelines"), "503 should be absent");
    assert!(!partial.contains("ai"), "quiet failure should be absent");

    // Both Images and Stream 403 -> media absent.
    state.lock().unwrap().probe_overrides.insert(
        format!("/accounts/{ACCOUNT}/stream"),
        (
            StatusCode::FORBIDDEN,
            json!({"success": false, "errors": []}),
        ),
    );
    let no_media = client.probe_capabilities(&t, ACCOUNT).await.unwrap();
    assert!(!no_media.contains("media"));

    // Network failure never fails the whole probe call: returns empty set.
    let dead = Client::with_endpoint("http://127.0.0.1:1", "dyson-cloudflare-test");
    let empty = dead.probe_capabilities(&t, ACCOUNT).await.unwrap();
    assert!(empty.is_empty());

    // Invalid account id fails before probing.
    assert!(matches!(
        client.probe_capabilities(&t, "../bad").await,
        Err(Error::Invalid(_))
    ));
}

#[tokio::test]
async fn forward_validates_paths_replaces_auth_and_returns_raw_response() {
    let (client, _) = start_server().await;
    let t = token();

    // Every disallowed path form must be refused before any network I/O.
    for bad in [
        "",
        "forward/echo",
        "https://evil.example/forward/echo",
        "//evil.example/forward/echo",
        "/https://evil.example/x",
        "/accounts/../user",
        "/accounts/..",
        "/accounts/%2e%2e/user",
        "/accounts/.%2E/user",
        "/accounts/%2e./user",
        "/accounts\\user",
        "/forward/echo#frag",
        "/forward/echo?a=1#frag",
        "/forward/echo space",
        "/forward/echo\r\nX-Inject: 1",
    ] {
        let err = client
            .forward(
                &t,
                dyson_cloudflare::reqwest::Method::GET,
                bad,
                dyson_cloudflare::reqwest::header::HeaderMap::new(),
                dyson_cloudflare::reqwest::Body::default(),
                Duration::from_secs(5),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Invalid(_)), "{bad} -> {err:?}");
    }

    // Caller-supplied Authorization is stripped and replaced with ONLY the given token.
    let mut headers = dyson_cloudflare::reqwest::header::HeaderMap::new();
    headers.insert(
        dyson_cloudflare::reqwest::header::AUTHORIZATION,
        HeaderValue::from_static("Bearer stolen-other-token"),
    );
    headers.insert("x-custom-proxy", HeaderValue::from_static("preserved"));
    let resp = client
        .forward(
            &t,
            dyson_cloudflare::reqwest::Method::POST,
            "/forward/echo?a=1&b=two",
            headers,
            dyson_cloudflare::reqwest::Body::from("hello-raw-body"),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["method"], "POST");
    assert_eq!(body["path_and_query"], "/forward/echo?a=1&b=two");
    assert_eq!(body["auths"], json!([format!("Bearer {TOKEN}")]));
    assert_eq!(body["custom"], "preserved");
    assert_eq!(body["body"], "hello-raw-body");

    // Redirects are NOT followed.
    let redir = client
        .forward(
            &t,
            dyson_cloudflare::reqwest::Method::GET,
            "/forward/redirect",
            dyson_cloudflare::reqwest::header::HeaderMap::new(),
            dyson_cloudflare::reqwest::Body::default(),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert_eq!(redir.status(), StatusCode::FOUND);

    // Non-JSON error bodies are returned untouched without parsing.
    let raw = client
        .forward(
            &t,
            dyson_cloudflare::reqwest::Method::GET,
            "/forward/raw-error",
            dyson_cloudflare::reqwest::header::HeaderMap::new(),
            dyson_cloudflare::reqwest::Body::default(),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert_eq!(raw.status(), StatusCode::IM_A_TEAPOT);
    assert_eq!(raw.text().await.unwrap(), "plain non-json teapot body");

    // Legitimate colons and non-segment dots in paths are allowed, and an
    // endpoint with a base path (like `/client/v4`) is joined cleanly.
    let ok_colon = client
        .forward(
            &t,
            dyson_cloudflare::reqwest::Method::GET,
            "/forward/echo/user:123/a..b",
            dyson_cloudflare::reqwest::header::HeaderMap::new(),
            dyson_cloudflare::reqwest::Body::default(),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert_eq!(ok_colon.status(), StatusCode::ACCEPTED);
    let body: Value = ok_colon.json().await.unwrap();
    assert_eq!(body["path_and_query"], "/forward/echo/user:123/a..b");

    let prefixed = Client::with_endpoint(
        &format!("{}/client/v4", client.endpoint()),
        "dyson-cloudflare-test",
    );
    let resp = prefixed
        .forward(
            &t,
            dyson_cloudflare::reqwest::Method::GET,
            "/forward/echo?k=v",
            dyson_cloudflare::reqwest::header::HeaderMap::new(),
            dyson_cloudflare::reqwest::Body::default(),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["path_and_query"], "/client/v4/forward/echo?k=v");

    // Caller timeout is respected and the error never leaks the URL/query.
    let err = client
        .forward(
            &t,
            dyson_cloudflare::reqwest::Method::GET,
            "/forward/slow?secret=never-leak-this",
            dyson_cloudflare::reqwest::header::HeaderMap::new(),
            dyson_cloudflare::reqwest::Body::default(),
            Duration::from_millis(40),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Unreachable(_)), "{err:?}");
    let msg = err.to_string();
    assert!(!msg.contains("never-leak-this"), "{msg}");
    assert!(!msg.contains("127.0.0.1"), "{msg}");
}
