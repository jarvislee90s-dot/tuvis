//! 原生撤回的正面证据。仅在本次已验对端上先订阅，再取 SID 的同步水位，
//! 最后核对原项并写一次。只接受紧接水位的一次取消，不把历史或重连流用于签收。
use super::{
    read_body_capped, windows_send_read, AbortConnection, NativeClient, SseFrames, BASIC_USER,
    EVENT_PATH,
};
use crate::services::opencode_native::{
    actions::RetractEvidence,
    projection::{project_inbox, segment, DispatchSnapshot, InboxCheck, RetractRead},
    types::{revision_digest, NativeError},
};
use futures::FutureExt;
use serde_json::Value;
use std::time::{Duration, Instant};

const MAX_BYTES: usize = 256 * 1024;
const LOG_PATH: &str = "/api/experimental/session/{sessionID}/log";
type Check<'a> = &'a (dyn Fn() -> Result<(), NativeError> + Sync);

/// 只读签收不是写资格。只认已核对的本地命名引用和实际消费的字段，
/// 不以 operationId、版本号或文档里孤立的同名定义代替响应链。
pub(in crate::services::opencode_native) fn supported(doc: &Value) -> bool {
    let schemas = &doc["components"]["schemas"];
    let has_ref = |schema: &Value, name: &str| {
        schema["$ref"] == format!("#/components/schemas/{name}")
            && !crate::services::opencode_native::contract::schema_ref_has_constraints(schema)
            && schemas[name].is_object()
    };
    let required = |schema: &Value, fields: &[&str]| {
        schema["type"] == "object"
            && schema["required"].as_array().is_some_and(|a| {
                a.len() == fields.len()
                    && fields.iter().all(|name| {
                        a.iter().any(|v| v == name) && schema["properties"][*name].is_object()
                    })
            })
    };
    let sse = |path: &str, operation: &str, encoded: &str, union: &str, members: &[&str]| {
        let route = &doc["paths"][path];
        let op = &route["get"];
        let success = &op["responses"]["200"]["content"]["text/event-stream"]["schema"];
        let codec = &schemas[encoded];
        op["operationId"] == operation
            && route.get("$ref").is_none()
            && route
                .get("parameters")
                .is_none_or(|a| a.as_array().is_some_and(Vec::is_empty))
            && op.get("requestBody").is_none()
            && request_parameters(op, path == LOG_PATH)
            && required(success, &["event", "data"])
            && success["properties"]["event"]["type"] == "string"
            && has_ref(&success["properties"]["data"], encoded)
            && codec["type"] == "string"
            && codec["contentMediaType"] == "application/json"
            && has_ref(&codec["contentSchema"], union)
            && schemas[union]["anyOf"].as_array().is_some_and(|variants| {
                members
                    .iter()
                    .all(|name| variants.iter().any(|schema| has_ref(schema, name)))
            })
    };
    if !parameter_schema(&schemas["Session.ID"], "pattern")
        || !sse(
            LOG_PATH,
            "experimental.session.log",
            "SessionLogItemEncoded",
            "SessionLogItem",
            &["EventLog.Synced"],
        )
        || !sse(
            EVENT_PATH,
            "event.subscribe",
            "V2EventEncoded",
            "V2Event",
            &["V2Event.server.connected", "session.inbox.cancelled"],
        )
    {
        return false;
    }
    let tag = |schema: &Value, word: &str| {
        schema["type"] == "string"
            && schema["enum"]
                .as_array()
                .is_some_and(|a| a.len() == 1 && a[0] == word)
    };
    let sync = &schemas["EventLog.Synced"]["properties"];
    let hello = &schemas["V2Event.server.connected"]["properties"];
    let cancel = &schemas["session.inbox.cancelled"]["properties"];
    let durable = &cancel["durable"]["properties"];
    let data = &cancel["data"]["properties"];
    let version = &durable["version"];
    let sequence = &schemas["Event.Seq"];
    required(&schemas["EventLog.Synced"], &["type", "aggregateID"])
        && tag(&sync["type"], "log.synced")
        && sync["aggregateID"]["type"] == "string"
        && has_ref(&sync["seq"], "Event.Seq")
        && sequence["type"] == "integer"
        && sequence["minimum"] == 0
        && sequence["maximum"] == 9_007_199_254_740_991u64
        && required(
            &schemas["V2Event.server.connected"],
            &["id", "type", "data"],
        )
        && has_ref(&hello["id"], "Event.ID")
        && tag(&hello["type"], "server.connected")
        && hello["data"]["type"] == "object"
        && required(
            &schemas["session.inbox.cancelled"],
            &["id", "created", "type", "durable", "data"],
        )
        && has_ref(&cancel["id"], "Event.ID")
        && cancel["created"]["type"] == "number"
        && tag(&cancel["type"], "session.inbox.cancelled")
        && required(&cancel["durable"], &["aggregateID", "seq", "version"])
        && durable["aggregateID"]["type"] == "string"
        && has_ref(&durable["seq"], "Event.Seq")
        && version["$ref"]
            .as_str()
            .and_then(|r| r.strip_prefix("#/components/schemas/"))
            .is_some_and(|name| {
                has_ref(version, name)
                    && schemas[name]["type"] == "number"
                    && schemas[name]["enum"]
                        .as_array()
                        .is_some_and(|a| a.len() == 1 && a[0] == 1)
            })
        && required(&cancel["data"], &["sessionID", "inboxID"])
        && has_ref(&data["sessionID"], "Session.ID")
        && has_ref(&data["inboxID"], "Session.Message.ID")
        && [
            ("Session.ID", "^ses"),
            ("Session.Message.ID", "^msg_"),
            ("Event.ID", "^evt_"),
        ]
        .iter()
        .all(|&(name, pattern)| {
            schemas[name]["type"] == "string" && schemas[name]["pattern"] == pattern
        })
}

/// 只认已知类型和实际用到的单个限制。其它有效约束可能排除 false 或当前 SID，
/// 不从 enum、pattern 中任选一条放行，也不尝试通用 JSON Schema 推理。
fn parameter_schema(schema: &Value, constraint: &str) -> bool {
    let annotation = |key: &str| {
        matches!(
            key,
            "description"
                | "title"
                | "examples"
                | "example"
                | "$comment"
                | "deprecated"
                | "default"
        )
    };
    schema.as_object().is_some_and(|fields| {
        fields.iter().all(|(key, value)| {
            key == "type"
                || key == constraint
                || annotation(key)
                || (key == "allOf"
                    && value.as_array().is_some_and(|branches| {
                        !branches.is_empty()
                            && branches.iter().all(|b| {
                                b.as_object()
                                    .is_some_and(|fields| fields.keys().all(|k| annotation(k)))
                            })
                    }))
        })
    })
}

fn request_parameters(op: &Value, log: bool) -> bool {
    let Some(params) = op.get("parameters") else {
        return !log;
    };
    let Some(params) = params.as_array() else {
        return false;
    };
    let mut seen = std::collections::HashSet::new();
    for p in params {
        let (Some(name), Some(location)) = (p["name"].as_str(), p["in"].as_str()) else {
            return false;
        };
        if !seen.insert((name, location))
            || p.get("$ref").is_some()
            || p.get("content").is_some()
            || p.get("required").is_some_and(|v| !v.is_boolean())
        {
            return false;
        }
        if log
            && matches!(
                (name, location),
                ("sessionID", "path") | ("follow", "query")
            )
            && !p.as_object().is_some_and(|keys| {
                keys.keys().all(|k| {
                    matches!(
                        k.as_str(),
                        "name"
                            | "in"
                            | "schema"
                            | "required"
                            | "description"
                            | "deprecated"
                            | "example"
                            | "examples"
                    )
                })
            })
        {
            return false;
        }
        let schema = &p["schema"];
        let valid = match (log, name, location) {
            (true, "sessionID", "path") => {
                p["required"] == true
                    && schema["$ref"] == "#/components/schemas/Session.ID"
                    && !crate::services::opencode_native::contract::schema_ref_has_constraints(
                        schema,
                    )
            }
            (true, "follow", "query") => {
                parameter_schema(schema, "enum")
                    && schema["type"] == "string"
                    && schema["enum"].as_array().is_some_and(|a| {
                        a.iter().all(Value::is_string) && a.iter().any(|v| v == "false")
                    })
            }
            _ => p["required"] != true && location != "path",
        };
        if !valid {
            return false;
        }
    }
    !log || (seen.contains(&("sessionID", "path")) && seen.contains(&("follow", "query")))
}

fn seq(value: &Value) -> Option<u64> {
    value.as_u64().filter(|v| *v <= 9_007_199_254_740_991)
}

fn complete(frames: &SseFrames) -> bool {
    frames.pending.is_empty() && !frames.frame_has_event && !frames.line_has_bytes
}

fn synced(body: &[u8], sid: &str) -> Option<u64> {
    let mut frames = SseFrames::default();
    if frames.push(body) != 1 {
        return None;
    }
    let mark: Value = serde_json::from_str(&frames.take_data()?).ok()?;
    if !complete(&frames)
        || mark["type"] != "log.synced"
        || mark["aggregateID"] != sid
        || mark.as_object()?.len() != 3
    {
        return None;
    }
    seq(&mark["seq"])
}

async fn get_sse(
    client: &NativeClient,
    path: &str,
    query: &[(String, String)],
    check: Check<'_>,
) -> Option<(reqwest::Response, AbortConnection)> {
    client.ensure_live().ok()?;
    let request = client
        .http
        .get(client.url_for(path, query))
        .header(reqwest::header::ACCEPT, "text/event-stream")
        .basic_auth(BASIC_USER, Some(&client.password));
    let (response, connection) = windows_send_read(client.verified_peer?, request, || {
        client.ensure_live()?;
        check()
    })
    .await
    .ok()?;
    if response.status() == reqwest::StatusCode::UNAUTHORIZED {
        client.invalidate();
    }
    if response.status() != reqwest::StatusCode::OK
        || response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)?
            .to_str()
            .ok()?
            .split(';')
            .next()?
            .trim()
            != "text/event-stream"
    {
        return None;
    }
    Some((response, connection))
}

async fn watermark(client: &NativeClient, sid: &str, check: Check<'_>) -> Option<u64> {
    let path = format!("/api/experimental/session/{}/log", segment(sid).ok()?);
    let (response, _connection) =
        get_sse(client, &path, &[("follow".into(), "false".into())], check).await?;
    let body = read_body_capped(response, MAX_BYTES).await.ok()?;
    client.ensure_live().ok()?;
    check().ok()?;
    synced(&body, sid)
}

/// 本次流在写前或判定时断开、重复、出现同会话其它事件、未读完时均丢弃。
pub(in crate::services::opencode_native) struct Observation {
    response: reqwest::Response,
    _connection: AbortConnection,
    frames: SseFrames,
    bytes_left: usize,
    ids: std::collections::HashSet<String>,
    expected: u64,
    sid: String,
}

impl Observation {
    pub(in crate::services::opencode_native) async fn open(
        client: &NativeClient,
        sid: &str,
        check: Check<'_>,
    ) -> Option<Self> {
        if !sid.starts_with("ses") || segment(sid).is_err() {
            return None;
        }
        tokio::time::timeout(Duration::from_millis(500), async {
            let (response, _connection) = get_sse(client, EVENT_PATH, &[], check).await?;
            let mut stream = Self {
                response,
                _connection,
                frames: SseFrames::default(),
                bytes_left: MAX_BYTES,
                ids: Default::default(),
                expected: 0,
                sid: sid.to_owned(),
            };
            let hello = stream.next().await?;
            if hello["type"] != "server.connected" || !hello["data"].is_object() {
                return None;
            }
            stream.expected = watermark(client, sid, check).await?.checked_add(1)?;
            Some(stream)
        })
        .await
        .ok()
        .flatten()
    }

    async fn next(&mut self) -> Option<Value> {
        while self.frames.pending.is_empty() {
            let chunk = self.response.chunk().await.ok()??;
            self.bytes_left = self.bytes_left.checked_sub(chunk.len())?;
            for part in chunk.chunks(4096) {
                self.frames.push(part);
                if self.frames.pending.len() > 256 {
                    return None;
                }
            }
        }
        let event: Value = serde_json::from_str(&self.frames.take_data()?).ok()?;
        let id = event["id"].as_str()?;
        if !id.starts_with("evt_")
            || id.len() <= 4
            || self.ids.len() >= 256
            || !self.ids.insert(id.to_string())
            || !event["error"].is_null()
            || !event["type"].is_string()
        {
            return None;
        }
        Some(event)
    }

    /// 服务级流同时携带其它会话事件。两个原生归属都明确且一致时才能略过。
    async fn next_relevant(&mut self) -> Option<Value> {
        loop {
            let event = self.next().await?;
            let durable = &event["durable"];
            let other = durable["aggregateID"].as_str().is_some_and(|id| {
                id != self.sid
                    && id.starts_with("ses")
                    && segment(id).is_ok()
                    && event["data"]["sessionID"] == id
                    && event["type"]
                        .as_str()
                        .is_some_and(|t| t.starts_with("session."))
                    && seq(&durable["seq"]).is_some()
                    && durable["version"].as_u64().is_some_and(|v| v > 0)
                    && event["created"].is_number()
                    && event.get("properties").is_none()
            });
            if !other {
                return Some(event);
            }
        }
    }

    pub(in crate::services::opencode_native) fn before_send(stream: &mut Option<Self>) {
        if let Some(active) = stream {
            if active.next_relevant().now_or_never().is_some() || !complete(&active.frames) {
                *stream = None;
            }
        }
    }

    pub(in crate::services::opencode_native) async fn finish(
        mut self,
        snapshot: &DispatchSnapshot,
        action: &str,
        device: &str,
        item: &str,
        revision: &str,
    ) {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(350);
        let mut matched = false;
        loop {
            match tokio::time::timeout_at(deadline, self.next_relevant()).await {
                Ok(Some(event))
                    if !matched
                        && cancelled(
                            &event,
                            &snapshot.target.session_id,
                            item,
                            snapshot.native_directory.as_deref(),
                            self.expected,
                        ) =>
                {
                    matched = true
                }
                Err(_) if matched && complete(&self.frames) => break,
                _ => return,
            }
        }
        let client = &snapshot.source_client;
        if client.is_invalidated() {
            return;
        }
        let Ok(mut proofs) = client.retract_proofs.lock() else {
            return;
        };
        proofs.retain(Proof::live);
        if proofs.len() >= 256 {
            proofs.remove(0);
        }
        proofs.push(Proof {
            action: revision_digest("oc-inbox-action-v1", &[device, action]),
            key: key(snapshot, action, device, item, revision),
            seq: self.expected,
            when: Instant::now(),
        });
    }
}

pub(super) fn cancelled(
    event: &Value,
    sid: &str,
    item: &str,
    directory: Option<&str>,
    expected: u64,
) -> bool {
    let durable = &event["durable"];
    let data = &event["data"];
    event["id"]
        .as_str()
        .is_some_and(|id| id.starts_with("evt_") && id.len() > 4)
        && event["type"] == "session.inbox.cancelled"
        && event["created"].is_number()
        && event.as_object().is_some_and(|o| {
            o.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "id" | "created" | "type" | "metadata" | "durable" | "location" | "data"
                )
            })
        })
        && event.get("metadata").is_none_or(Value::is_object)
        && event.get("location").is_none_or(|location| {
            directory.is_some() && location["directory"].as_str() == directory
        })
        && data.as_object().is_some_and(|o| o.len() == 2)
        && data["sessionID"] == sid
        && data["inboxID"] == item
        && durable.as_object().is_some_and(|o| o.len() == 3)
        && durable["version"] == 1
        && durable["aggregateID"] == sid
        && seq(&durable["seq"]) == Some(expected)
}

/// 只在同一已验证客户端内保留短时摘要。新客户端、跨重启和过期均无签收资格。
pub(super) struct Proof {
    action: String,
    key: String,
    seq: u64,
    when: Instant,
}
impl Proof {
    fn live(&self) -> bool {
        self.when.elapsed() < Duration::from_secs(600)
    }
}

/// 核对在最后一次 /api/info 等待期间也可能被另一轮核对否决。
/// 此锁只在现有账本提交边界获取。持有者不发请求，不再反向获取其它锁。
pub(in crate::services::opencode_native) fn settlement_guard<'a>(
    client: &'a NativeClient,
    device: &str,
    action: &str,
) -> Option<impl Drop + 'a> {
    let expected = revision_digest("oc-inbox-action-v1", &[device, action]);
    let proofs = client.retract_proofs.lock().ok()?;
    proofs
        .iter()
        .any(|proof| proof.action == expected && proof.live())
        .then_some(proofs)
}

fn key(
    snapshot: &DispatchSnapshot,
    action: &str,
    device: &str,
    item: &str,
    revision: &str,
) -> String {
    revision_digest(
        "oc-inbox-receipt-v1",
        &[
            action,
            device,
            item,
            revision,
            &snapshot.target.session_id,
            &snapshot.read_epoch.to_string(),
            &snapshot.contract_sha256,
            &snapshot.binding_token,
            snapshot.native_directory.as_deref().unwrap_or_default(),
            snapshot.native_project_id.as_deref().unwrap_or_default(),
        ],
    )
}

/// 回读已经从原窗重建。另取最近页查投递反证（旧到新分页有上限），最后再次校准水位。
pub(in crate::services::opencode_native) async fn readback(
    snapshot: &DispatchSnapshot,
    action: &str,
    device: &str,
    item: &str,
    revision: &str,
    check: Check<'_>,
) -> RetractEvidence {
    let client = &snapshot.source_client;
    if client.is_invalidated() || client.runtime != snapshot.target.runtime {
        return RetractEvidence::Missing;
    }
    let key = key(snapshot, action, device, item, revision);
    let discard = || {
        if let Ok(mut proofs) = client.retract_proofs.lock() {
            let id = revision_digest("oc-inbox-action-v1", &[device, action]);
            proofs.retain(|p| p.action != id);
        }
    };
    if snapshot.retract.delivered.contains(item) {
        discard();
        return RetractEvidence::Delivered;
    }
    if snapshot.retract.present.contains(item) {
        discard();
        return RetractEvidence::Missing;
    }
    let proof = || {
        client.retract_proofs.lock().ok().and_then(|proofs| {
            proofs
                .iter()
                .find(|p| p.key == key && p.live())
                .map(|p| p.seq)
        })
    };
    let Some(expected) = proof() else {
        return RetractEvidence::Missing;
    };
    let sid = &snapshot.target.session_id;
    let Ok(segment) = segment(sid) else {
        return RetractEvidence::Missing;
    };
    // 读取之间独立。任何一份确凿反证立即失效，暂时读错仅阻止本轮签收。
    let mut latest = RetractRead {
        valid: true,
        ..Default::default()
    };
    match client
        .read_json_checked(
            &format!("/api/session/{segment}/message"),
            &InboxCheck::message_query(),
            check,
        )
        .await
    {
        Ok(page) if check().is_ok() => latest.observe_page(&page, sid),
        _ => latest.valid = false,
    }
    if latest.delivered.contains(item) {
        discard();
        return RetractEvidence::Delivered;
    }
    if latest.present.contains(item) {
        discard();
        return RetractEvidence::Missing;
    }
    match client
        .read_json_checked(&format!("/api/session/{segment}/inbox"), &[], check)
        .await
    {
        Ok(value) if check().is_ok() => {
            latest.observe_inbox(&value, sid);
            if latest.present.contains(item) {
                discard();
                return RetractEvidence::Missing;
            }
            latest.valid &= project_inbox(value, &snapshot.target, &[], None).is_ok();
        }
        _ => latest.valid = false,
    }
    let observed = tokio::time::timeout(Duration::from_millis(500), watermark(client, sid, check))
        .await
        .ok()
        .flatten();
    if observed.is_some_and(|seq| seq != expected) {
        discard();
    }
    if observed == Some(expected)
        && latest.valid
        && snapshot.retract.valid
        && snapshot.messages_unavailable.is_none()
        && snapshot.inbox_unavailable.is_none()
        && proof() == Some(expected)
    {
        RetractEvidence::Cancelled
    } else {
        RetractEvidence::Missing
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn r3_inbox_e2_f1_message_scope_and_errors() {
        let user = json!({"type":"user","text":"ok","id":"msg_1"});
        let failure = json!({"type":"idle","id":"msg_2","time":{"created":123},"outcome":"failed",
            "error":{"type":"fixture","message":"failed","status":503,"retryAfterMs":500,"response":{"body":"retry"}}});
        let read = |row: Value| {
            let mut facts = RetractRead {
                valid: true,
                ..Default::default()
            };
            facts.observe_page(&json!({"data":[row]}), "ses_1");
            facts
        };
        assert!(read(failure.clone()).valid);
        assert!(read(user.clone()).delivered.contains("msg_1"));
        for (mut row, key, bad) in [
            (failure.clone(), "error", json!({"type":"unknown"})),
            (
                failure.clone(),
                "error",
                json!({"type":"unknown","message":"failed","status":999}),
            ),
            (user.clone(), "error", failure["error"].clone()),
            (user.clone(), "text", Value::Null),
            (user.clone(), "sessionID", json!("ses_other")),
            (user.clone(), "info", json!({"id":"msg_other"})),
        ] {
            row[key] = bad;
            let facts = read(row);
            assert!(!facts.valid && facts.delivered.is_empty(), "{key}");
        }
    }

    #[test]
    fn r3_inbox_e2_f2_follow_and_path_must_accept_actual_parameters() {
        let mut doc: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/opencode-native/retract-receipt-2.6.6.json"
        ))
        .unwrap();
        doc["paths"][LOG_PATH]["get"]["parameters"][2]["schema"]["allOf"] =
            json!([{"description":"test"}]);
        assert!(supported(&doc));
        for (which, field, limit) in [
            ("follow", "pattern", json!("^true$")),
            ("follow", "const", json!("true")),
            ("follow", "maxLength", json!(2)),
            ("follow", "not", json!({"const":"false"})),
            ("path", "enum", json!(["ses_other"])),
            ("path", "minLength", json!(100)),
            ("reference", "const", json!("ses_other")),
        ] {
            let mut bad = doc.clone();
            let schema = match which {
                "path" => &mut bad["components"]["schemas"]["Session.ID"],
                "reference" => &mut bad["paths"][LOG_PATH]["get"]["parameters"][0]["schema"],
                _ => &mut bad["paths"][LOG_PATH]["get"]["parameters"][2]["schema"],
            };
            schema[field] = limit;
            assert!(!supported(&bad), "{which} {field}");
        }
    }

    #[test]
    fn r3_inbox_e2_f1_requires_resolved_receipt_contract() {
        let doc: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/opencode-native/retract-receipt-2.6.6.json"
        ))
        .unwrap();
        assert!(supported(&doc));
        for (path,bad) in [
            ("/components/schemas/Event.Seq",json!(null)),
            ("/components/schemas/Event.Seq/type",json!("number")),
            ("/components/schemas/V2EventEncoded/contentSchema/$ref",json!("#/components/schemas/SessionLogItem")),
            ("/components/schemas/V2Event/anyOf",json!([])),
            ("/components/schemas/SessionLogItem/anyOf",json!([])),
            ("/components/schemas/V2Event.server.connected/required",json!([])),
            ("/components/schemas/session.inbox.cancelled/properties/durable/required",json!([])),
            ("/components/schemas/session.inbox.cancelled/properties/durable/properties/aggregateID/type",json!("number")),
            ("/components/schemas/session.inbox.cancelled/properties/data/required",json!(["sessionID"])),
            ("/components/schemas/Session.ID/type",json!("number")),
            ("/paths/~1api~1event/get/parameters",json!([{"name":"extra","in":"query","required":true}]))
        ]{
            let mut changed=doc.clone();
            *changed.pointer_mut(path).unwrap()=bad;
            assert!(!supported(&changed),"{path}");
        }
    }

    #[test]
    fn r3_inbox_e2_requires_one_exact_synced_sequence() {
        let mark = json!({"type":"log.synced","aggregateID":"ses_1","seq":0});
        let frame = format!("data: {mark}\n\n");
        assert_eq!(synced(frame.as_bytes(), "ses_1"), Some(0));
        assert_eq!(synced(frame.as_bytes(), "ses_2"), None);
        for invalid in [
            frame.repeat(2),
            format!("{frame}data:"),
            format!("data: {mark}"),
            "data: {\"type\":\"log.synced\",\"aggregateID\":\"ses_1\"}\n\n".to_owned(),
        ] {
            assert_eq!(synced(invalid.as_bytes(), "ses_1"), None);
        }
        for invalid in [
            json!(-1),
            json!(9007199254740992u64),
            json!(null),
            json!(0.5),
            json!("0"),
        ] {
            let mut bad = mark.clone();
            bad["seq"] = invalid;
            assert_eq!(synced(format!("data: {bad}\n\n").as_bytes(), "ses_1"), None);
        }
    }

    #[test]
    fn r3_inbox_e2_only_original_session_item_scope_and_next_seq() {
        let event = json!({"type":"session.inbox.cancelled","id":"evt_1","created":1,
            "location":{"directory":"/project"},"data":{"sessionID":"ses_1","inboxID":"msg_1"},
            "durable":{"aggregateID":"ses_1","version":1,"seq":11}});
        let matches = |e: &Value| cancelled(e, "ses_1", "msg_1", Some("/project"), 11);
        assert!(matches(&event));
        for (path, value) in [
            ("/type", json!("session.inbox.delivered")),
            ("/type", json!("session.inbox.enqueued")),
            ("/type", json!("session.inbox.delivery.changed")),
            ("/durable/aggregateID", json!("ses_2")),
            ("/data/sessionID", json!("ses_2")),
            ("/data/inboxID", json!("msg_2")),
            ("/location/directory", json!("/other")),
            ("/durable/version", json!(2)),
            ("/durable/seq", json!(10)),
            ("/durable/seq", json!(12)),
            ("/durable/seq", json!(null)),
        ] {
            let mut bad = event.clone();
            *bad.pointer_mut(path).unwrap() = value;
            assert!(!matches(&bad), "{path}");
        }
        let mut ambiguous = event.clone();
        ambiguous["properties"] = json!({"sessionID":"ses_2","messageID":"msg_1"});
        assert!(!matches(&ambiguous));
    }
}
