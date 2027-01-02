//! 一次审批只消费它自己的已验对端流。没有重连、后台任务或跨动作事件缓存。
use super::{AbortConnection, NativeClient, SseFrames, BASIC_USER, EVENT_PATH};
use futures::FutureExt;
use serde_json::Value;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::services::opencode_native) enum DecisionEvidence {
    Missing,
    Conflict,
    Matched,
}

pub(in crate::services::opencode_native) struct DecisionStream {
    response: reqwest::Response,
    _connection: Option<AbortConnection>,
    frames: SseFrames,
    bytes_left: usize,
    request_id: String,
    session_id: String,
    directory: String,
    decision: String,
    ids: std::collections::HashSet<String>,
}

impl NativeClient {
    pub(in crate::services::opencode_native) async fn decision_stream(
        &self,
        session_id: &str,
        request_id: &str,
        directory: &str,
        decision: &str,
    ) -> Option<DecisionStream> {
        // 旧单槽没有逐连接对端证明。事件不可用不妨碍独立的受理回执。
        #[cfg(any(windows, target_os = "macos"))]
        self.verified_peer?;
        #[cfg(not(any(windows, target_os = "macos")))]
        if !cfg!(any(windows, target_os = "macos")) {
            return None;
        }
        tokio::time::timeout(Duration::from_millis(300), async {
            self.ensure_live().ok()?;
            let request = self
                .http
                .get(self.url_for(EVENT_PATH, &[]))
                .header(reqwest::header::ACCEPT, "text/event-stream")
                .basic_auth(BASIC_USER, Some(&self.password));
            let (response, connection) = self.send_request(request).await.ok()?;
            if response.status() == reqwest::StatusCode::UNAUTHORIZED {
                self.invalidate();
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
            let mut stream = DecisionStream {
                response,
                _connection: connection,
                frames: SseFrames::default(),
                bytes_left: 256 * 1024,
                request_id: request_id.into(),
                session_id: session_id.into(),
                directory: directory.into(),
                decision: decision.into(),
                ids: Default::default(),
            };
            if stream.next().await?["type"] != "server.connected" {
                return None;
            }
            Some(stream)
        })
        .await
        .ok()
        .flatten()
    }
}

impl DecisionStream {
    async fn next(&mut self) -> Option<Value> {
        while self.frames.pending.is_empty() {
            let chunk = self.response.chunk().await.ok()??;
            self.bytes_left = self.bytes_left.checked_sub(chunk.len())?;
            for piece in chunk.chunks(4096) {
                self.frames.push(piece);
                if self.frames.pending.len() > 256 {
                    return None;
                }
            }
        }
        let event: Value = serde_json::from_str(&self.frames.take_data()?).ok()?;
        event["type"].as_str()?;
        if let Some(id) = event.get("id") {
            let id = id.as_str()?.trim();
            if id.is_empty() || self.ids.len() >= 256 || !self.ids.insert(id.into()) {
                return None;
            }
        }
        Some(event)
    }

    /// 只返回涉及原对象的帧。读错、超限或失联单独返回 None，不能冒充桌面抢答。
    async fn read_permission_decision(
        &mut self,
        before_submission: bool,
    ) -> Option<DecisionEvidence> {
        loop {
            let event = self.next().await?;
            let data = &event["data"];
            let same_scope = data["sessionID"] == self.session_id
                && event["location"]["directory"] == self.directory;
            match event["type"].as_str()? {
                "server.connected" => return None,
                "permission.asked"
                    if (data["id"] == self.request_id || data["requestID"] == self.request_id)
                        && same_scope =>
                {
                    return Some(DecisionEvidence::Conflict)
                }
                "permission.replied" if data["requestID"] == self.request_id => {
                    if before_submission && !same_scope {
                        continue;
                    }
                    return Some(
                        if same_scope && event["id"].is_string() && data["reply"] == self.decision {
                            DecisionEvidence::Matched
                        } else {
                            DecisionEvidence::Conflict
                        },
                    );
                }
                _ => {}
            }
        }
    }

    /// 认领和发包前仅消耗已就绪的帧，不等网络。旧半帧、离线、超限都使
    /// 本流失去签收资格，只有确知原对象已发生变更才阻止业务请求。
    pub(in crate::services::opencode_native) fn object_changed(stream: &mut Option<Self>) -> bool {
        let Some(active) = stream.as_mut() else {
            return false;
        };
        match active.read_permission_decision(true).now_or_never() {
            Some(Some(_)) => return true,
            None if active.frames.pending.is_empty()
                && !active.frames.frame_has_event
                && !active.frames.line_has_bytes =>
            {
                return false
            }
            _ => *stream = None,
        }
        false
    }

    pub(in crate::services::opencode_native) async fn finish(mut self) -> DecisionEvidence {
        // 从写回执起使用同一绝对截止。即使首帧命中，也必须观察到窗口结束；
        // 分块重复、矛盾、断流、过载或残缺末帧均不得签收。
        let deadline = tokio::time::Instant::now() + Duration::from_millis(350);
        let mut evidence = DecisionEvidence::Missing;
        loop {
            match tokio::time::timeout_at(deadline, self.read_permission_decision(false)).await {
                Ok(Some(DecisionEvidence::Matched)) if evidence == DecisionEvidence::Missing => {
                    evidence = DecisionEvidence::Matched
                }
                Ok(_) => return DecisionEvidence::Conflict,
                Err(_) if self.frames.frame_has_event || self.frames.line_has_bytes => {
                    return DecisionEvidence::Conflict
                }
                Err(_) => return evidence,
            }
        }
    }
}
