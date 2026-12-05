//! Mantis's Google ADK event store: `events (id, app_name, user_id,
//! session_id, timestamp, event_data)` in `sessions.db`. Session state,
//! user credentials, findings databases and repository files are never
//! queried.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row as _;

use crate::tools::{
    Extracted, Gap, GapReason, NativeSession, NativeTime, PartKind, ResultDigest, Side, Source,
    ToolPart, json_text, text_field,
};
use crate::{BatchLimits, SkipReason, SkippedRow, batch_cut, open_read_only, require_table};

/// The whole history as JSONL per ADK session, as the sidecar mirrors it
/// to `chats`: a `session_meta` line naming `source`, then one projected
/// `event` line per row (conversation fields only; never `actions` or
/// `state_delta`). Fails past 20,000 rows or 32 MiB of payload.
pub async fn read_projection(
    db: &Path,
    source: &str,
) -> Result<BTreeMap<String, Vec<u8>>, sqlx::Error> {
    let mut conn = open_read_only(db).await?;
    let result = async {
        sqlx::query("BEGIN").execute(&mut conn).await?;
        require_table(&mut conn, "events", "Mantis history is not an event table").await?;
        // Use one live WAL snapshot for both bounded checks and reads. No state,
        // user credentials, findings database or repository files are queried.
        let size: i64 = sqlx::query_scalar("SELECT COALESCE(SUM(length(CAST(event_data AS BLOB))),0) FROM (SELECT event_data FROM events ORDER BY timestamp,rowid LIMIT 20001)").fetch_one(&mut conn).await?;
        if size > 32*1024*1024 { return Err(sqlx::Error::Protocol("Mantis history exceeds 32 MiB read limit".into())); }
        let rows = sqlx::query("SELECT id,app_name,user_id,session_id,timestamp,event_data FROM events ORDER BY timestamp,rowid LIMIT 20001").fetch_all(&mut conn).await?;
        if rows.len() > 20000 { return Err(sqlx::Error::Protocol("Mantis history exceeds 20000 records".into())); }
        let mut sessions: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        for row in rows {
            let app: String = row.try_get("app_name")?;
            let user: String = row.try_get("user_id")?;
            let native: String = row.try_get("session_id")?;
            let data: String = row.try_get("event_data")?;
            let Ok(event) = serde_json::from_str::<Value>(&data) else { continue; };
            let key = format!("session-{:x}", Sha256::digest(serde_json::to_vec(&json!([app,user,native])).expect("JSON serializes")));
            let bytes = sessions.entry(key).or_default();
            if bytes.is_empty() {
                serde_json::to_writer(&mut *bytes, &json!({"type":"session_meta","native_session_id":native,"app_name":app,"source_path":source})).expect("JSON serializes");
                bytes.push(b'\n');
            }
            // Copy only native conversation fields. In particular ADK actions /
            // state_delta, session state and artifact contents never leave here.
            let mut projected = serde_json::Map::new();
            for field in ["id","timestamp","author","content","partial","model_version","error_code","error_message"] {
                if let Some(value) = event.get(field) { projected.insert(field.into(), value.clone()); }
            }
            if !projected.contains_key("id") { projected.insert("id".into(), json!(row.try_get::<String,_>("id")?)); }
            if !projected.contains_key("timestamp") { projected.insert("timestamp".into(), json!(row.try_get::<f64,_>("timestamp")?)); }
            serde_json::to_writer(&mut *bytes,&json!({"type":"event","event":projected})).expect("JSON serializes");
            bytes.push(b'\n');
        }
        Ok(sessions)
    }.await;
    let _ = sqlx::query("ROLLBACK").execute(&mut conn).await;
    let _ = sqlx::Connection::close(conn).await;
    result
}

/// Position after the last row read, by `rowid`. `None`: from the start.
///
/// The cursor is the row ID alone, not `(timestamp, rowid)`: a row
/// committed later with an older ADK timestamp still has a higher row ID,
/// so it is not skipped. Timestamps are data only. As with any row-ID
/// cursor, a row ID SQLite reuses after the highest row was deleted would
/// be missed; ADK does not delete single events.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MantisCursor {
    pub after_rowid: Option<i64>,
}

/// One `events` row.
#[derive(Debug, Clone, PartialEq)]
pub struct MantisRow {
    pub rowid: i64,
    /// ADK event ID (`id` column).
    pub event_id: String,
    pub app_name: String,
    pub user_id: String,
    pub session_id: String,
    /// ADK's event time in Unix seconds; `None` when NULL or not a number.
    pub timestamp: Option<f64>,
    /// The parsed `event_data`.
    pub event: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MantisBatch {
    pub rows: Vec<MantisRow>,
    pub skipped: Vec<SkippedRow>,
    pub next: MantisCursor,
    pub more: bool,
}

/// Read the rows after `cursor`, in `rowid` order, within `limits`.
pub async fn read_batch(
    db: &Path,
    cursor: MantisCursor,
    limits: BatchLimits,
) -> Result<MantisBatch, sqlx::Error> {
    let mut conn = open_read_only(db).await?;
    let result = async {
        sqlx::query("BEGIN").execute(&mut conn).await?;
        require_table(&mut conn, "events", "Mantis history is not an event table").await?;
        let candidates = sqlx::query(
            "SELECT rowid AS r, COALESCE(length(CAST(event_data AS BLOB)), 0) AS n \
             FROM events WHERE (?1 IS NULL OR rowid > ?1) ORDER BY rowid LIMIT ?2",
        )
        .bind(cursor.after_rowid)
        .bind(i64::from(limits.max_rows.max(1)) + 1)
        .fetch_all(&mut conn)
        .await?;
        let lengths: Vec<u64> = candidates
            .iter()
            .map(|row| {
                row.try_get::<i64, _>("n")
                    .map(|n| u64::try_from(n).unwrap_or(0))
            })
            .collect::<Result<_, _>>()?;
        let (taken, more) = batch_cut(&lengths, limits);
        if taken == 0 {
            return Ok(MantisBatch {
                rows: Vec::new(),
                skipped: Vec::new(),
                next: cursor,
                more: false,
            });
        }
        let last: i64 = candidates[taken - 1].try_get("r")?;
        let fetched = sqlx::query(
            "SELECT rowid AS r, id, app_name, user_id, session_id, timestamp AS t, \
             COALESCE(length(CAST(event_data AS BLOB)), 0) AS n, \
             CASE WHEN length(CAST(event_data AS BLOB)) <= ?3 THEN event_data END AS event_data \
             FROM events WHERE (?1 IS NULL OR rowid > ?1) AND rowid <= ?2 ORDER BY rowid",
        )
        .bind(cursor.after_rowid)
        .bind(last)
        .bind(i64::try_from(limits.max_row_bytes).unwrap_or(i64::MAX))
        .fetch_all(&mut conn)
        .await?;
        let mut rows = Vec::with_capacity(fetched.len());
        let mut skipped = Vec::new();
        let text = |row: &sqlx::sqlite::SqliteRow, column: &str| {
            row.try_get::<Option<String>, _>(column)
                .ok()
                .flatten()
                .unwrap_or_default()
        };
        for row in fetched {
            let rowid: i64 = row.try_get("r")?;
            let bytes = u64::try_from(row.try_get::<i64, _>("n")?).unwrap_or(0);
            if bytes > limits.max_row_bytes {
                skipped.push(SkippedRow {
                    row: rowid,
                    reason: SkipReason::Oversize { bytes },
                });
                continue;
            }
            let event = row
                .try_get::<Option<String>, _>("event_data")
                .ok()
                .flatten()
                .and_then(|data| serde_json::from_str::<Value>(&data).ok());
            let Some(event) = event else {
                skipped.push(SkippedRow {
                    row: rowid,
                    reason: SkipReason::Unreadable,
                });
                continue;
            };
            rows.push(MantisRow {
                rowid,
                event_id: text(&row, "id"),
                app_name: text(&row, "app_name"),
                user_id: text(&row, "user_id"),
                session_id: text(&row, "session_id"),
                timestamp: row.try_get::<Option<f64>, _>("t").ok().flatten(),
                event,
            });
        }
        Ok(MantisBatch {
            rows,
            skipped,
            next: MantisCursor {
                after_rowid: Some(last),
            },
            more,
        })
    }
    .await;
    let _ = sqlx::query("ROLLBACK").execute(&mut conn).await;
    let _ = sqlx::Connection::close(conn).await;
    result
}

/// The part object under either spelling ADK may serialise it with.
fn part_field<'a>(part: &'a Value, snake: &str, camel: &str) -> Option<&'a Value> {
    part.get(snake)
        .or_else(|| part.get(camel))
        .filter(|v| v.is_object())
}

/// Tool parts of one event: each `content.parts[]` entry holding a
/// `function_call` (`id`, `name`, `args`) or a `function_response`
/// (`id`, `name`, `response`); camelCase spellings are accepted too. A
/// response whose `response` object has an `error` key is an error. A
/// part with no `id` is a gap.
pub fn tool_parts(row: &MantisRow) -> Extracted {
    let session = NativeSession {
        source: Source::Mantis,
        app: Some(row.app_name.clone()),
        user: Some(row.user_id.clone()),
        session: row.session_id.clone(),
    };
    let mut out = Extracted::default();
    let parts = row
        .event
        .pointer("/content/parts")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    for part in parts {
        let (side, body) = if let Some(call) = part_field(part, "function_call", "functionCall") {
            (Side::Call, call)
        } else if let Some(response) = part_field(part, "function_response", "functionResponse") {
            (Side::Result, response)
        } else {
            continue;
        };
        let name = text_field(body, "name");
        let Some(call_id) = text_field(body, "id") else {
            out.gaps.push(Gap {
                session: session.clone(),
                row: row.rowid,
                reason: GapReason::MissingCallId { side, name },
            });
            continue;
        };
        let kind = match side {
            Side::Call => PartKind::Call {
                arguments: body.get("args").map(json_text),
            },
            Side::Result => {
                let response = body.get("response");
                let error = response
                    .and_then(Value::as_object)
                    .is_some_and(|object| object.contains_key("error"));
                PartKind::Result {
                    result: ResultDigest::of(&response.map(json_text).unwrap_or_default(), error),
                }
            }
        };
        out.parts.push(ToolPart {
            session: session.clone(),
            call_id,
            name,
            at: row.timestamp.map(NativeTime::UnixSeconds),
            row: row.rowid,
            kind,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::fixture;
    use crate::tools::{CallStatus, pair_all};

    const SCHEMA: &str = "CREATE TABLE events (id TEXT, app_name TEXT, user_id TEXT, session_id TEXT, timestamp REAL, event_data TEXT)";

    async fn insert(conn: &mut sqlx::SqliteConnection, session: &str, ts: f64, event: &Value) {
        sqlx::query("INSERT INTO events VALUES (?, 'mantis', 'user', ?, ?, ?)")
            .bind(format!("e{ts}"))
            .bind(session)
            .bind(ts)
            .bind(event.to_string())
            .execute(&mut *conn)
            .await
            .unwrap();
    }

    fn content(parts: Value) -> Value {
        json!({"author":"researcher","content":{"role":"model","parts":parts},"actions":{"state_delta":{"private":"x"}}})
    }

    async fn read_all(db: &Path, limits: BatchLimits) -> (Vec<MantisRow>, usize) {
        let (mut cursor, mut rows, mut batches) = (MantisCursor::default(), Vec::new(), 0);
        loop {
            let batch = read_batch(db, cursor, limits).await.unwrap();
            batches += 1;
            assert!(batch.skipped.is_empty());
            rows.extend(batch.rows);
            cursor = batch.next;
            if !batch.more {
                return (rows, batches);
            }
        }
    }

    #[tokio::test]
    async fn rejects_views_and_over_record_or_byte_limits() {
        let temp = tempfile::tempdir().unwrap();
        let db = temp.path().join("sessions.db");
        let mut conn = fixture(&db).await;
        sqlx::query("CREATE VIEW events AS SELECT 1 AS timestamp, '{}' AS event_data")
            .execute(&mut conn)
            .await
            .unwrap();
        assert!(
            read_projection(&db, "sessions.db")
                .await
                .unwrap_err()
                .to_string()
                .contains("not an event table")
        );
        assert!(
            read_batch(&db, MantisCursor::default(), BatchLimits::default())
                .await
                .unwrap_err()
                .to_string()
                .contains("not an event table")
        );
        sqlx::query("DROP VIEW events")
            .execute(&mut conn)
            .await
            .unwrap();
        sqlx::query(SCHEMA).execute(&mut conn).await.unwrap();
        sqlx::query(
            "INSERT INTO events VALUES ('large','mantis','user','session',1,zeroblob(33554433))",
        )
        .execute(&mut conn)
        .await
        .unwrap();
        assert!(
            read_projection(&db, "sessions.db")
                .await
                .unwrap_err()
                .to_string()
                .contains("32 MiB")
        );
        // The incremental read skips the one huge row instead of failing.
        let batch = read_batch(&db, MantisCursor::default(), BatchLimits::default())
            .await
            .unwrap();
        assert!(batch.rows.is_empty());
        assert!(matches!(
            batch.skipped[0].reason,
            SkipReason::Oversize { bytes: 33_554_433 }
        ));
        assert_eq!(batch.next.after_rowid, Some(1));
    }

    #[tokio::test]
    async fn pairs_function_parts_by_id_and_reports_id_less_parts() {
        let temp = tempfile::tempdir().unwrap();
        let db = temp.path().join("sessions.db");
        let mut conn = fixture(&db).await;
        sqlx::query(SCHEMA).execute(&mut conn).await.unwrap();
        insert(
            &mut conn,
            "s1",
            1.0,
            &content(json!([
                {"text":"thinking","thought":true},
                {"function_call":{"id":"adk-1","name":"read_file","args":{"path":"main.py"}}},
                {"function_call":{"id":"adk-2","name":"grep","args":{"pattern":"exec"}}}
            ])),
        )
        .await;
        insert(&mut conn, "s1", 2.0, &content(json!([
            {"function_response":{"id":"adk-2","name":"grep","response":{"error":"no such file"}}},
            {"functionResponse":{"id":"adk-1","name":"read_file","response":{"result":"print(1)"}}}
        ]))).await;
        // ID-less call then ID-less response: adjacent, but never paired.
        insert(
            &mut conn,
            "s1",
            3.0,
            &content(json!([{"function_call":{"name":"read_file","args":{}}}])),
        )
        .await;
        insert(
            &mut conn,
            "s1",
            4.0,
            &content(json!([{"function_response":{"name":"read_file","response":{"result":"x"}}}])),
        )
        .await;
        // The same ID in another session is another call.
        insert(
            &mut conn,
            "s2",
            5.0,
            &content(json!([{"function_call":{"id":"adk-1","name":"read_file","args":{}}}])),
        )
        .await;

        let (rows, _) = read_all(&db, BatchLimits::default()).await;
        let (mut parts, mut gaps) = (Vec::new(), Vec::new());
        for row in &rows {
            let extracted = tool_parts(row);
            parts.extend(extracted.parts);
            gaps.extend(extracted.gaps);
        }
        let (calls, gaps) = pair_all(parts, gaps);
        assert_eq!(gaps.len(), 2);
        assert!(
            matches!(&gaps[0].reason, GapReason::MissingCallId { side: Side::Call, name } if name.as_deref() == Some("read_file"))
        );
        assert!(matches!(
            &gaps[1].reason,
            GapReason::MissingCallId {
                side: Side::Result,
                ..
            }
        ));
        assert_eq!(calls.len(), 3);
        let read = calls
            .iter()
            .find(|c| c.call_id == "adk-1" && c.session.session == "s1")
            .unwrap();
        assert_eq!(read.status, CallStatus::Ok);
        assert_eq!(read.arguments.as_deref(), Some(r#"{"path":"main.py"}"#));
        assert_eq!(read.call_at, Some(NativeTime::UnixSeconds(1.0)));
        assert_eq!(read.result_at, Some(NativeTime::UnixSeconds(2.0)));
        assert_eq!(read.session.app.as_deref(), Some("mantis"));
        let grep = calls.iter().find(|c| c.call_id == "adk-2").unwrap();
        assert_eq!(grep.status, CallStatus::Error);
        let other = calls.iter().find(|c| c.session.session == "s2").unwrap();
        assert_eq!(other.status, CallStatus::Unpaired);
    }

    #[tokio::test]
    async fn reads_past_twenty_thousand_rows_in_rowid_order() {
        let temp = tempfile::tempdir().unwrap();
        let db = temp.path().join("sessions.db");
        let mut conn = fixture(&db).await;
        sqlx::query(SCHEMA).execute(&mut conn).await.unwrap();
        // Timestamps repeat and run backwards every few rows: the order and
        // the cursor are the row ID, never the time.
        sqlx::query("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i < 20500) \
                     INSERT INTO events SELECT 'e'||i, 'mantis', 'user', 's', 1793322000.125 + (i % 7), '{}' FROM n")
            .execute(&mut conn).await.unwrap();
        assert!(
            read_projection(&db, "sessions.db")
                .await
                .unwrap_err()
                .to_string()
                .contains("20000 records")
        );
        let limits = BatchLimits {
            max_rows: 999,
            ..BatchLimits::default()
        };
        let (rows, batches) = read_all(&db, limits).await;
        assert_eq!(rows.len(), 20_500);
        assert_eq!(batches, 21);
        let mut ids: Vec<_> = rows.iter().map(|r| r.rowid).collect();
        assert!(ids.windows(2).all(|w| w[0] < w[1]));
        ids.dedup();
        assert_eq!(ids.len(), 20_500);
    }

    /// A row committed after the cursor passed, but stamped with an older
    /// time (a slow writer, a clock step), is still read; its timestamp is
    /// kept as data.
    #[tokio::test]
    async fn a_late_row_with_an_older_timestamp_is_not_skipped() {
        let temp = tempfile::tempdir().unwrap();
        let db = temp.path().join("sessions.db");
        let mut conn = fixture(&db).await;
        sqlx::query(SCHEMA).execute(&mut conn).await.unwrap();
        insert(
            &mut conn,
            "s1",
            10.0,
            &content(json!([{"function_call":{"id":"adk-1","name":"grep","args":{}}}])),
        )
        .await;
        insert(&mut conn, "s1", 20.0, &content(json!([{"text":"later"}]))).await;
        let first = read_batch(&db, MantisCursor::default(), BatchLimits::default())
            .await
            .unwrap();
        assert_eq!(first.rows.len(), 2);
        assert_eq!(first.next.after_rowid, Some(2));

        insert(&mut conn, "s1", 5.0, &content(json!([{"function_response":{"id":"adk-1","name":"grep","response":{"result":"hit"}}}]))).await;
        sqlx::query("INSERT INTO events VALUES ('e-null', 'mantis', 'user', 's1', NULL, '{}')")
            .execute(&mut conn)
            .await
            .unwrap();
        let second = read_batch(&db, first.next, BatchLimits::default())
            .await
            .unwrap();
        assert_eq!(second.rows.len(), 2);
        assert_eq!(second.rows[0].rowid, 3);
        assert_eq!(second.rows[0].timestamp, Some(5.0));
        assert_eq!(second.rows[1].timestamp, None);
        assert!(!second.more);

        let parts = first
            .rows
            .iter()
            .chain(&second.rows)
            .flat_map(|row| tool_parts(row).parts)
            .collect();
        let (calls, gaps) = pair_all(parts, Vec::new());
        assert!(gaps.is_empty());
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].status, CallStatus::Ok);
        assert_eq!(calls[0].call_at, Some(NativeTime::UnixSeconds(10.0)));
        assert_eq!(calls[0].result_at, Some(NativeTime::UnixSeconds(5.0)));
    }
}
