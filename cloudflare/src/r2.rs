//! R2 buckets and scoped temporary S3 credentials.

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Client, Error, Result, Secret, Token, path_part};

/// Header selecting a non-default R2 jurisdiction (`eu`, `us`, `fedramp`, …).
pub const JURISDICTION_HEADER: &str = "cf-r2-jurisdiction";

const BUCKETS_PER_PAGE: u32 = 100;
const MAX_BUCKET_PAGES: u32 = 20;

/// An R2 bucket returned by Cloudflare.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct R2Bucket {
    pub name: String,
    #[serde(default)]
    pub creation_date: Option<String>,
    #[serde(default)]
    pub location: Option<String>,
    #[serde(default)]
    pub jurisdiction: Option<String>,
    #[serde(default)]
    pub storage_class: Option<String>,
}

/// Request to mint temporary S3 credentials for an R2 bucket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TempR2Request {
    pub bucket: String,
    pub parent_access_key_id: String,
    /// e.g. `object-read-write`, `object-read-only`, `admin-read-write`, `admin-read-only`.
    pub permission: String,
    #[serde(default)]
    pub prefixes: Vec<String>,
    pub ttl_seconds: u64,
}

/// Scoped temporary S3 credentials for R2. Secrets are wiped on drop and
/// redacted in `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct TempR2Credentials {
    pub access_key_id: String,
    pub secret_access_key: Secret,
    pub session_token: Secret,
}

impl std::fmt::Debug for TempR2Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TempR2Credentials")
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &"[REDACTED]")
            .field("session_token", &"[REDACTED]")
            .finish()
    }
}

fn jurisdiction_headers(jurisdiction: Option<&str>) -> Result<Vec<(&'static str, &str)>> {
    match jurisdiction {
        Some(value) => Ok(vec![(
            JURISDICTION_HEADER,
            path_part("jurisdiction", value)?,
        )]),
        None => Ok(Vec::new()),
    }
}

fn parse_bucket(row: &Value) -> Option<R2Bucket> {
    Some(R2Bucket {
        name: row["name"].as_str()?.to_owned(),
        creation_date: row["creation_date"].as_str().map(str::to_owned),
        location: row["location"].as_str().map(str::to_owned),
        jurisdiction: row["jurisdiction"].as_str().map(str::to_owned),
        storage_class: row["storage_class"].as_str().map(str::to_owned),
    })
}

impl Client {
    /// List R2 buckets in the account (or in `jurisdiction` when given).
    pub async fn list_r2_buckets(
        &self,
        token: &Token,
        account_id: &str,
        jurisdiction: Option<&str>,
    ) -> Result<Vec<R2Bucket>> {
        let account_id = path_part("account", account_id)?;
        let headers = jurisdiction_headers(jurisdiction)?;
        let path = format!("/accounts/{account_id}/r2/buckets");
        let mut buckets = Vec::new();
        let mut cursor: Option<String> = None;

        for _ in 0..MAX_BUCKET_PAGES {
            let mut query = vec![("per_page", BUCKETS_PER_PAGE.to_string())];
            if let Some(ref c) = cursor {
                query.push(("cursor", c.clone()));
            }
            let body = self
                .call_with_headers(token, Method::GET, &path, &query, &headers, None)
                .await?;
            let rows = body["result"]["buckets"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            for row in &rows {
                if let Some(bucket) = parse_bucket(row) {
                    buckets.push(bucket);
                }
            }
            let next = body["result_info"]["cursor"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if rows.is_empty() || next.is_none() || next == cursor {
                break;
            }
            cursor = next;
        }
        Ok(buckets)
    }

    /// Create an R2 bucket, optionally pinning `location_hint` and
    /// `jurisdiction`.
    pub async fn create_r2_bucket(
        &self,
        token: &Token,
        account_id: &str,
        name: &str,
        location_hint: Option<&str>,
        jurisdiction: Option<&str>,
    ) -> Result<R2Bucket> {
        let account_id = path_part("account", account_id)?;
        let name = path_part("bucket", name)?;
        let headers = jurisdiction_headers(jurisdiction)?;
        let mut payload = json!({ "name": name });
        if let Some(hint) = location_hint {
            payload["locationHint"] = json!(hint);
        }
        let body = self
            .call_with_headers(
                token,
                Method::POST,
                &format!("/accounts/{account_id}/r2/buckets"),
                &[],
                &headers,
                Some(&payload),
            )
            .await?;
        Ok(parse_bucket(&body["result"]).unwrap_or(R2Bucket {
            name: name.to_owned(),
            creation_date: None,
            location: location_hint.map(str::to_owned),
            jurisdiction: jurisdiction.map(str::to_owned),
            storage_class: None,
        }))
    }

    /// Delete an R2 bucket (it must be empty).
    pub async fn delete_r2_bucket(
        &self,
        token: &Token,
        account_id: &str,
        name: &str,
        jurisdiction: Option<&str>,
    ) -> Result<()> {
        let account_id = path_part("account", account_id)?;
        let name = path_part("bucket", name)?;
        let headers = jurisdiction_headers(jurisdiction)?;
        self.call_with_headers(
            token,
            Method::DELETE,
            &format!("/accounts/{account_id}/r2/buckets/{name}"),
            &[],
            &headers,
            None,
        )
        .await
        .map(|_| ())
    }

    /// Mint temporary S3 credentials scoped to one R2 bucket (and optional
    /// prefixes) in the default jurisdiction.
    pub async fn mint_r2_temp_credentials(
        &self,
        token: &Token,
        account_id: &str,
        request: &TempR2Request,
    ) -> Result<TempR2Credentials> {
        self.mint_r2_temp_credentials_in(token, account_id, request, None)
            .await
    }

    /// Like [`Client::mint_r2_temp_credentials`], with an optional
    /// `cf-r2-jurisdiction` header for jurisdictional buckets.
    pub async fn mint_r2_temp_credentials_in(
        &self,
        token: &Token,
        account_id: &str,
        request: &TempR2Request,
        jurisdiction: Option<&str>,
    ) -> Result<TempR2Credentials> {
        let account_id = path_part("account", account_id)?;
        let bucket = path_part("bucket", &request.bucket)?;
        if request.parent_access_key_id.trim().is_empty() {
            return Err(Error::Invalid("parent_access_key_id is required".into()));
        }
        if request.permission.trim().is_empty() {
            return Err(Error::Invalid("permission is required".into()));
        }
        if request.ttl_seconds == 0 {
            return Err(Error::Invalid("ttl_seconds must be at least 1".into()));
        }
        let headers = jurisdiction_headers(jurisdiction)?;
        let mut payload = json!({
            "bucket": bucket,
            "parentAccessKeyId": request.parent_access_key_id,
            "permission": request.permission,
            "ttlSeconds": request.ttl_seconds,
        });
        if !request.prefixes.is_empty() {
            payload["prefixes"] = json!(request.prefixes);
        }
        let body = self
            .call_with_headers(
                token,
                Method::POST,
                &format!("/accounts/{account_id}/r2/temp-access-credentials"),
                &[],
                &headers,
                Some(&payload),
            )
            .await?;
        let access_key_id = body["result"]["accessKeyId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::Malformed("temporary R2 accessKeyId missing".into()))?
            .to_owned();
        let secret_access_key = body["result"]["secretAccessKey"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::Malformed("temporary R2 secretAccessKey missing".into()))?;
        let session_token = body["result"]["sessionToken"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::Malformed("temporary R2 sessionToken missing".into()))?;
        Ok(TempR2Credentials {
            access_key_id,
            secret_access_key: Secret::new(secret_access_key),
            session_token: Secret::new(session_token),
        })
    }
}
