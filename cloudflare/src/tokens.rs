//! Account-owned API tokens and their permission groups.

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Client, Error, Result, Token, path_part};

const PERMISSION_GROUPS_PER_PAGE: u32 = 50;
const MAX_PERMISSION_GROUP_PAGES: u32 = 20;

/// One permission group selectable when creating an account-owned API token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionGroup {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub scopes: Vec<String>,
}

/// A newly created account-owned API token. `value` is wiped on drop and
/// never appears in `Debug`.
#[derive(Clone)]
pub struct CreatedToken {
    pub id: String,
    pub value: Token,
}

impl std::fmt::Debug for CreatedToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreatedToken")
            .field("id", &self.id)
            .field("value", &"[REDACTED]")
            .finish()
    }
}

impl Client {
    /// Permission groups available for account-owned API tokens.
    pub async fn permission_groups(
        &self,
        token: &Token,
        account_id: &str,
    ) -> Result<Vec<PermissionGroup>> {
        let account_id = path_part("account", account_id)?;
        let path = format!("/accounts/{account_id}/tokens/permission_groups");
        let mut groups = Vec::new();
        for page in 1..=MAX_PERMISSION_GROUP_PAGES {
            let body = self
                .get(
                    token,
                    &path,
                    &[
                        ("per_page", PERMISSION_GROUPS_PER_PAGE.to_string()),
                        ("page", page.to_string()),
                    ],
                )
                .await?;
            let rows = body["result"].as_array().cloned().unwrap_or_default();
            for row in &rows {
                if let (Some(id), Some(name)) = (row["id"].as_str(), row["name"].as_str()) {
                    let scopes = row["scopes"]
                        .as_array()
                        .map(|list| {
                            list.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_owned)
                                .collect()
                        })
                        .unwrap_or_default();
                    groups.push(PermissionGroup {
                        id: id.to_owned(),
                        name: name.to_owned(),
                        scopes,
                    });
                }
            }
            if !crate::client::has_more_pages(
                page,
                PERMISSION_GROUPS_PER_PAGE,
                rows.len(),
                &body["result_info"],
            ) {
                break;
            }
        }
        Ok(groups)
    }

    /// Create an account-owned API token with the given policies and optional
    /// RFC 3339 `expires_on` timestamp.
    pub async fn create_account_token(
        &self,
        token: &Token,
        account_id: &str,
        name: &str,
        policies: &Value,
        expires_on: Option<&str>,
    ) -> Result<CreatedToken> {
        let account_id = path_part("account", account_id)?;
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::Invalid("the token name is required".into()));
        }
        if !policies.is_array() {
            return Err(Error::Invalid("token policies must be a JSON array".into()));
        }
        let mut payload = json!({
            "name": name,
            "policies": policies,
        });
        if let Some(expires_on) = expires_on {
            payload["expires_on"] = json!(expires_on);
        }
        let body = self
            .call(
                token,
                Method::POST,
                &format!("/accounts/{account_id}/tokens"),
                &[],
                Some(&payload),
            )
            .await?;
        let id = body["result"]["id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::Malformed("created token id missing".into()))?
            .to_owned();
        let raw_value = body["result"]["value"]
            .as_str()
            .ok_or_else(|| Error::Malformed("created token value missing".into()))?;
        let value = Token::new(raw_value)
            .map_err(|_| Error::Malformed("created token value is not a valid token".into()))?;
        Ok(CreatedToken { id, value })
    }

    /// Delete (revoke) an account-owned API token.
    pub async fn delete_account_token(
        &self,
        token: &Token,
        account_id: &str,
        token_id: &str,
    ) -> Result<()> {
        let account_id = path_part("account", account_id)?;
        let token_id = path_part("token", token_id)?;
        self.call(
            token,
            Method::DELETE,
            &format!("/accounts/{account_id}/tokens/{token_id}"),
            &[],
            None,
        )
        .await
        .map(|_| ())
    }
}
