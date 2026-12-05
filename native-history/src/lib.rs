//! Read-only readers for the native histories Glitch's harnesses keep:
//! Strix's OpenAI Agents SDK `agent_messages` table in `agents.db` and
//! Mantis's Google ADK `events` table in `sessions.db`.
//!
//! Shared by the sidecar (which projects them into the `chats` mirror) and
//! the ledger importer (which reads them incrementally for tool calls).
//! Every database is opened read-only, WAL-aware (live writes still in the
//! WAL are visible), with `trusted_schema=OFF` and `query_only=ON`. Only the
//! history tables are queried: no session state, credentials or other
//! tables. Discovery never follows a symlink at a directory boundary or to
//! a database file.

pub mod discovery;
pub mod mantis;
pub mod strix;
pub mod tools;

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sqlx::ConnectOptions as _;

pub use discovery::{
    NestedScan, SourceDatabase, actual_dir, directories, mantis_databases, nested_mantis_scans,
    strix_databases,
};

/// Bounds for one incremental read. Unlike the whole-table projections,
/// an incremental read never fails because a history is long: it stops at
/// whichever bound it reaches first and says there is more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchLimits {
    /// Most rows returned (or skipped) in one batch.
    pub max_rows: u32,
    /// Most payload bytes loaded in one batch. A batch always takes at
    /// least one row, so a single row up to `max_row_bytes` can exceed it.
    pub max_bytes: u64,
    /// A row whose payload is larger is not loaded; it is reported in
    /// `skipped` with [`SkipReason::Oversize`] and the cursor passes it.
    pub max_row_bytes: u64,
}

impl Default for BatchLimits {
    fn default() -> Self {
        Self {
            max_rows: 1_000,
            max_bytes: 8 * 1024 * 1024,
            max_row_bytes: 4 * 1024 * 1024,
        }
    }
}

/// A row an incremental read passed over without returning it. The
/// importer records each as a capture gap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedRow {
    /// Strix `id` or Mantis `rowid`: where it was, never an identity.
    pub row: i64,
    pub reason: SkipReason,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SkipReason {
    /// The payload is larger than [`BatchLimits::max_row_bytes`].
    Oversize { bytes: u64 },
    /// The payload is missing, not text, or not JSON.
    Unreadable,
}

/// Open `db` the one way every reader here does.
pub(crate) async fn open_read_only(db: &Path) -> Result<sqlx::SqliteConnection, sqlx::Error> {
    sqlx::sqlite::SqliteConnectOptions::new()
        .filename(db)
        .read_only(true)
        .busy_timeout(Duration::from_secs(2))
        .pragma("trusted_schema", "OFF")
        .pragma("query_only", "ON")
        .connect()
        .await
}

/// Refuse anything but a real table of that name (a view could compute
/// unbounded rows or read other tables).
pub(crate) async fn require_table(
    conn: &mut sqlx::SqliteConnection,
    name: &str,
    refusal: &str,
) -> Result<(), sqlx::Error> {
    let kind: Option<String> = sqlx::query_scalar("SELECT type FROM sqlite_schema WHERE name = ?")
        .bind(name)
        .fetch_optional(&mut *conn)
        .await?;
    if kind.as_deref() == Some("table") {
        Ok(())
    } else {
        Err(sqlx::Error::Protocol(refusal.into()))
    }
}

/// Choose how many of the candidate rows (in cursor order, as
/// `(payload bytes, ...)`) one batch takes. Returns `(taken, more)`.
pub(crate) fn batch_cut(lengths: &[u64], limits: BatchLimits) -> (usize, bool) {
    let max_rows = limits.max_rows.max(1) as usize;
    let mut loaded = 0u64;
    let mut taken = 0usize;
    for &bytes in lengths.iter().take(max_rows) {
        // Oversize rows are not loaded, so they cost nothing here.
        let cost = if bytes > limits.max_row_bytes {
            0
        } else {
            bytes
        };
        if taken > 0 && loaded.saturating_add(cost) > limits.max_bytes {
            break;
        }
        loaded = loaded.saturating_add(cost);
        taken += 1;
    }
    (taken, taken < lengths.len())
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::path::Path;

    use sqlx::ConnectOptions as _;

    /// A writable fixture database in WAL mode with checkpoints off, so
    /// the readers must see rows that are still only in the WAL.
    pub async fn fixture(path: &Path) -> sqlx::SqliteConnection {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        sqlx::sqlite::SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .pragma("journal_mode", "WAL")
            .pragma("wal_autocheckpoint", "0")
            .connect()
            .await
            .unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_cut_honours_rows_bytes_and_oversize() {
        let limits = BatchLimits {
            max_rows: 3,
            max_bytes: 10,
            max_row_bytes: 8,
        };
        assert_eq!(batch_cut(&[], limits), (0, false));
        assert_eq!(batch_cut(&[1, 1], limits), (2, false));
        assert_eq!(batch_cut(&[1, 1, 1, 1], limits), (3, true));
        // 6 + 6 > 10: the second row waits for the next batch.
        assert_eq!(batch_cut(&[6, 6], limits), (1, true));
        // An oversize row is skipped, not loaded, so it costs nothing.
        assert_eq!(batch_cut(&[6, 100, 4], limits), (3, false));
    }
}
