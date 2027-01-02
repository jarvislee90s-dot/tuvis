//! #239: strict, body-free formal rollout scanner; a captured prefix is never replaced.
use super::protocol::{
    StopPending, StopPreProof, StopTerminal, MAX_ROLLOUT_SAMPLE_BYTES, MAX_TURN_ID_UTF8_BYTES,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    io::{BufRead, BufReader, Read},
};

const MAX_RECORD: u64 = 8 * 1024 * 1024;
// No partial scan may establish terminal or absence of pending.
const MAX_TRACKED_CALLS: usize = 4096;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Scan {
    pub count: u64,
    pub digest: String,
    pub start_ordinal: u64,
    pub start_end: u64,
    pub current: String,
    pub pending: StopPending,
    pub terminal: StopTerminal,
    pub terminal_end: Option<u64>,
}

/// SQL shape required by the formal thread_history/state reader. Call only inside the
/// already bound read transaction; no source discovery or SQLite connection opening here.
#[derive(Debug)]
pub(crate) enum LatestTurnError {
    Sql(rusqlite::Error),
    Ambiguous,
}
impl From<rusqlite::Error> for LatestTurnError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sql(error)
    }
}
/// The narrow Stop reader distinguishes true absence from unsupported objects.
fn strict_table_present(conn: &rusqlite::Connection, name: &str) -> Result<bool, LatestTurnError> {
    let mut stmt =
        conn.prepare("SELECT type,name,sql FROM main.sqlite_schema WHERE name=?1 COLLATE NOCASE")?;
    let mut rows = stmt.query([name])?;
    let Some(row) = rows.next()? else {
        return Ok(false);
    };
    let kind: String = row.get(0)?;
    let actual: String = row.get(1)?;
    let sql: Option<String> = row.get(2)?;
    if kind != "table"
        || actual != name
        || !sql
            .as_ref()
            .is_some_and(|sql| sql.starts_with("CREATE TABLE "))
        || rows.next()?.is_some()
    {
        return Err(LatestTurnError::Ambiguous);
    }
    Ok(true)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct StopIndexRow {
    pub source: String,
    pub archived: i64,
    pub rollout_path: String,
}
/// Read unique exact identity row in the already-bound state connection. The caller
/// owns a short read transaction and compares this same row before and after proof.
pub(crate) fn thread_index(
    conn: &rusqlite::Connection,
    thread: &str,
) -> Result<Option<StopIndexRow>, LatestTurnError> {
    if !strict_table_present(conn, "threads")? {
        return Ok(None);
    }
    let alias: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM threads WHERE
         (id=?1 OR trim(CAST(id AS TEXT)) COLLATE NOCASE=?1)
         AND (typeof(id)!='text' OR id COLLATE BINARY!=?1))",
        [thread],
        |row| row.get(0),
    )?;
    if alias {
        return Err(LatestTurnError::Ambiguous);
    }
    let mut stmt = conn.prepare(
        "SELECT id,source,archived,rollout_path FROM threads WHERE id COLLATE BINARY=?1",
    )?;
    let mut rows = stmt.query([thread])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let actual: String = row.get(0)?;
    let result = StopIndexRow {
        source: row.get(1)?,
        archived: row.get(2)?,
        rollout_path: row.get(3)?,
    };
    if actual != thread || rows.next()?.is_some() {
        return Err(LatestTurnError::Ambiguous);
    }
    Ok(Some(result))
}

pub(crate) fn latest_turn(
    conn: &rusqlite::Connection,
    thread: &str,
) -> Result<Option<(String, i64, String)>, LatestTurnError> {
    if !strict_table_present(conn, "thread_turns")? {
        return Ok(None);
    }
    // A declared RTRIM/NOCASE collation can match a different logical scope. Check
    // such aliases separately before exact lookup: an alias is unsupported, not absence.
    let alias: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM thread_turns WHERE
         (thread_id=?1 OR trim(CAST(thread_id AS TEXT)) COLLATE NOCASE=?1)
         AND (typeof(thread_id)!='text' OR thread_id COLLATE BINARY!=?1))",
        [thread],
        |row| row.get(0),
    )?;
    if alias {
        return Err(LatestTurnError::Ambiguous);
    }
    let mut stmt=conn.prepare("SELECT thread_id,turn_id,rollout_ordinal,status FROM thread_turns WHERE thread_id COLLATE BINARY=?1 ORDER BY rollout_ordinal DESC LIMIT 2")?;
    let mut rows = stmt.query([thread])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let actual_thread: String = row.get(0)?;
    let turn: String = row.get(1)?;
    let ordinal: i64 = row.get(2)?;
    let status: String = row.get(3)?;
    if actual_thread != thread
        || turn.is_empty()
        || turn.len() > MAX_TURN_ID_UTF8_BYTES
        || turn.chars().any(char::is_control)
        || ordinal < 0
        || !matches!(
            status.as_str(),
            "inProgress" | "in_progress" | "completed" | "failed" | "interrupted"
        )
    {
        return Err(LatestTurnError::Ambiguous);
    }
    if let Some(other) = rows.next()? {
        let other_thread: String = other.get(0)?;
        let other_ordinal: i64 = other.get(2)?;
        if other_thread != thread || other_ordinal < 0 || other_ordinal >= ordinal {
            return Err(LatestTurnError::Ambiguous);
        }
    }
    drop(rows);
    drop(stmt);
    let duplicates: i64 = conn.query_row(
        "SELECT COUNT(*) FROM thread_turns WHERE thread_id COLLATE BINARY=?1 AND turn_id COLLATE BINARY=?2",
        [thread, &turn],
        |row| row.get(0),
    )?;
    let turn_alias: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM thread_turns WHERE thread_id COLLATE BINARY=?1
         AND (turn_id=?2 OR trim(CAST(turn_id AS TEXT)) COLLATE NOCASE=?2)
         AND (typeof(turn_id)!='text' OR turn_id COLLATE BINARY!=?2))",
        [thread, &turn],
        |row| row.get(0),
    )?;
    if duplicates != 1 || turn_alias {
        return Err(LatestTurnError::Ambiguous);
    }
    Ok(Some((turn, ordinal, status)))
}

fn id(v: Option<&Value>) -> Option<&str> {
    let v = v?.as_str()?;
    (!v.is_empty() && v.len() <= MAX_TURN_ID_UTF8_BYTES && !v.chars().any(char::is_control))
        .then_some(v)
}

// serde_json::Value intentionally accepts duplicate map keys. Validate uniqueness of
// every evidence-bearing field first; unknown payload fields never qualify as evidence.
#[derive(serde::Deserialize)]
struct RecordShape<'a> {
    #[serde(rename = "type")]
    _kind: &'a str,
    #[serde(rename = "payload", borrow)]
    payload: &'a serde_json::value::RawValue,
}
#[derive(serde::Deserialize)]
struct PayloadShape<'a> {
    #[serde(rename = "type", borrow)]
    _kind: Option<&'a serde_json::value::RawValue>,
    #[serde(rename = "id", borrow)]
    _id: Option<&'a serde_json::value::RawValue>,
    #[serde(rename = "turn_id", borrow)]
    _turn_id: Option<&'a serde_json::value::RawValue>,
    #[serde(rename = "root_turn_id", borrow)]
    _root_turn_id: Option<&'a serde_json::value::RawValue>,
    #[serde(rename = "turn_attribution", borrow)]
    turn_attribution: Option<&'a serde_json::value::RawValue>,
    #[serde(rename = "call_id", borrow)]
    _call_id: Option<&'a serde_json::value::RawValue>,
    #[serde(rename = "namespace", borrow)]
    _namespace: Option<&'a serde_json::value::RawValue>,
    #[serde(rename = "name", borrow)]
    _name: Option<&'a serde_json::value::RawValue>,
    #[serde(rename = "arguments", borrow)]
    _arguments: Option<&'a serde_json::value::RawValue>,
    #[serde(rename = "input", borrow)]
    _input: Option<&'a serde_json::value::RawValue>,
    #[serde(rename = "output", borrow)]
    _output: Option<&'a serde_json::value::RawValue>,
    #[serde(rename = "unified_diff", borrow)]
    _unified_diff: Option<&'a serde_json::value::RawValue>,
    #[serde(rename = "role", borrow)]
    _role: Option<&'a serde_json::value::RawValue>,
    #[serde(rename = "content", borrow)]
    _content: Option<&'a serde_json::value::RawValue>,
}

#[derive(serde::Deserialize)]
struct AttributionShape<'a> {
    #[serde(rename = "turn_id", borrow)]
    _turn_id: Option<&'a serde_json::value::RawValue>,
    #[serde(rename = "root_turn_id", borrow)]
    _root_turn_id: Option<&'a serde_json::value::RawValue>,
    #[serde(rename = "parent_turn_id", borrow)]
    _parent_turn_id: Option<&'a serde_json::value::RawValue>,
}

fn check_attribution(payload: &Value, turn: Option<&str>) -> Result<(), ()> {
    if let Some(root) = payload.get("root_turn_id") {
        if turn.is_none() || id(Some(root)) != turn {
            return Err(());
        }
    }
    if let Some(attribution) = payload.get("turn_attribution") {
        // Scope represents the ordinary root turn, never an unattributed/subtask turn.
        if !attribution.is_object() || turn.is_none() || id(attribution.get("turn_id")) != turn {
            return Err(());
        }
        if attribution
            .get("root_turn_id")
            .is_some_and(|root| id(Some(root)) != turn)
            || attribution
                .get("parent_turn_id")
                .is_some_and(|parent| !parent.is_null())
        {
            return Err(());
        }
    }
    Ok(())
}

#[derive(Debug)]
enum ExpectedOutput {
    Ordinary,
    Image,
    Checklist,
    Question(HashSet<String>),
    Unproven,
}

#[derive(Debug)]
struct TrackedCall {
    turn: String,
    custom: bool,
    expected: ExpectedOutput,
}

#[derive(serde::Deserialize)]
struct Questions {
    questions: Vec<Question>,
}
#[derive(serde::Deserialize)]
struct Question {
    id: String,
    question: String,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct QuestionOutput {
    answers: UniqueAnswers,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct QuestionAnswer {
    answers: Vec<String>,
}

/// A regular HashMap deserializer would collapse duplicate question IDs silently.
struct UniqueAnswers(HashMap<String, QuestionAnswer>);
impl<'de> serde::Deserialize<'de> for UniqueAnswers {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct UniqueVisitor;
        impl<'de> serde::de::Visitor<'de> for UniqueVisitor {
            type Value = UniqueAnswers;
            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("unique question IDs")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut answers = HashMap::new();
                while let Some((id, answer)) = map.next_entry::<String, QuestionAnswer>()? {
                    if answers.insert(id, answer).is_some() {
                        return Err(serde::de::Error::custom("duplicate question ID"));
                    }
                }
                Ok(UniqueAnswers(answers))
            }
        }
        d.deserialize_map(UniqueVisitor)
    }
}

/// The first-level argument shape must be a unique JSON object; malformed or
/// duplicate evidence is not an ordinary function call.
struct UniqueArguments(HashMap<String, Value>);
impl<'de> serde::Deserialize<'de> for UniqueArguments {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = UniqueArguments;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("unique argument object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut arguments = HashMap::new();
                while let Some((key, value)) = map.next_entry::<String, Value>()? {
                    if arguments.insert(key, value).is_some() {
                        return Err(serde::de::Error::custom("duplicate argument"));
                    }
                }
                Ok(UniqueArguments(arguments))
            }
        }
        d.deserialize_map(Visitor)
    }
}

fn nonempty_text(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|text| !text.trim().is_empty())
}

// Positive DTO subsets of the Windows package's traceable CLI contract
// (0.166.0-alpha.6). A template name, arbitrary nonempty text, or a new nested
// schema is never sufficient to settle either operation.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ChecklistShape {
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(rename = "explanation")]
    _explanation: Option<String>,
    plan: Vec<ChecklistStep>,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ChecklistStep {
    step: String,
    status: String,
}
fn is_checklist(raw: &str, kind: Option<&str>) -> bool {
    serde_json::from_str::<ChecklistShape>(raw).is_ok_and(|p| {
        p.kind.as_deref() == kind
            && !p.plan.is_empty()
            && p.plan.iter().all(|s| {
                !s.step.trim().is_empty()
                    && matches!(s.status.as_str(), "pending" | "in_progress" | "completed")
            })
    })
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct InlineImage<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    image_url: &'a str,
    detail: &'a str,
}
fn has_image_result(raw: Option<&serde_json::value::RawValue>) -> bool {
    let Some([item]) = raw.and_then(|r| serde_json::from_str::<[InlineImage; 1]>(r.get()).ok())
    else {
        return false;
    };
    let Some((prefix, body)) = item.image_url.split_once(";base64,") else {
        return false;
    };
    let bytes = body.trim_end_matches('=');
    item.kind == "input_image"
        && matches!(item.detail, "high" | "original")
        && matches!(
            prefix,
            "data:application/octet-stream"
                | "data:image/png"
                | "data:image/jpeg"
                | "data:image/webp"
                | "data:image/gif"
        )
        && !bytes.is_empty()
        && body.len().is_multiple_of(4)
        && body.len() - bytes.len() <= 2
        && bytes
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
}
fn expected_output(payload: &Value, custom: bool) -> ExpectedOutput {
    let Some(name) = id(payload.get("name")) else {
        return ExpectedOutput::Unproven;
    };
    if custom {
        // Observed custom-tool calls carry a text input, not function JSON arguments.
        // The known shell and patch tools are ordinary tools, unknown custom forms are not.
        return if matches!(name, "shell" | "apply_patch")
            && payload.get("arguments").is_none()
            && nonempty_text(payload.get("input"))
        {
            ExpectedOutput::Ordinary
        } else {
            ExpectedOutput::Unproven
        };
    }
    if payload.get("input").is_some() {
        return ExpectedOutput::Unproven;
    }
    let Some(arguments) = payload.get("arguments").and_then(Value::as_str) else {
        return ExpectedOutput::Unproven;
    };
    let Ok(UniqueArguments(argument_object)) = serde_json::from_str::<UniqueArguments>(arguments)
    else {
        return ExpectedOutput::Unproven;
    };
    // The actual documented Codex question form is a function_call to request_user_input
    // with JSON arguments and a corresponding function_call_output JSON string.
    if name == "request_user_input" {
        let Ok(questions) = serde_json::from_str::<Questions>(arguments) else {
            return ExpectedOutput::Unproven;
        };
        let mut ids = HashSet::new();
        if questions.questions.is_empty() || questions.questions.len() > MAX_TRACKED_CALLS {
            return ExpectedOutput::Unproven;
        }
        for question in questions.questions {
            if question.id.is_empty()
                || question.id.len() > MAX_TURN_ID_UTF8_BYTES
                || question.id.chars().any(char::is_control)
                || question.question.trim().is_empty()
                || !ids.insert(question.id)
            {
                return ExpectedOutput::Unproven;
            }
        }
        return ExpectedOutput::Question(ids);
    }
    // Unsupported native question family/shape or future tool names cannot be silently
    // treated as ordinary. Recognize only observed ordinary tool contracts here.
    if argument_object.contains_key("questions") {
        return ExpectedOutput::Unproven;
    }
    if name == "view_image" || name == "update_plan" {
        if payload.get("namespace").is_some_and(|n| !n.is_null()) {
            return ExpectedOutput::Unproven;
        }
        return if name == "view_image"
            && argument_object
                .keys()
                .all(|k| matches!(k.as_str(), "path" | "detail"))
            && nonempty_text(argument_object.get("path"))
            && argument_object
                .get("detail")
                .is_none_or(|d| matches!(d.as_str(), Some("high" | "original")))
        {
            ExpectedOutput::Image
        } else if name == "update_plan"
            && !argument_object.contains_key("type")
            && is_checklist(arguments, None)
        {
            ExpectedOutput::Checklist
        } else {
            ExpectedOutput::Unproven
        };
    }
    let supported = match name {
        "exec_command" => nonempty_text(argument_object.get("cmd")),
        "shell_command" | "bash" => nonempty_text(argument_object.get("command")),
        "spawn_agent" => {
            nonempty_text(argument_object.get("message"))
                || nonempty_text(argument_object.get("prompt"))
        }
        _ => false,
    };
    if supported {
        ExpectedOutput::Ordinary
    } else {
        ExpectedOutput::Unproven
    }
}

fn has_recognized_output(
    payload: &Value,
    expected: &ExpectedOutput,
    raw: Option<&serde_json::value::RawValue>,
) -> bool {
    if matches!(expected, ExpectedOutput::Image) {
        return has_image_result(raw);
    }

    // Current observed output representation is nonempty text. Unknown representations
    // remain unproven, rather than treating the mere call_id as completion.
    let Some(output) = payload
        .get("output")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
    else {
        return false;
    };
    match expected {
        ExpectedOutput::Ordinary => true,
        ExpectedOutput::Image | ExpectedOutput::Unproven => false,
        ExpectedOutput::Checklist => output == "Plan updated",
        ExpectedOutput::Question(ids) => serde_json::from_str::<QuestionOutput>(output)
            .ok()
            .is_some_and(|value| {
                let answers = value.answers.0;
                answers.len() == ids.len()
                    && ids.iter().all(|id| {
                        answers.get(id).is_some_and(|answer| {
                            !answer.answers.is_empty()
                                && answer.answers.iter().all(|text| !text.trim().is_empty())
                        })
                    })
            }),
    }
}

fn pending(
    pending_calls: &HashMap<String, TrackedCall>,
    unpaired_native: bool,
    unknown: bool,
) -> StopPending {
    if unknown {
        StopPending::Unknown
    } else if !pending_calls.is_empty() || unpaired_native {
        StopPending::Present
    } else {
        StopPending::Clear
    }
}

/// The caller pins and revalidates the file identity/generation and independently verifies
/// the whole-sample digest. Parsing reads exactly sample_len, with bounded records, and
/// verifies the original pre-capture at its original physical record boundary.
pub(crate) fn scan(
    reader: impl Read,
    sample_len: u64,
    thread: &str,
    target: &str,
    pre: Option<&StopPreProof>,
) -> Result<Scan, ()> {
    if sample_len == 0 || sample_len > MAX_ROLLOUT_SAMPLE_BYTES {
        return Err(());
    }
    let mut rd = BufReader::new(reader.take(sample_len));
    let mut hash = Sha256::new();
    let mut line = Vec::new();
    let mut count = 0u64;
    let mut end = 0u64;
    let mut start_ordinal = 0;
    let mut start_end = 0;
    let mut current = String::new();
    let mut current_ended = true;
    let mut calls = HashMap::new();
    let mut seen = HashSet::new();
    let mut unpaired_native = false;
    let mut unassigned_input = false;
    let mut unknown = false;
    let mut terminal = StopTerminal::None;
    let mut terminal_end = None;
    let mut prefix_checked = pre.is_none();
    loop {
        line.clear();
        let n = rd
            .by_ref()
            .take(MAX_RECORD + 1)
            .read_until(b'\n', &mut line)
            .map_err(|_| ())?;
        if n == 0 {
            break;
        }
        if n as u64 > MAX_RECORD || line.last() != Some(&b'\n') {
            return Err(());
        }
        end = end.checked_add(n as u64).ok_or(())?;
        count = count.checked_add(1).ok_or(())?;
        let shape: RecordShape<'_> = serde_json::from_slice(&line).map_err(|_| ())?;
        let payload_shape: PayloadShape<'_> =
            serde_json::from_str(shape.payload.get()).map_err(|_| ())?;
        if let Some(attribution) = payload_shape.turn_attribution {
            let _: AttributionShape<'_> =
                serde_json::from_str(attribution.get()).map_err(|_| ())?;
        }
        let rec: Value = serde_json::from_slice(&line).map_err(|_| ())?;
        let kind = rec.get("type").and_then(Value::as_str).ok_or(())?;
        let payload = rec.get("payload").filter(|v| v.is_object()).ok_or(())?;
        let typ = payload.get("type").and_then(Value::as_str);
        let turn_id = id(payload.get("turn_id"));
        check_attribution(payload, turn_id)?;
        if count == 1 {
            if kind != "session_meta" || payload.get("id").and_then(Value::as_str) != Some(thread) {
                return Err(());
            }
        } else if kind == "session_meta" {
            return Err(());
        } else if kind == "event_msg" && typ == Some("task_started") {
            let turn = turn_id.ok_or(())?;
            if !current_ended {
                return Err(());
            }
            current = turn.to_owned();
            seen.clear();
            unassigned_input = false;
            current_ended = false;
            if turn == target {
                if start_ordinal != 0 {
                    return Err(());
                }
                start_ordinal = count;
                start_end = end;
            }
        } else if kind == "event_msg"
            && matches!(
                typ,
                Some("task_complete" | "task_failed" | "turn_aborted" | "task_interrupted")
            )
        {
            // Tombstone prose and prior ID-less markers cannot identify the target.
            let turn = turn_id.ok_or(())?;
            if current != turn || current_ended {
                return Err(());
            }
            current_ended = true;
            if turn == target {
                terminal = match typ {
                    Some("turn_aborted" | "task_interrupted") => StopTerminal::Interrupted,
                    _ => StopTerminal::OtherTerminal,
                };
                terminal_end = Some(end);
            }
        } else {
            if payload.get("turn_id").is_some() && turn_id != Some(current.as_str()) {
                return Err(());
            }
            match (kind, typ) {
                ("response_item", Some("function_call" | "custom_tool_call")) => {
                    let call = id(payload.get("call_id")).ok_or(())?;
                    let custom = typ == Some("custom_tool_call");
                    let evidence = expected_output(payload, custom);
                    if matches!(&evidence, ExpectedOutput::Unproven) {
                        unknown = true;
                    }
                    if current.is_empty()
                        || current_ended
                        || calls.len() >= MAX_TRACKED_CALLS
                        || seen.len() >= MAX_TRACKED_CALLS
                        || !seen.insert(call.to_owned())
                        || calls
                            .insert(
                                call.to_owned(),
                                TrackedCall {
                                    turn: current.clone(),
                                    custom,
                                    expected: evidence,
                                },
                            )
                            .is_some()
                    {
                        return Err(());
                    }
                }
                ("response_item", Some("function_call_output" | "custom_tool_call_output")) => {
                    let call = id(payload.get("call_id")).ok_or(())?;
                    let tracked = calls.get(call).ok_or(())?;
                    if tracked.turn != current
                        || tracked.custom != (typ == Some("custom_tool_call_output"))
                    {
                        return Err(());
                    }
                    // Do not erase an outstanding call or downgrade uncertainty on a malformed
                    // or late result. A terminal event must have followed an actual matched
                    // response *during the same still-active turn* to establish absence.
                    if current_ended
                        || !has_recognized_output(payload, &tracked.expected, payload_shape._output)
                    {
                        unknown = true;
                    } else {
                        calls.remove(call);
                    }
                }
                (
                    "event_msg",
                    Some(
                        "exec_approval_request"
                        | "request_approval"
                        | "apply_patch_approval_request"
                        | "request_user_input",
                    ),
                ) => {
                    // A native approval/question is distinct from tool execution completion.
                    // Existing rollout projection uses card cleanup heuristics, not a proved
                    // approval-decision pairing. Until the formal schema is known, preserve
                    // the outstanding native request even if a tool output shares its ID.
                    if id(payload.get("call_id").or_else(|| payload.get("id"))).is_none() {
                        return Err(());
                    }
                    unpaired_native = true;
                }
                ("response_item", Some("message")) => {
                    match payload.get("role").and_then(Value::as_str) {
                        Some("assistant") => {
                            let contents =
                                payload.get("content").and_then(Value::as_array).ok_or(())?;
                            // A plan proposal may require a decision; no formal pairing proof here.
                            for item in contents {
                                if let Some(text) = item.get("text").and_then(Value::as_str) {
                                    if text.contains("<proposed_plan>") {
                                        unknown = true;
                                    }
                                } else {
                                    unknown = true;
                                }
                            }
                        }
                        Some("user") if current_ended && !current.is_empty() => {
                            unassigned_input = true
                        }
                        Some("user" | "developer" | "system") => {}
                        _ => unknown = true,
                    }
                }
                ("event_msg", Some("user_message")) if current_ended && !current.is_empty() => {
                    unassigned_input = true
                }
                ("turn_context", _) if current_ended && !current.is_empty() => unknown = true,
                ("event_msg", Some("plan_update"))
                    if is_checklist(shape.payload.get(), Some("plan_update")) => {}
                // Upstream legacy ContextCompactedEvent is a unit struct; TurnDiffEvent
                // has exactly unified_diff: String. Neither creates nor cancels a pending
                // operation. Reject novel shapes rather than skipping unknown payloads.
                ("event_msg", Some("context_compacted"))
                    if payload.as_object().is_some_and(|o| o.len() == 1) => {}
                ("event_msg", Some("turn_diff"))
                    if payload.as_object().is_some_and(|o| {
                        o.len() == 2 && o.get("unified_diff").is_some_and(Value::is_string)
                    }) => {}
                ("response_item", Some("reasoning"))
                | (
                    "event_msg",
                    Some(
                        "token_count"
                        | "agent_reasoning"
                        | "agent_reasoning_raw_content"
                        | "agent_message"
                        | "user_message",
                    ),
                )
                | ("turn_context", _)
                | ("token_usage_record", _) => {}
                // Unknown schema, pending forms or new event types are not exclusion evidence.
                _ => unknown = true,
            }
        }
        hash.update(&line);
        if let Some(pre) = pre.filter(|_| !prefix_checked) {
            if end > pre.watermark.file_len {
                return Err(());
            }
            if end == pre.watermark.file_len {
                if count != pre.watermark.record_count
                    || hash
                        .clone()
                        .finalize()
                        .iter()
                        .map(|byte| format!("{byte:02x}"))
                        .collect::<String>()
                        != pre.watermark.prefix_sha256
                    || start_ordinal != pre.anchor.start_ordinal
                    || start_end != pre.anchor.start_end
                    || current != target
                    || current_ended
                    || pending(&calls, unpaired_native, unknown || unassigned_input)
                        != pre.anchor.pending
                {
                    return Err(());
                }
                prefix_checked = true;
            }
        }
    }
    if !prefix_checked || end != sample_len || start_ordinal == 0 {
        return Err(());
    }
    Ok(Scan {
        count,
        digest: hash
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
        start_ordinal,
        start_end,
        current,
        pending: pending(&calls, unpaired_native, unknown || unassigned_input),
        terminal,
        terminal_end,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    const META: &str = r#"{"type":"session_meta","payload":{"id":"scope"}}"#;
    const START: &str =
        r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"target"}}"#;
    const DONE: &str =
        r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"target"}}"#;
    const ABORT: &str =
        r#"{"type":"event_msg","payload":{"type":"turn_aborted","turn_id":"target"}}"#;
    const WRONG: &str = r#"{"type":"event_msg","payload":{"type":"turn_aborted","turn_id":"old"}}"#;
    const ASK: &str = r#"{"type":"response_item","payload":{"type":"function_call","name":"request_user_input","call_id":"ask","arguments":"{\"questions\":[{\"id\":\"q\",\"question\":\"Choose\"}]}"}}"#;
    const ANSWER: &str = r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"ask","output":"{\"answers\":{\"q\":{\"answers\":[\"A\"]}}}"}}"#;
    fn run(lines: &[&str]) -> Result<Scan, ()> {
        let raw = lines.join("\n") + "\n";
        scan(raw.as_bytes(), raw.len() as u64, "scope", "target", None)
    }
    #[test]
    fn stop239_explicit_terminal_distinguishes_natural_and_interrupted() {
        assert_eq!(
            run(&[META, START, DONE]).unwrap().terminal,
            StopTerminal::OtherTerminal
        );
        assert_eq!(
            run(&[META, START, ABORT]).unwrap().terminal,
            StopTerminal::Interrupted
        );
        assert!(run(&[META, START, WRONG]).is_err());
        assert!(run(&[
            META,
            START,
            r#"{"type":"event_msg","payload":{"type":"turn_aborted"}}"#
        ])
        .is_err());
    }
    #[test]
    fn stop239_readonly_image_call_requires_a_paired_output_and_keeps_questions() {
        let view = r#"{"type":"response_item","payload":{"type":"function_call","name":"view_image","arguments":"{\"path\":\"example.png\"}","call_id":"image"}}"#;
        let output = r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"image","output":[{"type":"input_image","image_url":"data:application/octet-stream;base64,AA==","detail":"high"}]}}"#;
        assert_eq!(
            run(&[META, START, view, output, DONE]).unwrap().pending,
            StopPending::Clear
        );
        assert_eq!(
            run(&[META, START, view, ABORT]).unwrap().pending,
            StopPending::Present
        );
        assert_eq!(
            run(&[META, START, view, output, ASK, ABORT])
                .unwrap()
                .pending,
            StopPending::Present
        );
    }

    #[test]
    fn stop239_novel_or_malformed_image_output_is_not_proof() {
        let view = r#"{"type":"response_item","payload":{"type":"function_call","name":"view_image","arguments":"{\"path\":\"img.png\"}","call_id":"v"}}"#;
        for body in [
            r#""Image displayed""#,
            "[]",
            r#"[{"type":"input_image","image_url":"not-an-image","detail":"high"}]"#,
            r#"[{"type":"input_image","image_url":"data:image/png;base64,AA==","detail":"low"}]"#,
            r#"[{"type":"input_image","image_url":"data:image/png;base64,AA==","detail":"high","other":1}]"#,
            r#"[{"type":"input_image","image_url":"data:image/png;base64,AA==","detail":"high","detail":"original"}]"#,
        ] {
            let o = format!(
                r#"{{"type":"response_item","payload":{{"type":"function_call_output","call_id":"v","output":{body}}}}}"#
            );
            assert_ne!(
                run(&[META, START, view, &o, DONE]).unwrap().pending,
                StopPending::Clear
            );
        }
    }
    #[test]
    fn stop239_checklist_is_not_a_proposed_plan_question_only_with_its_exact_reply() {
        let call = r#"{"type":"response_item","payload":{"type":"function_call","name":"update_plan","call_id":"p","arguments":"{\"plan\":[{\"step\":\"Inspect\",\"status\":\"in_progress\"}]}"}}"#;
        let result = r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"p","output":"Plan updated"}}"#;
        let update = r#"{"type":"event_msg","payload":{"type":"plan_update","plan":[{"step":"Inspect","status":"in_progress"}]}}"#;
        assert_eq!(
            run(&[META, START, call, update, result, DONE])
                .unwrap()
                .pending,
            StopPending::Clear
        );
        assert_eq!(
            run(&[META, START, call, update, ABORT]).unwrap().pending,
            StopPending::Present
        );
        assert_eq!(
            run(&[META, START, call, result, DONE]).unwrap().pending,
            StopPending::Clear
        );
        assert_eq!(
            run(&[META, START, ASK, call, result, DONE])
                .unwrap()
                .pending,
            StopPending::Present
        );
        let wrong = result.replace("Plan updated", "some other content");
        assert_ne!(
            run(&[META, START, call, &wrong, DONE]).unwrap().pending,
            StopPending::Clear
        );
        let novel = call.replace("in_progress", "awaiting_approval");
        assert_ne!(
            run(&[META, START, &novel, result, DONE]).unwrap().pending,
            StopPending::Clear
        );
    }

    #[test]
    fn stop239_known_noninteractive_diagnostics_neither_taint_history_nor_clear_a_question() {
        let old = r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"old"}}"#;
        let compacted = r#"{"type":"event_msg","payload":{"type":"context_compacted"}}"#;
        let diff = r#"{"type":"event_msg","payload":{"type":"turn_diff","unified_diff":"sample"}}"#;
        assert_eq!(
            run(&[META, old, compacted, diff, WRONG, START, DONE])
                .unwrap()
                .pending,
            StopPending::Clear
        );
        assert_eq!(
            run(&[META, old, ASK, compacted, diff, WRONG, START, DONE])
                .unwrap()
                .pending,
            StopPending::Present
        );
        for malformed in [
            r#"{"type":"event_msg","payload":{"type":"turn_diff","unified_diff":false}}"#,
            r#"{"type":"event_msg","payload":{"type":"context_compacted","questions":[]}}"#,
            r#"{"type":"event_msg","payload":{"type":"turn_diff","unified_diff":"a","unified_diff":"b"}}"#,
        ] {
            assert_ne!(
                run(&[META, START, malformed, DONE]).ok().map(|s| s.pending),
                Some(StopPending::Clear)
            );
        }
    }

    #[test]
    fn stop239_pending_absence_must_be_proven() {
        assert_eq!(
            run(&[META, START, ASK, ABORT]).unwrap().pending,
            StopPending::Present
        );
        assert_eq!(
            run(&[META, START, ASK, ANSWER, DONE]).unwrap().pending,
            StopPending::Clear
        );
        assert_eq!(
            run(&[
                META,
                START,
                r#"{"type":"event_msg","payload":{"type":"future_pending_type"}}"#,
                DONE
            ])
            .unwrap()
            .pending,
            StopPending::Unknown
        );
        assert!(run(&[META, START, ASK, ASK, DONE]).is_err());
    }
    #[test]
    fn stop239_old_abort_and_new_turn_are_not_target_terminal() {
        let old_start = r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"old"}}"#;
        let next = r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"next"}}"#;
        assert_eq!(
            run(&[META, old_start, WRONG, START]).unwrap().terminal,
            StopTerminal::None
        );
        assert_eq!(run(&[META, START, ABORT, next]).unwrap().current, "next");
        assert!(run(&[META, START, DONE, START]).is_err());
        assert!(run(&[META, START, START]).is_err());
    }
    #[test]
    fn stop239_wrong_scope_and_truncated_records_rejected() {
        assert!(run(&[r#"{"type":"session_meta","payload":{"id":"wrong"}}"#, START]).is_err());
        let raw = format!("{META}\n{START}");
        assert!(scan(raw.as_bytes(), raw.len() as u64, "scope", "target", None).is_err());
        assert!(scan(
            raw.as_bytes(),
            raw.len() as u64 + 7,
            "scope",
            "target",
            None
        )
        .is_err());
    }
    #[test]
    fn stop239_original_prefix_and_anchor_never_replaced() {
        use super::super::protocol::{FileId, StopTurnAnchor, Watermark};
        let old = format!("{META}\n{START}\n");
        let baseline = run(&[META, START]).unwrap();
        let pre = StopPreProof {
            watermark: Watermark {
                file_id: FileId {
                    volume: 1,
                    index: 2,
                },
                file_created: 3,
                session_meta_id: "scope".into(),
                file_len: old.len() as u64,
                record_count: baseline.count,
                prefix_sha256: baseline.digest,
            },
            anchor: StopTurnAnchor {
                turn_id: "target".into(),
                start_ordinal: baseline.start_ordinal,
                start_end: baseline.start_end,
                sql_basis: super::super::protocol::BusyBasis::History,
                sql_ordinal: 1,
                pending: StopPending::Clear,
            },
            scope_sha256: "unused by scanner".into(),
        };
        let appended = format!("{old}{DONE}\n");
        let proof = scan(
            appended.as_bytes(),
            appended.len() as u64,
            "scope",
            "target",
            Some(&pre),
        )
        .unwrap();
        assert_eq!(proof.terminal, StopTerminal::OtherTerminal);
        assert!(proof.terminal_end.unwrap() > pre.watermark.file_len);
        let rewrite = appended.replace("session_meta", "session_xxxx");
        assert!(scan(
            rewrite.as_bytes(),
            rewrite.len() as u64,
            "scope",
            "target",
            Some(&pre)
        )
        .is_err());
        let mut pre2 = pre.clone();
        pre2.anchor.start_end -= 1;
        assert!(scan(
            appended.as_bytes(),
            appended.len() as u64,
            "scope",
            "target",
            Some(&pre2)
        )
        .is_err());
        assert!(scan(
            old.as_bytes(),
            old.len() as u64 - 1,
            "scope",
            "target",
            Some(&pre)
        )
        .is_err());
    }
    #[test]
    fn stop239_duplicate_evidence_and_new_input_after_terminal_fail_closed() {
        assert!(run(&[META,START,r#"{"type":"event_msg","payload":{"type":"turn_aborted","turn_id":"old","turn_id":"target"}}"#]).is_err());
        let user = r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"new question"}]}}"#;
        assert_eq!(
            run(&[META, START, DONE, user]).unwrap().pending,
            StopPending::Unknown
        );
    }
    #[test]
    fn stop239_previous_pending_and_native_namespace_never_cleared_by_tool_output() {
        let old_start = r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"old"}}"#;
        assert_eq!(
            run(&[META, old_start, ASK, WRONG, START, DONE])
                .unwrap()
                .pending,
            StopPending::Present
        );
        let approve =
            r#"{"type":"event_msg","payload":{"type":"exec_approval_request","call_id":"ask"}}"#;
        assert_eq!(
            run(&[META, START, ASK, approve, ANSWER, DONE])
                .unwrap()
                .pending,
            StopPending::Present
        );
        let custom_output = r#"{"type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"ask","output":"x"}}"#;
        assert!(run(&[META, START, ASK, custom_output, DONE]).is_err());
        assert!(run(&[META, old_start, ASK, WRONG, START, ANSWER, DONE]).is_err());
    }
    #[test]
    fn stop239_actual_sqlite_latest_identity_and_status() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE thread_turns(thread_id TEXT NOT NULL,turn_id TEXT NOT NULL,rollout_ordinal INTEGER NOT NULL,status TEXT NOT NULL,error_json TEXT,started_at INTEGER,completed_at INTEGER,duration_ms INTEGER);
        INSERT INTO thread_turns(thread_id,turn_id,rollout_ordinal,status) VALUES('scope','old',1,'interrupted'),('scope','target',2,'inProgress'),('foreign','target',9,'completed');").unwrap();
        assert_eq!(
            latest_turn(&db, "scope").unwrap(),
            Some(("target".into(), 2, "inProgress".into()))
        );
        assert_eq!(
            latest_turn(&db, "foreign").unwrap(),
            Some(("target".into(), 9, "completed".into()))
        );
        db.execute("UPDATE thread_turns SET status='completed' WHERE thread_id='scope' AND turn_id='target'",[]).unwrap();
        assert_eq!(
            latest_turn(&db, "scope").unwrap(),
            Some(("target".into(), 2, "completed".into()))
        );
        db.execute("INSERT INTO thread_turns(thread_id,turn_id,rollout_ordinal,status) VALUES('scope','other',2,'completed')",[]).unwrap();
        assert!(matches!(
            latest_turn(&db, "scope"),
            Err(LatestTurnError::Ambiguous)
        ));
        db.execute("DELETE FROM thread_turns WHERE turn_id='other'", [])
            .unwrap();
        db.execute("INSERT INTO thread_turns(thread_id,turn_id,rollout_ordinal,status) VALUES('scope','target',3,'completed')",[]).unwrap();
        assert!(matches!(
            latest_turn(&db, "scope"),
            Err(LatestTurnError::Ambiguous)
        ));
        db.execute("DELETE FROM thread_turns WHERE rollout_ordinal=3", [])
            .unwrap();
        db.execute("UPDATE thread_turns SET status='future_unknown' WHERE thread_id='scope' AND turn_id='target'",[]).unwrap();
        assert!(matches!(
            latest_turn(&db, "scope"),
            Err(LatestTurnError::Ambiguous)
        ));
        db.execute_batch("DROP TABLE thread_turns; CREATE TABLE thread_turns(thread_id TEXT,rollout_ordinal INTEGER,status TEXT);").unwrap();
        assert!(matches!(
            latest_turn(&db, "scope"),
            Err(LatestTurnError::Sql(_))
        ));
    }
    #[test]
    fn stop239_optional_attribution_must_not_contradict_root_turn() {
        let root = r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"target","root_turn_id":"target","turn_attribution":{"turn_id":"target","root_turn_id":"target","parent_turn_id":null}}}"#;
        assert_eq!(
            run(&[META, root, DONE]).unwrap().terminal,
            StopTerminal::OtherTerminal
        );
        for terminal in [
            r#"{"type":"event_msg","payload":{"type":"turn_aborted","turn_id":"target","root_turn_id":"other"}}"#,
            r#"{"type":"event_msg","payload":{"type":"turn_aborted","turn_id":"target","turn_attribution":{"turn_id":"other"}}}"#,
            r#"{"type":"event_msg","payload":{"type":"turn_aborted","turn_id":"target","turn_attribution":{"turn_id":"target","parent_turn_id":"other"}}}"#,
            r#"{"type":"event_msg","payload":{"type":"turn_aborted","turn_id":"target","turn_attribution":{"turn_id":"other","turn_id":"target"}}}"#,
        ] {
            assert!(run(&[META, root, terminal]).is_err());
        }
    }
    #[test]
    fn stop239_completed_sql_does_not_cure_missing_malformed_or_late_answer() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE thread_turns(thread_id TEXT NOT NULL,turn_id TEXT NOT NULL,rollout_ordinal INTEGER NOT NULL,status TEXT NOT NULL); INSERT INTO thread_turns VALUES('scope','target',2,'completed');").unwrap();
        assert_eq!(
            latest_turn(&db, "scope").unwrap(),
            Some(("target".into(), 2, "completed".into()))
        );
        let ask = r#"{"type":"response_item","payload":{"type":"function_call","name":"request_user_input","call_id":"ask","arguments":"{\"questions\":[{\"id\":\"q\",\"question\":\"Choose\"}]}"}}"#;
        let answer = r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"ask","output":"{\"answers\":{\"q\":{\"answers\":[\"A\"]}}}"}}"#;
        let malformed = [
            r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"ask"}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"ask","output":null}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"ask","output":{}}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"ask","output":"   "}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"ask","output":"{\"answers\":{\"other\":{\"answers\":[\"A\"]}}}"}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"ask","output":"{\"answers\":{\"q\":{\"answers\":[]}}}"}}"#,
        ];
        for bad in malformed {
            let scan = run(&[META, START, ask, bad, DONE]).unwrap();
            assert_eq!(scan.terminal, StopTerminal::OtherTerminal);
            assert_eq!(scan.pending, StopPending::Unknown, "{bad}");
        }
        let late = run(&[META, START, ask, DONE, answer]).unwrap();
        assert_eq!(late.terminal, StopTerminal::OtherTerminal);
        assert_eq!(late.pending, StopPending::Unknown);
        assert_eq!(
            run(&[META, START, ask, answer, DONE]).unwrap().pending,
            StopPending::Clear
        );
    }
    #[test]
    fn stop239_history_view_or_case_alias_is_not_proved_absent() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE VIEW thread_turns AS SELECT 'scope' AS thread_id,'target' AS turn_id,2 AS rollout_ordinal,'completed' AS status;").unwrap();
        assert!(matches!(
            latest_turn(&db, "scope"),
            Err(LatestTurnError::Ambiguous)
        ));
        db.execute_batch("DROP VIEW thread_turns; CREATE TABLE THREAD_TURNS(thread_id TEXT,turn_id TEXT,rollout_ordinal INTEGER,status TEXT); INSERT INTO THREAD_TURNS VALUES('scope','target',2,'completed');").unwrap();
        assert!(matches!(
            latest_turn(&db, "scope"),
            Err(LatestTurnError::Ambiguous)
        ));
    }
    #[test]
    fn stop239_index_row_must_remain_unique_and_exact() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE threads(id TEXT, source TEXT, archived INTEGER,rollout_path TEXT);
        INSERT INTO threads VALUES('scope','app',0,'old'); INSERT INTO threads VALUES('foreign','app',0,'another');").unwrap();
        let pre = thread_index(&db, "scope").unwrap().unwrap();
        assert_eq!(pre.rollout_path, "old");
        db.execute("UPDATE threads SET rollout_path='new' WHERE id='scope'", [])
            .unwrap();
        assert_ne!(thread_index(&db, "scope").unwrap().unwrap(), pre);
        db.execute("UPDATE threads SET archived=1 WHERE id='scope'", [])
            .unwrap();
        assert_eq!(thread_index(&db, "scope").unwrap().unwrap().archived, 1);
        db.execute("INSERT INTO threads VALUES('scope','app',0,'old')", [])
            .unwrap();
        assert!(matches!(
            thread_index(&db, "scope"),
            Err(LatestTurnError::Ambiguous)
        ));
        assert!(matches!(
            thread_index(&db, "SCOPE"),
            Err(LatestTurnError::Ambiguous)
        ));
        assert!(thread_index(&db, "missing_scope").unwrap().is_none());
        db.execute_batch("DROP TABLE threads; CREATE VIEW threads AS SELECT 'scope' AS id,'app' AS source,0 AS archived,'old' AS rollout_path;").unwrap();
        assert!(matches!(
            thread_index(&db, "scope"),
            Err(LatestTurnError::Ambiguous)
        ));
    }
    #[test]
    fn stop239_collating_schema_never_confuses_nonexact_scope() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE thread_turns(thread_id TEXT COLLATE RTRIM,turn_id TEXT COLLATE RTRIM,rollout_ordinal INTEGER,status TEXT); INSERT INTO thread_turns VALUES('scope ','target',2,'completed');").unwrap();
        assert!(matches!(
            latest_turn(&db, "scope"),
            Err(LatestTurnError::Ambiguous)
        ));
        db.execute(
            "INSERT INTO thread_turns VALUES('scope','target',3,'completed')",
            [],
        )
        .unwrap();
        assert!(matches!(
            latest_turn(&db, "scope"),
            Err(LatestTurnError::Ambiguous)
        ));
        db.execute(
            "DELETE FROM thread_turns WHERE thread_id COLLATE BINARY='scope '",
            [],
        )
        .unwrap();
        assert_eq!(
            latest_turn(&db, "scope").unwrap(),
            Some(("target".into(), 3, "completed".into()))
        );
        db.execute(
            "INSERT INTO thread_turns VALUES('scope','target ',1,'completed')",
            [],
        )
        .unwrap();
        assert!(matches!(
            latest_turn(&db, "scope"),
            Err(LatestTurnError::Ambiguous)
        ));
    }

    #[test]
    fn stop239_malformed_or_unknown_tool_evidence_never_proves_clear() {
        let function_output = r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"c","output":"answer"}}"#;
        let custom_output = r#"{"type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"c","output":"answer"}}"#;
        for (call, output) in [
            (
                r#"{"type":"response_item","payload":{"type":"function_call","name":"future_question_tool","call_id":"c","arguments":"{broken json"}}"#,
                function_output,
            ),
            (
                r#"{"type":"response_item","payload":{"type":"function_call","name":"exec_command","call_id":"c","arguments":"[]"}} "#,
                function_output,
            ),
            (
                r#"{"type":"response_item","payload":{"type":"function_call","name":"exec_command","call_id":"c"}}"#,
                function_output,
            ),
            (
                r#"{"type":"response_item","payload":{"type":"function_call","name":"future_question_tool","call_id":"c","arguments":"{}"}}"#,
                function_output,
            ),
            (
                r#"{"type":"response_item","payload":{"type":"custom_tool_call","name":"shell","call_id":"c","arguments":"{}"}}"#,
                custom_output,
            ),
            (
                r#"{"type":"response_item","payload":{"type":"custom_tool_call","name":"shell","call_id":"c","input":null}}"#,
                custom_output,
            ),
        ] {
            assert_eq!(
                run(&[META, START, call, output, DONE]).unwrap().pending,
                StopPending::Unknown,
                "{call}"
            );
        }
        let ordinary = r#"{"type":"response_item","payload":{"type":"function_call","name":"exec_command","call_id":"c","arguments":"{\"cmd\":\"echo ok\"}"}}"#;
        let custom = r#"{"type":"response_item","payload":{"type":"custom_tool_call","name":"shell","call_id":"c","input":"echo ok"}}"#;
        assert_eq!(
            run(&[META, START, ordinary, function_output, DONE])
                .unwrap()
                .pending,
            StopPending::Clear
        );
        assert_eq!(
            run(&[META, START, custom, custom_output, DONE])
                .unwrap()
                .pending,
            StopPending::Clear
        );
    }
}
