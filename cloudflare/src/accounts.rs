//! Accounts and account-level `workers.dev` subdomains.

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{Client, Error, Result, Token, path_part, valid_label};

const ACCOUNTS_PER_PAGE: u32 = 50;
const MAX_ACCOUNT_PAGES: u32 = 20;

/// Cloudflare error codes returned when an account has not yet registered a
/// `workers.dev` subdomain (`10007`: subdomain not found; `10063`: you need a
/// `workers.dev` subdomain in order to proceed).
const SUBDOMAIN_NOT_REGISTERED_CODES: &[i64] = &[10007, 10063];

/// A Cloudflare account reachable by a token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub name: String,
}

impl Client {
    /// Every account the token reaches, in Cloudflare's order (bounded at 20
    /// pages of 50).
    pub async fn accounts(&self, token: &Token) -> Result<Vec<Account>> {
        let mut accounts = Vec::new();
        for page in 1..=MAX_ACCOUNT_PAGES {
            let body = self
                .get(
                    token,
                    "/accounts",
                    &[
                        ("per_page", ACCOUNTS_PER_PAGE.to_string()),
                        ("page", page.to_string()),
                    ],
                )
                .await?;
            let rows = body["result"].as_array().cloned().unwrap_or_default();
            for row in &rows {
                if let (Some(id), Some(name)) = (row["id"].as_str(), row["name"].as_str()) {
                    accounts.push(Account {
                        id: id.to_owned(),
                        name: name.to_owned(),
                    });
                }
            }
            if !crate::client::has_more_pages(
                page,
                ACCOUNTS_PER_PAGE,
                rows.len(),
                &body["result_info"],
            ) {
                break;
            }
        }
        Ok(accounts)
    }

    /// The account's `workers.dev` subdomain, or `None` when none has been
    /// registered yet (HTTP 404 or Cloudflare's "not yet registered" error).
    pub async fn workers_subdomain(
        &self,
        token: &Token,
        account_id: &str,
    ) -> Result<Option<String>> {
        let account_id = path_part("account", account_id)?;
        match self
            .get(
                token,
                &format!("/accounts/{account_id}/workers/subdomain"),
                &[],
            )
            .await
        {
            Ok(body) => Ok(body["result"]["subdomain"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)),
            Err(Error::NotFound) => Ok(None),
            Err(Error::Api { ref codes, .. })
                if codes
                    .iter()
                    .any(|code| SUBDOMAIN_NOT_REGISTERED_CODES.contains(code)) =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// Claim or update the account's `workers.dev` subdomain.
    pub async fn claim_workers_subdomain(
        &self,
        token: &Token,
        account_id: &str,
        subdomain: &str,
    ) -> Result<String> {
        let account_id = path_part("account", account_id)?;
        let subdomain = subdomain.trim().to_ascii_lowercase();
        if !valid_label(&subdomain) {
            return Err(Error::Invalid(
                "the workers.dev subdomain must be a valid DNS label".into(),
            ));
        }
        let body = self
            .call(
                token,
                reqwest::Method::PUT,
                &format!("/accounts/{account_id}/workers/subdomain"),
                &[],
                Some(&json!({ "subdomain": subdomain })),
            )
            .await?;
        Ok(body["result"]["subdomain"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(&subdomain)
            .to_owned())
    }
}
