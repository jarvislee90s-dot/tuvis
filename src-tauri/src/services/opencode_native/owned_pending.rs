//! 原设备按需找回逐窗本地队列。只认冻结记录，绝不重新绑定或读取原生服务。
use super::{
    action_codes, actions, codes, outbox::FrozenSend, types::NativeOperation, NativeError,
    NativeHub,
};
use crate::{
    database::dao::{opencode_actions as dao, opencode_outbox as queue, write_audit},
    remote::pairing,
};
use rusqlite::{params, Connection};
use serde_json::{json, Value};

fn busy() -> NativeError {
    NativeError::new(codes::OC_READ_BUSY, "local queue unavailable")
}
fn stale() -> NativeError {
    NativeError::new(action_codes::CONFLICT, "refresh local queue")
}

struct Pending {
    session: String,
    text: String,
    count: usize,
    revision: String,
    label: String,
}

fn frozen(
    tx: &Connection,
    id: &str,
    identity_json: &str,
    binding: &str,
    count: usize,
) -> rusqlite::Result<Option<Pending>> {
    let Some(row) = dao::get_action_conn(tx, id)? else {
        return Ok(None);
    };
    if !crate::remote::api::candidate_scope_allows_session("opencode", &row.session_id)
        || super::revoked_archive::group(tx, &row)?.is_none_or(|ids| ids.len() != 1)
    {
        return Ok(None);
    }
    let Some((scope, Some(version))) = queue::windows_action_scope(tx, id)? else {
        return Ok(None);
    };
    let Some(ev) = queue::get_frozen_evidence_conn(tx, id)? else {
        return Ok(None);
    };
    let Ok(identity) = serde_json::from_str::<queue::WindowsQueueIdentity>(identity_json) else {
        return Ok(None);
    };
    let target = &identity.target;
    if identity.scope()?.0 != scope
        || ev.scope.as_ref() != Some(&scope)
        || ev.route_version != Some(version)
        || !NativeHub::frozen_queue_binding_matches(binding, &identity, version)
        || target.session_id != row.session_id
        || target.runtime.service_id != row.service_id
        || i64::from(target.runtime.pid) != row.runtime_pid
        || target.runtime.started_at_ms != row.runtime_started_at_ms
        || target.directory != std::path::Path::new(&row.directory)
        || ev
            .target_json
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            != Some(
                json!({"serviceId":row.service_id,"runtimePid":row.runtime_pid,"runtimeStartedAtMs":row.runtime_started_at_ms,"directory":row.directory}),
            )
    {
        return Ok(None);
    }
    let Some(raw) = queue::frozen_json(tx, id)? else {
        return Ok(None);
    };
    let Ok(send) = serde_json::from_str::<FrozenSend>(&raw) else {
        return Ok(None);
    };
    let command = &send.command;
    if let NativeOperation::RebindOutbox(rebind) = &command.operation {
        let Some(saved) = queue::rebind_evidence_conn(tx, id)? else {
            return Ok(None);
        };
        let Ok(source) = serde_json::from_str::<FrozenSend>(&saved.source_frozen_json) else {
            return Ok(None);
        };
        let expected = queue::rebind_evidence_expectation(
            id,
            &rebind.target_action_id,
            &source,
            &send,
            saved.created_at,
        )?;
        if !queue::rebind_evidence_matches_conn(tx, id, &expected)? {
            return Ok(None);
        }
    }
    if send.send.delivery != super::types::DeliveryKind::Queue
        || command.action_id != id
        || command.session_id != row.session_id
        || actions::payload_sha256(command) != row.payload_sha256
        || send.send.client_message_id != actions::client_message_id_of(id)
        || send.send.attachment_paths.len() != count
        || !match &command.operation {
            NativeOperation::Send(payload) => row.operation == "send" && payload == &send.send,
            NativeOperation::RebindOutbox(_) => row.operation == "rebind_outbox",
            _ => false,
        }
    {
        return Ok(None);
    }
    let Some(revision) = queue::compute_current_outbox_row_revision_conn(tx, id, true)? else {
        return Ok(None);
    };
    Ok(Some(Pending {
        session: row.session_id,
        text: send.send.text,
        count,
        revision,
        label: scope.chars().take(10).collect(),
    }))
}

impl NativeHub {
    pub(crate) fn owned_pending(
        &self,
        device: &str,
        withdraw: Option<(String, String, bool)>,
        current: impl Fn() -> bool,
    ) -> Result<Value, NativeError> {
        self.store()
            .try_with(|conn| self.read_or_withdraw(conn, device, withdraw, current))
            .ok_or_else(busy)?
    }

    fn read_or_withdraw(
        &self,
        conn: &Connection,
        device: &str,
        withdraw: Option<(String, String, bool)>,
        current: impl Fn() -> bool,
    ) -> Result<Value, NativeError> {
        let tx = conn.unchecked_transaction().map_err(|_| busy())?;
        let authorized = |conn: &Connection| -> Result<(), NativeError> {
            if !current()
                || !super::policy::remote_enabled_conn(self.store(), conn)
                || !pairing::device_valid_checked(
                    conn,
                    device,
                    chrono::Utc::now().timestamp_millis(),
                )
                .map_err(|_| busy())?
            {
                return Err(NativeError::new(
                    codes::OC_UNAUTHORIZED,
                    "local queue unavailable",
                ));
            }
            Ok(())
        };
        authorized(&tx)?;
        let target = withdraw.as_ref().map(|w| w.0.as_str());
        let rows = {
            let mut stmt=tx.prepare("SELECT a.action_id,s.identity_json,a.windows_send_binding,o.attachment_count
                    FROM opencode_native_actions a JOIN opencode_outbox o ON o.action_id=a.action_id AND o.session_id=a.session_id
                    JOIN opencode_windows_queue_actions x ON x.action_id=a.action_id
                    JOIN opencode_windows_queue_scopes s ON s.scope=x.scope
                    WHERE a.device_id=?1 AND (?2 IS NULL OR a.action_id=?2) AND a.state='queued'
                    AND a.operation IN ('send','rebind_outbox') AND a.dispatch_epoch IS NULL AND a.windows_send_binding IS NOT NULL
                    AND NOT EXISTS(SELECT 1 FROM opencode_native_claims c WHERE c.action_id=a.action_id)
                    AND o.command_json IS NOT NULL ORDER BY x.scope,o.seq").map_err(|_|busy())?;
            let result = stmt
                .query_map(params![device, target], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, u32>(3)? as usize,
                    ))
                })
                .map_err(|_| busy())?;
            result
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(|_| busy())?
        };
        let mut items = vec![];
        for (id, identity, binding, count) in rows {
            let Ok(_permit) = Self::action_permit_conn(&tx, &id).try_lock_owned() else {
                if target.is_some() {
                    return Err(busy());
                }
                continue;
            };
            let Some(item) = frozen(&tx, &id, &identity, &binding, count).map_err(|_| busy())?
            else {
                continue;
            };
            let Some((_, revision, confirm)) = &withdraw else {
                // 短消息也不在列表返回完整正文。
                let mut summary = item.text.chars().take(41).collect::<String>();
                if summary.pop().is_some() {
                    summary.push('…')
                }
                items.push(json!({"actionId":id,"rowRevision":item.revision,"windowLabel":item.label,"attachmentCount":item.count,"textSummary":summary}));
                continue;
            };
            if revision != &item.revision
                || (item.count > 0 && !confirm)
                || !queue::retract_scoped_in_transaction(&tx, device, &item.session, &id)
                    .map_err(|_| busy())?
            {
                return Err(stale());
            }
            write_audit::record_conn_checked(
                &tx,
                chrono::Utc::now().timestamp_millis(),
                device,
                &pairing::device_name(&tx, device),
                "opencode",
                &item.session,
                "opencode_native",
                "withdraw_owned",
                &format!("action_id={id}"),
                queue::OUTBOX_RETRACTED,
            )
            .map_err(|_| busy())?;
            let settled=tx.query_row("SELECT EXISTS(SELECT 1 FROM opencode_native_actions a JOIN opencode_outbox o USING(action_id)
                    WHERE a.action_id=?1 AND a.device_id=?2 AND a.session_id=?3 AND a.state='not_sent'
                    AND a.reason_code='outbox_retracted' AND a.dispatch_epoch IS NULL AND o.command_json IS NULL)",
                    params![id,device,item.session],|r|r.get::<_,bool>(0)).map_err(|_|busy())?;
            if !settled {
                return Err(stale());
            }
            authorized(&tx)?;
            tx.commit().map_err(|_| busy())?;
            return Ok(
                json!({"actionId":id,"state":"not_sent","reasonCode":queue::OUTBOX_RETRACTED,"draftText":item.text}),
            );
        }
        if target.is_some() {
            return Err(stale());
        }
        authorized(&tx)?;
        Ok(json!({"items":items}))
    }
}
