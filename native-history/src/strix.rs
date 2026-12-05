//! Strix's OpenAI Agents SDK `SQLiteSession` log: `agent_messages
//! (id, session_id, message_data, created_at)` in `agents.db`, one row per
//! conversation item, `session_id` per agent.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row as _;

use crate::tools::{
    Extracted, Gap, GapReason, NativeSession, NativeTime, PartKind, ResultDigest, Side, Source,
    ToolPart, json_text, text_field,
};
use crate::{BatchLimits, SkipReason, SkippedRow, batch_cut, open_read_only, require_table};

/// SQLiteSession stores UTC using SQLite's `CURRENT_TIMESTAMP`
/// (`YYYY-MM-DD HH:MM:SS`). RFC 3339 keeps it unambiguous downstream.
pub fn normalize_created_at(value: String) -> String {
    if value.len() == 19 && value.as_bytes()[10] == b' ' {
        format!("{}T{}Z", &value[..10], &value[11..])
    } else {
        value
    }
}

/// The whole history as JSONL per agent session, as the sidecar mirrors
/// it to `chats`: one `{"payload": <item>, "timestamp": <RFC 3339>}` line
/// per row. Fails past 20,000 rows or 32 MiB of payload.
pub async fn read_projection(db: &Path) -> Result<BTreeMap<String, Vec<u8>>, sqlx::Error> {
    let mut conn = open_read_only(db).await?;
    let result = async {
        // Keep both bounds and payload reads on the same WAL snapshot: a live
        // writer cannot append a large row between the size check and fetch.
        sqlx::query("BEGIN").execute(&mut conn).await?;
        require_table(&mut conn, "agent_messages", "Strix history is not a message table").await?;
        // Guard against loading unbounded input before grouping it. No immutable
        // flag: live SDK writes are still in WAL and must be visible to readers.
        let size: i64 = sqlx::query_scalar("SELECT COALESCE(SUM(length(CAST(message_data AS BLOB))), 0) FROM (SELECT message_data FROM agent_messages ORDER BY id LIMIT 20001)").fetch_one(&mut conn).await?;
        if size > 32 * 1024 * 1024 { return Err(sqlx::Error::Protocol("Strix history exceeds 32 MiB read limit".into())); }
        let rows = sqlx::query("SELECT session_id, message_data, created_at FROM agent_messages ORDER BY id LIMIT 20001").fetch_all(&mut conn).await?;
        if rows.len() > 20000 { return Err(sqlx::Error::Protocol("Strix history exceeds 20000 records".into())); }
        let mut sessions: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        for row in rows {
            let agent: String = row.try_get("session_id")?;
            if agent.is_empty() || !agent.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) { continue; }
            let data: String = row.try_get("message_data")?;
            let Ok(mut payload) = serde_json::from_str::<Value>(&data) else { continue; };
            // SDK input messages may omit `type`; response items include it.
            if payload.get("type").is_none() && payload.get("role").is_some() { payload["type"] = json!("message"); }
            let timestamp: Option<String> = row.try_get::<String, _>("created_at").ok().map(normalize_created_at);
            let bytes = sessions.entry(agent).or_default();
            serde_json::to_writer(&mut *bytes, &json!({"payload":payload,"timestamp":timestamp})).expect("JSON value serializes");
            bytes.push(b'\n');
        }
        Ok(sessions)
    }.await;
    let _ = sqlx::query("ROLLBACK").execute(&mut conn).await;
    let _ = sqlx::Connection::close(conn).await;
    result
}

/// Position after the last row read. `None`: from the start.
///
/// Row IDs are a cursor only: the SDK can remove rows (`pop_item`), so an
/// identity never includes one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrixCursor {
    pub after_id: Option<i64>,
}

/// One `agent_messages` row.
#[derive(Debug, Clone, PartialEq)]
pub struct StrixRow {
    pub id: i64,
    pub session_id: String,
    /// `created_at` as RFC 3339 (see [`normalize_created_at`]).
    pub created_at: Option<String>,
    /// The parsed item (`message_data`).
    pub item: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StrixBatch {
    pub rows: Vec<StrixRow>,
    pub skipped: Vec<SkippedRow>,
    /// Pass this to the next read.
    pub next: StrixCursor,
    /// More rows were already there when this batch was cut.
    pub more: bool,
}

/// Read the rows after `cursor`, in `id` order, within `limits`.
pub async fn read_batch(
    db: &Path,
    cursor: StrixCursor,
    limits: BatchLimits,
) -> Result<StrixBatch, sqlx::Error> {
    let mut conn = open_read_only(db).await?;
    let result = async {
        // One snapshot for the size scan and the payload read.
        sqlx::query("BEGIN").execute(&mut conn).await?;
        require_table(&mut conn, "agent_messages", "Strix history is not a message table").await?;
        let candidates = sqlx::query(
            "SELECT id, COALESCE(length(CAST(message_data AS BLOB)), 0) AS n FROM agent_messages \
             WHERE (?1 IS NULL OR id > ?1) ORDER BY id LIMIT ?2",
        )
        .bind(cursor.after_id)
        .bind(i64::from(limits.max_rows.max(1)) + 1)
        .fetch_all(&mut conn)
        .await?;
        let lengths: Vec<u64> = candidates
            .iter()
            .map(|row| row.try_get::<i64, _>("n").map(|n| u64::try_from(n).unwrap_or(0)))
            .collect::<Result<_, _>>()?;
        let (taken, more) = batch_cut(&lengths, limits);
        if taken == 0 {
            return Ok(StrixBatch { rows: Vec::new(), skipped: Vec::new(), next: cursor, more: false });
        }
        let last: i64 = candidates[taken - 1].try_get("id")?;
        let fetched = sqlx::query(
            "SELECT id, session_id, created_at, COALESCE(length(CAST(message_data AS BLOB)), 0) AS n, \
             CASE WHEN length(CAST(message_data AS BLOB)) <= ?3 THEN message_data END AS message_data \
             FROM agent_messages WHERE (?1 IS NULL OR id > ?1) AND id <= ?2 ORDER BY id",
        )
        .bind(cursor.after_id)
        .bind(last)
        .bind(i64::try_from(limits.max_row_bytes).unwrap_or(i64::MAX))
        .fetch_all(&mut conn)
        .await?;
        let mut rows = Vec::with_capacity(fetched.len());
        let mut skipped = Vec::new();
        for row in fetched {
            let id: i64 = row.try_get("id")?;
            let bytes = u64::try_from(row.try_get::<i64, _>("n")?).unwrap_or(0);
            if bytes > limits.max_row_bytes {
                skipped.push(SkippedRow { row: id, reason: SkipReason::Oversize { bytes } });
                continue;
            }
            let item = row
                .try_get::<Option<String>, _>("message_data")
                .ok()
                .flatten()
                .and_then(|data| serde_json::from_str::<Value>(&data).ok());
            let Some(item) = item else {
                skipped.push(SkippedRow { row: id, reason: SkipReason::Unreadable });
                continue;
            };
            rows.push(StrixRow {
                id,
                session_id: row.try_get::<Option<String>, _>("session_id").ok().flatten().unwrap_or_default(),
                created_at: row.try_get::<String, _>("created_at").ok().map(normalize_created_at),
                item,
            });
        }
        Ok(StrixBatch { rows, skipped, next: StrixCursor { after_id: Some(last) }, more })
    }
    .await;
    let _ = sqlx::query("ROLLBACK").execute(&mut conn).await;
    let _ = sqlx::Connection::close(conn).await;
    result
}

/// Tool parts of one row: a `function_call` item (`call_id`, `name`,
/// `arguments`) or a `function_call_output` item (`call_id`, `output`).
/// Other items yield nothing. A tool item with no `call_id` is a gap.
pub fn tool_parts(row: &StrixRow) -> Extracted {
    let session = NativeSession {
        source: Source::Strix,
        app: None,
        user: None,
        session: row.session_id.clone(),
    };
    let side = match row.item.get("type").and_then(Value::as_str) {
        Some("function_call") => Side::Call,
        Some("function_call_output") => Side::Result,
        _ => return Extracted::default(),
    };
    let name = text_field(&row.item, "name");
    let Some(call_id) = text_field(&row.item, "call_id") else {
        return Extracted {
            parts: Vec::new(),
            gaps: vec![Gap {
                session,
                row: row.id,
                reason: GapReason::MissingCallId { side, name },
            }],
        };
    };
    let kind = match side {
        Side::Call => PartKind::Call {
            arguments: row.item.get("arguments").map(json_text),
        },
        Side::Result => PartKind::Result {
            result: ResultDigest::of(
                &row.item.get("output").map(json_text).unwrap_or_default(),
                false,
            ),
        },
    };
    Extracted {
        parts: vec![ToolPart {
            session,
            call_id,
            name,
            at: row.created_at.clone().map(NativeTime::Text),
            row: row.id,
            kind,
        }],
        gaps: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::fixture;
    use crate::tools::{CallStatus, pair_all};

    const SCHEMA: &str = "CREATE TABLE agent_messages (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT, message_data TEXT, created_at TEXT)";

    async fn insert(conn: &mut sqlx::SqliteConnection, session: &str, item: &Value) {
        sqlx::query("INSERT INTO agent_messages (session_id, message_data, created_at) VALUES (?, ?, '2026-10-30 10:00:00')")
            .bind(session)
            .bind(item.to_string())
            .execute(&mut *conn)
            .await
            .unwrap();
    }

    async fn read_all(db: &Path, limits: BatchLimits) -> (Vec<StrixRow>, Vec<SkippedRow>, usize) {
        let mut cursor = StrixCursor::default();
        let (mut rows, mut skipped, mut batches) = (Vec::new(), Vec::new(), 0);
        loop {
            let batch = read_batch(db, cursor, limits).await.unwrap();
            batches += 1;
            rows.extend(batch.rows);
            skipped.extend(batch.skipped);
            cursor = batch.next;
            if !batch.more {
                return (rows, skipped, batches);
            }
        }
    }

    #[tokio::test]
    async fn refuses_views_and_histories_over_the_record_limit() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("agents.db");
        let mut conn = fixture(&db).await;
        sqlx::query("CREATE VIEW agent_messages AS SELECT 1 AS id, 'agent-1' AS session_id, '{}' AS message_data, NULL AS created_at").execute(&mut conn).await.unwrap();
        assert!(
            read_projection(&db)
                .await
                .unwrap_err()
                .to_string()
                .contains("not a message table")
        );
        assert!(
            read_batch(&db, StrixCursor::default(), BatchLimits::default())
                .await
                .unwrap_err()
                .to_string()
                .contains("not a message table")
        );
        sqlx::query("DROP VIEW agent_messages")
            .execute(&mut conn)
            .await
            .unwrap();
        sqlx::query(SCHEMA).execute(&mut conn).await.unwrap();
        sqlx::query("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i < 20001) INSERT INTO agent_messages SELECT i, 'agent-1', '{}', NULL FROM n").execute(&mut conn).await.unwrap();
        assert!(
            read_projection(&db)
                .await
                .unwrap_err()
                .to_string()
                .contains("20000 records")
        );
    }

    #[tokio::test]
    async fn pairs_calls_and_outputs_by_call_id_only() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("agents.db");
        let mut conn = fixture(&db).await;
        sqlx::query(SCHEMA).execute(&mut conn).await.unwrap();
        for (session, item) in [
            ("agent-1", json!({"role":"user","content":"test the site"})),
            (
                "agent-1",
                json!({"type":"function_call","call_id":"call_a","name":"terminal","arguments":"{\"cmd\":\"id\"}"}),
            ),
            (
                "agent-1",
                json!({"type":"function_call","call_id":"call_b","name":"browser","arguments":"{\"url\":\"https://a.example\"}"}),
            ),
            // Out of order: b answers before a.
            (
                "agent-1",
                json!({"type":"function_call_output","call_id":"call_b","output":[{"type":"output_text","text":"page"}]}),
            ),
            (
                "agent-1",
                json!({"type":"function_call_output","call_id":"call_a","output":"uid=0(root)"}),
            ),
            // Same call ID in another agent's session is another call.
            (
                "agent-2",
                json!({"type":"function_call","call_id":"call_a","name":"terminal","arguments":"{}"}),
            ),
            // No call_id: reported, never paired with its neighbour.
            (
                "agent-2",
                json!({"type":"function_call","name":"terminal","arguments":"{}"}),
            ),
            (
                "agent-2",
                json!({"type":"function_call_output","output":"x"}),
            ),
        ] {
            insert(&mut conn, session, &item).await;
        }
        let (rows, skipped, _) = read_all(&db, BatchLimits::default()).await;
        assert!(skipped.is_empty());
        let (mut parts, mut gaps) = (Vec::new(), Vec::new());
        for row in &rows {
            let extracted = tool_parts(row);
            parts.extend(extracted.parts);
            gaps.extend(extracted.gaps);
        }
        let (calls, gaps) = pair_all(parts, gaps);
        assert_eq!(gaps.len(), 2);
        assert!(
            gaps.iter()
                .all(|gap| matches!(gap.reason, GapReason::MissingCallId { .. }))
        );
        assert_eq!(calls.len(), 3);
        let a = calls
            .iter()
            .find(|c| c.call_id == "call_a" && c.session.session == "agent-1")
            .unwrap();
        assert_eq!(a.status, CallStatus::Ok);
        assert_eq!(a.tool_name.as_deref(), Some("terminal"));
        assert_eq!(a.arguments.as_deref(), Some("{\"cmd\":\"id\"}"));
        let result = a.result.as_ref().unwrap();
        assert_eq!(result.size, "uid=0(root)".len() as u64);
        assert_eq!(result.excerpt, "uid=0(root)");
        assert_eq!(
            a.call_at,
            Some(NativeTime::Text("2026-10-30T10:00:00Z".into()))
        );
        let b = calls.iter().find(|c| c.call_id == "call_b").unwrap();
        assert_eq!(b.status, CallStatus::Ok);
        assert!(b.result.as_ref().unwrap().excerpt.contains("output_text"));
        let other = calls
            .iter()
            .find(|c| c.session.session == "agent-2")
            .unwrap();
        assert_eq!(other.status, CallStatus::Unpaired);
        assert!(other.result.is_none());
    }

    #[tokio::test]
    async fn reads_a_history_past_twenty_thousand_rows_incrementally() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("agents.db");
        let mut conn = fixture(&db).await;
        sqlx::query(SCHEMA).execute(&mut conn).await.unwrap();
        sqlx::query("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i < 25000) \
                     INSERT INTO agent_messages SELECT i, 'agent-1', \
                     json_object('type','function_call','call_id','c'||i,'name','t','arguments','{}'), NULL FROM n")
            .execute(&mut conn).await.unwrap();
        // The whole-table projection refuses it; the cursor reads all of it.
        assert!(
            read_projection(&db)
                .await
                .unwrap_err()
                .to_string()
                .contains("20000 records")
        );
        let (rows, skipped, batches) = read_all(&db, BatchLimits::default()).await;
        assert!(skipped.is_empty());
        assert_eq!(rows.len(), 25_000);
        assert_eq!(batches, 25);
        assert!(rows.windows(2).all(|w| w[0].id < w[1].id));
        // Caught up: nothing new, cursor unchanged.
        let tail = read_batch(
            &db,
            StrixCursor {
                after_id: Some(25_000),
            },
            BatchLimits::default(),
        )
        .await
        .unwrap();
        assert!(tail.rows.is_empty() && !tail.more);
        assert_eq!(tail.next.after_id, Some(25_000));
    }

    #[tokio::test]
    async fn batches_are_bounded_by_bytes_and_skip_oversize_rows() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("agents.db");
        let mut conn = fixture(&db).await;
        sqlx::query(SCHEMA).execute(&mut conn).await.unwrap();
        let filler = "x".repeat(1000);
        for i in 0..20 {
            insert(
                &mut conn,
                "agent-1",
                &json!({"role":"user","content":filler,"i":i}),
            )
            .await;
        }
        insert(
            &mut conn,
            "agent-1",
            &json!({"role":"user","content":"y".repeat(50_000)}),
        )
        .await;
        sqlx::query(
            "INSERT INTO agent_messages (session_id, message_data) VALUES ('agent-1', 'not json')",
        )
        .execute(&mut conn)
        .await
        .unwrap();
        let limits = BatchLimits {
            max_rows: 100,
            max_bytes: 5_000,
            max_row_bytes: 10_000,
        };
        let first = read_batch(&db, StrixCursor::default(), limits)
            .await
            .unwrap();
        assert!(first.more);
        assert!((1..=5).contains(&first.rows.len()), "{}", first.rows.len());
        let (rows, skipped, _) = read_all(&db, limits).await;
        assert_eq!(rows.len(), 20);
        assert_eq!(skipped.len(), 2);
        assert!(matches!(skipped[0].reason, SkipReason::Oversize { bytes } if bytes > 50_000));
        assert_eq!(skipped[1].reason, SkipReason::Unreadable);
    }

    #[tokio::test]
    async fn a_removed_row_does_not_break_identity_or_the_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("agents.db");
        let mut conn = fixture(&db).await;
        sqlx::query(SCHEMA).execute(&mut conn).await.unwrap();
        insert(
            &mut conn,
            "agent-1",
            &json!({"type":"function_call","call_id":"call_a","name":"terminal","arguments":"{}"}),
        )
        .await;
        insert(
            &mut conn,
            "agent-1",
            &json!({"type":"function_call_output","call_id":"call_a","output":"one"}),
        )
        .await;
        insert(
            &mut conn,
            "agent-1",
            &json!({"type":"function_call","call_id":"call_b","name":"terminal","arguments":"{}"}),
        )
        .await;

        let mut pairer = crate::tools::Pairer::new();
        let mut done = Vec::new();
        let first = read_batch(&db, StrixCursor::default(), BatchLimits::default())
            .await
            .unwrap();
        for row in &first.rows {
            for part in tool_parts(row).parts {
                if let crate::tools::Paired::Done(call) = pairer.push(part) {
                    done.push(call);
                }
            }
        }
        assert_eq!(done.len(), 1);
        assert_eq!(pairer.open_calls().count(), 1);

        // The SDK removes an item already read (`pop_item`) and the
        // conversation goes on. Nothing already read is read again, and
        // call_b still pairs by its ID.
        sqlx::query("DELETE FROM agent_messages WHERE id = 2")
            .execute(&mut conn)
            .await
            .unwrap();
        insert(
            &mut conn,
            "agent-1",
            &json!({"type":"function_call_output","call_id":"call_b","output":"two"}),
        )
        .await;
        let second = read_batch(&db, first.next, BatchLimits::default())
            .await
            .unwrap();
        assert_eq!(second.rows.len(), 1);
        assert_eq!(second.rows[0].id, 4);
        for row in &second.rows {
            for part in tool_parts(row).parts {
                if let crate::tools::Paired::Done(call) = pairer.push(part) {
                    done.push(call);
                }
            }
        }
        let ids: Vec<_> = done
            .iter()
            .map(|c| (c.session.session.as_str(), c.call_id.as_str(), c.status))
            .collect();
        assert_eq!(
            ids,
            [
                ("agent-1", "call_a", CallStatus::Ok),
                ("agent-1", "call_b", CallStatus::Ok)
            ]
        );

        // A rescan from the start (cursor lost) yields the same identities;
        // the removed output leaves call_a unpaired, never mispaired.
        let (rows, _, _) = read_all(&db, BatchLimits::default()).await;
        let parts = rows.iter().flat_map(|row| tool_parts(row).parts).collect();
        let (calls, gaps) = pair_all(parts, Vec::new());
        assert!(gaps.is_empty());
        let rescan: Vec<_> = calls
            .iter()
            .map(|c| (c.call_id.as_str(), c.status))
            .collect();
        assert!(rescan.contains(&("call_b", CallStatus::Ok)));
        assert!(rescan.contains(&("call_a", CallStatus::Unpaired)));
    }
}
