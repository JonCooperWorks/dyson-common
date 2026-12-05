//! Tool calls and results in a source-neutral form, and pairing them.
//!
//! Pairing is by call ID only. A part with no ID is reported as a
//! [`Gap`] and never paired by position: two ID-less parts next to each
//! other are not evidence that one answered the other.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Characters of a result kept as its excerpt.
pub const EXCERPT_CHARS: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Strix,
    Mantis,
}

/// The native conversation a part belongs to. Strix: the SDK `session_id`
/// (one per agent). Mantis: ADK's `(app_name, user_id, session_id)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct NativeSession {
    pub source: Source,
    pub app: Option<String>,
    pub user: Option<String>,
    pub session: String,
}

/// A time as the source recorded it. Strix: SQLite `CURRENT_TIMESTAMP`
/// (one-second resolution, the time the item was saved) as RFC 3339.
/// Mantis: the ADK event's Unix time in seconds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum NativeTime {
    Text(String),
    UnixSeconds(f64),
}

/// Size, hash and a bounded excerpt of a tool result. The full result is
/// never carried.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResultDigest {
    /// Bytes of the result text (UTF-8) that `sha256` covers.
    pub size: u64,
    /// Lowercase hex SHA-256 of those bytes.
    pub sha256: String,
    /// At most [`EXCERPT_CHARS`] characters from the start.
    pub excerpt: String,
    /// The source marked the result as an error. Strix's
    /// `function_call_output` has no such mark, so it is always false there.
    pub error: bool,
}

impl ResultDigest {
    pub fn of(text: &str, error: bool) -> Self {
        Self {
            size: text.len() as u64,
            sha256: hex(&Sha256::digest(text.as_bytes())),
            excerpt: text.chars().take(EXCERPT_CHARS).collect(),
            error,
        }
    }
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(64), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// One half of a tool call as one row recorded it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolPart {
    pub session: NativeSession,
    pub call_id: String,
    /// Tool name, when this part names it.
    pub name: Option<String>,
    pub at: Option<NativeTime>,
    /// Strix `id` or Mantis `rowid` of the row it came from: diagnostic
    /// only, never part of an identity (the SDK can remove rows).
    pub row: i64,
    pub kind: PartKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "part", rename_all = "snake_case")]
pub enum PartKind {
    /// The call. `arguments` is the raw JSON text the model produced.
    Call {
        arguments: Option<String>,
    },
    Result {
        result: ResultDigest,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallStatus {
    Ok,
    Error,
    /// A call with no result, or a result whose call was never seen.
    Unpaired,
}

/// One tool invocation and what is known of its outcome.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub session: NativeSession,
    pub call_id: String,
    pub tool_name: Option<String>,
    /// Raw arguments JSON text, unfiltered. The importer allowlists.
    pub arguments: Option<String>,
    pub result: Option<ResultDigest>,
    pub call_at: Option<NativeTime>,
    pub result_at: Option<NativeTime>,
    pub status: CallStatus,
}

/// A stated hole in what could be captured.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Gap {
    pub session: NativeSession,
    pub row: i64,
    pub reason: GapReason,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GapReason {
    /// A call or result part carried no call ID, so it cannot be paired.
    MissingCallId { side: Side, name: Option<String> },
    /// A second call with an ID already open in the same session. The
    /// first is kept.
    DuplicateCallId { call_id: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Call,
    Result,
}

/// What one row yielded: tool parts, and parts that could not be used.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Extracted {
    pub parts: Vec<ToolPart>,
    pub gaps: Vec<Gap>,
}

/// Pairs calls with results by `(session, call_id)` across rows and
/// batches. Feed parts in cursor order.
#[derive(Debug, Default)]
pub struct Pairer {
    open: BTreeMap<(NativeSession, String), ToolPart>,
}

/// What feeding one part produced.
#[derive(Debug, Clone, PartialEq)]
pub enum Paired {
    /// The part is a call now waiting for its result.
    Opened,
    /// A result closed a call, or arrived for a call never seen
    /// (`status: Unpaired`, no arguments).
    Done(ToolCall),
    Gap(Gap),
}

impl Pairer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, part: ToolPart) -> Paired {
        let key = (part.session.clone(), part.call_id.clone());
        match part.kind {
            PartKind::Call { .. } => {
                if self.open.contains_key(&key) {
                    return Paired::Gap(Gap {
                        session: part.session,
                        row: part.row,
                        reason: GapReason::DuplicateCallId {
                            call_id: part.call_id,
                        },
                    });
                }
                self.open.insert(key, part);
                Paired::Opened
            }
            PartKind::Result { result } => {
                let call = self.open.remove(&key);
                let status = match (&call, result.error) {
                    (None, _) => CallStatus::Unpaired,
                    (Some(_), true) => CallStatus::Error,
                    (Some(_), false) => CallStatus::Ok,
                };
                let (call_name, arguments, call_at) = match call {
                    Some(ToolPart {
                        name,
                        at,
                        kind: PartKind::Call { arguments },
                        ..
                    }) => (name, arguments, at),
                    _ => (None, None, None),
                };
                Paired::Done(ToolCall {
                    session: part.session,
                    call_id: part.call_id,
                    tool_name: call_name.or(part.name),
                    arguments,
                    result: Some(result),
                    call_at,
                    result_at: part.at,
                    status,
                })
            }
        }
    }

    /// Calls still waiting for a result, oldest key first.
    pub fn open_calls(&self) -> impl Iterator<Item = &ToolPart> {
        self.open.values()
    }

    /// Close every open call as `Unpaired` (for example when the run has
    /// ended and no result can still arrive).
    pub fn drain_unpaired(&mut self) -> Vec<ToolCall> {
        std::mem::take(&mut self.open)
            .into_values()
            .map(|part| {
                let arguments = match part.kind {
                    PartKind::Call { arguments } => arguments,
                    PartKind::Result { .. } => None,
                };
                ToolCall {
                    session: part.session,
                    call_id: part.call_id,
                    tool_name: part.name,
                    arguments,
                    result: None,
                    call_at: part.at,
                    result_at: None,
                    status: CallStatus::Unpaired,
                }
            })
            .collect()
    }
}

/// Feed every part to a fresh [`Pairer`] and close what is left open.
/// Returns tool calls and gaps; `extra_gaps` are passed through.
pub fn pair_all(parts: Vec<ToolPart>, extra_gaps: Vec<Gap>) -> (Vec<ToolCall>, Vec<Gap>) {
    let mut pairer = Pairer::new();
    let mut calls = Vec::new();
    let mut gaps = extra_gaps;
    for part in parts {
        match pairer.push(part) {
            Paired::Opened => {}
            Paired::Done(call) => calls.push(call),
            Paired::Gap(gap) => gaps.push(gap),
        }
    }
    calls.extend(pairer.drain_unpaired());
    (calls, gaps)
}

/// JSON text of a value: strings as they are, anything else serialised.
pub(crate) fn json_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// A non-empty string field.
pub(crate) fn text_field(value: &serde_json::Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> NativeSession {
        NativeSession {
            source: Source::Strix,
            app: None,
            user: None,
            session: "agent-1".into(),
        }
    }

    fn call(id: &str, row: i64) -> ToolPart {
        ToolPart {
            session: session(),
            call_id: id.into(),
            name: Some("terminal".into()),
            at: None,
            row,
            kind: PartKind::Call {
                arguments: Some("{}".into()),
            },
        }
    }

    fn result(id: &str, row: i64) -> ToolPart {
        ToolPart {
            session: session(),
            call_id: id.into(),
            name: None,
            at: None,
            row,
            kind: PartKind::Result {
                result: ResultDigest::of("out", false),
            },
        }
    }

    #[test]
    fn digest_is_sized_hashed_and_bounded() {
        let long = "é".repeat(EXCERPT_CHARS + 10);
        let digest = ResultDigest::of(&long, false);
        assert_eq!(digest.size, long.len() as u64);
        assert_eq!(digest.excerpt.chars().count(), EXCERPT_CHARS);
        assert_eq!(
            ResultDigest::of("abc", false).sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn duplicate_and_orphan_parts_are_reported() {
        let (calls, gaps) = pair_all(
            vec![call("a", 1), call("a", 2), result("b", 3), result("a", 4)],
            Vec::new(),
        );
        assert_eq!(
            gaps,
            [Gap {
                session: session(),
                row: 2,
                reason: GapReason::DuplicateCallId {
                    call_id: "a".into()
                }
            }]
        );
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].call_id, "b");
        assert_eq!(calls[0].status, CallStatus::Unpaired);
        assert_eq!(calls[1].call_id, "a");
        assert_eq!(calls[1].status, CallStatus::Ok);
        assert_eq!(calls[1].tool_name.as_deref(), Some("terminal"));
    }
}
