//! Cloudflare Containers: managed registry credentials and applications.

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{Client, Error, Result, Secret, Token, path_part};

/// Cloudflare's managed OCI image registry.
pub const CLOUDFLARE_REGISTRY: &str = "registry.cloudflare.com";

const APPLICATIONS_PER_PAGE: u32 = 100;
const MAX_APPLICATION_PAGES: u32 = 20;

/// Short-lived credentials for `registry.cloudflare.com`. `password` is wiped
/// on drop and redacted in `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct RegistryCredentials {
    pub username: String,
    pub password: Secret,
}

impl std::fmt::Debug for RegistryCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegistryCredentials")
            .field("username", &self.username)
            .field("password", &"[REDACTED]")
            .finish()
    }
}

/// A Cloudflare Container application.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerApplication {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub instances: Option<u64>,
    #[serde(default)]
    pub max_instances: Option<u64>,
    #[serde(default)]
    pub created_at: Option<String>,
}

impl Client {
    /// Mint short-lived push/pull credentials for `registry.cloudflare.com`.
    pub async fn mint_registry_credentials(
        &self,
        token: &Token,
        account_id: &str,
        expiration_minutes: u32,
        push: bool,
        pull: bool,
    ) -> Result<RegistryCredentials> {
        let account_id = path_part("account", account_id)?;
        if expiration_minutes == 0 {
            return Err(Error::Invalid(
                "expiration_minutes must be at least 1".into(),
            ));
        }
        let mut permissions = Vec::new();
        if pull {
            permissions.push("pull");
        }
        if push {
            permissions.push("push");
        }
        if permissions.is_empty() {
            return Err(Error::Invalid(
                "at least one of push or pull must be requested".into(),
            ));
        }
        let body = self
            .call(
                token,
                Method::POST,
                &format!(
                    "/accounts/{account_id}/containers/registries/{CLOUDFLARE_REGISTRY}/credentials"
                ),
                &[],
                Some(&json!({
                    "expiration_minutes": expiration_minutes,
                    "permissions": permissions,
                })),
            )
            .await?;
        let username = body["result"]["username"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::Malformed("registry username missing".into()))?
            .to_owned();
        let password = body["result"]["password"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::Malformed("registry password missing".into()))?;
        Ok(RegistryCredentials {
            username,
            password: Secret::new(password),
        })
    }

    /// List container applications in the account.
    pub async fn container_applications(
        &self,
        token: &Token,
        account_id: &str,
    ) -> Result<Vec<ContainerApplication>> {
        let account_id = path_part("account", account_id)?;
        let path = format!("/accounts/{account_id}/containers/applications");
        let mut apps = Vec::new();
        let mut page_token: Option<String> = None;

        for _ in 0..MAX_APPLICATION_PAGES {
            let mut query = vec![("per_page", APPLICATIONS_PER_PAGE.to_string())];
            if let Some(ref pt) = page_token {
                query.push(("page_token", pt.clone()));
            }
            let body = self.get(token, &path, &query).await?;
            let rows = body["result"].as_array().cloned().unwrap_or_default();
            for row in &rows {
                if let (Some(id), Some(name)) = (row["id"].as_str(), row["name"].as_str()) {
                    apps.push(ContainerApplication {
                        id: id.to_owned(),
                        name: name.to_owned(),
                        instances: row["instances"].as_u64(),
                        max_instances: row["max_instances"].as_u64(),
                        created_at: row["created_at"].as_str().map(str::to_owned),
                    });
                }
            }
            let next = body["result_info"]["next_page_token"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if rows.is_empty() || next.is_none() || next == page_token {
                break;
            }
            page_token = next;
        }
        Ok(apps)
    }

    /// Delete one container application by id.
    pub async fn delete_container_application(
        &self,
        token: &Token,
        account_id: &str,
        application_id: &str,
    ) -> Result<()> {
        let account_id = path_part("account", account_id)?;
        let application_id = path_part("application", application_id)?;
        self.call(
            token,
            Method::DELETE,
            &format!("/accounts/{account_id}/containers/applications/{application_id}"),
            &[],
            None,
        )
        .await
        .map(|_| ())
    }
}
