//! D25 本地归档。读操作只返回一个可明确确认的匿名阻断，POST 重做全部判定。
//! 桌面不依赖原窗在线，手机必须持有本次原窗读取及同设备、同路由凭据。
use super::{
    action_codes, actions::claim_store_error as store, codes, ActionState, NativeError, NativeHub,
};
use crate::{database::dao::opencode_actions as dao, remote::pairing};
use hmac::{Hmac, KeyInit, Mac};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use sha2::Sha256;
use std::sync::LazyLock;

const TTL_MS: i64 = 60_000;
static KEY: LazyLock<[u8; 32]> = LazyLock::new(rand::random);
fn stale() -> NativeError {
    NativeError::new(action_codes::CONFLICT, "refresh archive review")
}
fn busy() -> NativeError {
    NativeError::new(codes::OC_READ_BUSY, "archive review unavailable")
}
fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[cfg(any(windows, target_os = "macos"))]
#[derive(serde::Serialize)]
pub(crate) struct Window<'a> {
    pub device: &'a str,
    pub session: &'a str,
    pub identity: &'a str,
    pub token: &'a str,
    pub version: Option<i64>,
    pub epoch: u64,
}
struct Context {
    device: Option<String>,
    target: Option<super::NativeTarget>,
    scope: Option<String>,
    upstream: Option<String>,
    binding: Vec<u8>,
}
impl Context {
    fn desktop() -> Self {
        Self {
            device: None,
            target: None,
            scope: None,
            upstream: None,
            binding: b"desktop".to_vec(),
        }
    }
}
#[cfg(any(windows, target_os = "macos"))]
impl Window<'_> {
    fn resolve(
        &self,
        hub: &NativeHub,
        tx: &Connection,
        state: &super::projection::State,
    ) -> Result<Context, NativeError> {
        use crate::database::dao::opencode_outbox::windows_credential;
        let invalid = || {
            NativeError::new(
                codes::OC_BINDING_STALE,
                "verify the original window or review on desktop",
            )
        };
        if !pairing::device_valid_checked(tx, self.device, now()).map_err(|_| busy())?
            || !super::policy::remote_enabled_conn(hub.store(), tx)
        {
            return Err(NativeError::new(
                codes::OC_UNAUTHORIZED,
                "archive review unavailable",
            ));
        }
        let credential = windows_credential(tx, self.device, self.session, self.token)
            .map_err(store)?
            .ok_or_else(invalid)?;
        let id = &credential.identity;
        if id.window_identity.as_deref() != Some(self.identity)
            || credential.route_version != self.version
            || id.current_route(tx).map_err(store)? != Some(self.version)
        {
            return Err(invalid());
        }
        let source = hub
            .archive_source_locked(state, self.epoch, self.token, id)
            .ok_or_else(invalid)?;
        #[cfg(target_os = "macos")]
        let upstream = Some(super::actions::upstream_queue::upstream_key(
            &id.target,
            id.service_creation,
            id.project_id.as_deref().ok_or_else(invalid)?,
            &id.location,
        )?);
        #[cfg(not(target_os = "macos"))]
        let upstream = None;
        let gap: i64 = tx
            .query_row(
                "SELECT validity_gap FROM remote_devices WHERE id=?1",
                [self.device],
                |r| r.get(0),
            )
            .map_err(store)?;
        let binding = serde_json::to_vec(&(self, &credential.scope, &upstream, source, gap))
            .map_err(|_| invalid())?;
        Ok(Context {
            device: Some(self.device.into()),
            target: Some(id.target.clone()),
            scope: Some(credential.scope),
            upstream,
            binding,
        })
    }
}

// 归档后不能自动续派。逐窗项只制动原作用域，旧版未决屏障覆盖同目标全部窗。
// 过期检查只影响当前设备的队首，手动选择仍须通过原行修订及派发门。
pub(super) fn hold_queue(tx: &Connection, id: &str, head_only: bool) -> rusqlite::Result<()> {
    let unscoped = dao::unscoped_target_sql("a");
    let selection=format!("SELECT q.action_id FROM opencode_native_actions q
            JOIN opencode_native_actions a ON a.action_id=?1 AND a.session_id=q.session_id AND a.directory=q.directory
            LEFT JOIN opencode_windows_queue_actions x ON x.action_id=q.action_id
            LEFT JOIN opencode_windows_queue_actions y ON y.action_id=a.action_id
            WHERE q.state='queued' AND (?2=0 OR q.action_id=a.action_id)
              AND (x.scope IS y.scope OR (a.state IN ('acknowledged','unconfirmed') AND {unscoped}))");
    let query=format!("SELECT EXISTS(SELECT 1 FROM opencode_outbox WHERE action_id IN ({selection}) AND turn_terminal_evidence IS NOT 'manual_only')");
    if tx.query_row(&query, params![id, head_only], |r| r.get::<_, bool>(0))? {
        tx.execute(&format!("UPDATE opencode_outbox SET turn_terminal_evidence='manual_only' WHERE action_id IN ({selection}) AND turn_terminal_evidence IS NOT 'manual_only'"),params![id,head_only])?;
        if tx.query_row(&query, params![id, head_only], |r| r.get::<_, bool>(0))? {
            return Err(rusqlite::Error::InvalidQuery);
        }
    }
    Ok(())
}

struct Review {
    status: &'static str,
    ids: Vec<String>,
    // 已按原属主意图结案的对端仍参与许可和修订核验，不再归档。
    terminal_peer: Option<dao::ActionRow>,
    _permits: Vec<tokio::sync::OwnedMutexGuard<()>>,
}
impl Review {
    fn blocked(status: &'static str) -> Self {
        Self {
            status,
            ids: vec![],
            terminal_peer: None,
            _permits: vec![],
        }
    }
}

pub(super) fn group(
    tx: &Connection,
    row: &dao::ActionRow,
) -> rusqlite::Result<Option<Vec<String>>> {
    let id = &row.action_id;
    match dao::priority_association(tx, id, true)? {
        Some(dao::PriorityAssociation::Invalid) => return Ok(None),
        Some(dao::PriorityAssociation::Pair {
            original, control, ..
        }) => {
            if super::projection::ledger_pair_in_flight(tx, &original, &control) {
                return Ok(None);
            }
            return Ok(Some(vec![original, control]));
        }
        None => {}
    }
    // 裸控制预留还未共同认领，只取消此意图。目标若已被共同认领，不可单边处理。
    if row.operation == "prioritize_outbox" && row.state != ActionState::NotSent {
        return Ok(None);
    }
    if matches!(row.operation.as_str(),"send"|"rebind_outbox") && tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM opencode_native_actions WHERE operation='prioritize_outbox'
         AND request_key IN (?1,?1||'|idle',?1||'|busy') AND state IN ('dispatching','acknowledged','unconfirmed'))",
         [id],|r|r.get::<_,bool>(0))? {return Ok(None)}
    Ok(Some(vec![id.clone()]))
}

impl NativeHub {
    fn archive_review(
        &self,
        tx: &Connection,
        ctx: &Context,
        at: i64,
    ) -> Result<Review, NativeError> {
        // 跨窗只接收已认领、实际阻断该上游的消息。无窗旧项只提示，交桌面归档。
        let mut stmt=tx.prepare("SELECT a.action_id,x.scope IS NULL
            FROM opencode_native_actions a
            LEFT JOIN opencode_windows_queue_actions x USING(action_id)
            LEFT JOIN opencode_outbox o ON o.action_id=a.action_id AND o.session_id=a.session_id
            WHERE (a.state IN ('queued','acknowledged','unconfirmed','dispatching') OR (a.state='not_sent' AND a.reason_code IS NULL))
            AND (?1 IS NULL OR (a.device_id<>?1 AND a.session_id=?2 AND
                (x.scope=?3 OR (x.scope IS NULL AND a.windows_send_binding IS NULL)
                 OR (o.upstream_v1=?4 AND o.dispatch_seq_v1 IS NOT NULL AND a.state IN ('dispatching','unconfirmed','acknowledged')))))
            ORDER BY a.created_at,a.action_id").map_err(store)?;
        let rows = stmt
            .query_map(
                params![
                    ctx.device,
                    ctx.target.as_ref().map(|t| &t.session_id),
                    ctx.scope,
                    ctx.upstream
                ],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)),
            )
            .map_err(store)?;
        let mut blocked = "none";
        for entry in rows {
            let (id, unscoped) = entry.map_err(store)?;
            let row = dao::get_action_conn(tx, &id)
                .map_err(store)?
                .ok_or_else(stale)?;
            if ctx
                .target
                .as_ref()
                .is_some_and(|target| !super::actions::row_belongs_to_current(&row, target))
            {
                // 无准确服务代际的历史屏障由桌面处置。不向手机公布其他目标信息。
                continue;
            }
            if pairing::device_valid_checked(tx, &row.device_id, at).map_err(store)? {
                if ctx.device.is_some() && blocked == "none" {
                    blocked = "owner_required"
                }
                continue;
            }
            if ctx.device.is_some() && unscoped {
                blocked = "desktop_required";
                continue;
            }
            let Some(ids) = group(tx, &row).map_err(store)? else {
                blocked = "review_required";
                continue;
            };
            let mut permits = vec![];
            let mut terminal_peer = None;
            for id in &ids {
                let available:bool=tx.query_row("SELECT state IN ('acknowledged','unconfirmed') OR
                    (dispatch_epoch IS NULL AND (state='queued' OR (state='not_sent' AND reason_code IS NULL)))
                    FROM opencode_native_actions WHERE action_id=?1 AND device_id=?2",params![id,row.device_id],|r|r.get(0)).map_err(store)?;
                if !available {
                    // 只接受唯一、同一次共同认领的另一行。终态也必须能解释，不能
                    // 仅凭 request_key、同 SID 或一条来源不明的历史控制解除屏障。
                    if ids.len() != 2 || id == &row.action_id {
                        break;
                    }
                    let peer = dao::get_action_conn(tx, id)
                        .map_err(store)?
                        .ok_or_else(stale)?;
                    let message = super::actions::client_message_id_of(&ids[0]);
                    let valid = match peer.state {
                        ActionState::UnknownConfirmed => {
                            matches!(
                                peer.reason_code.as_deref(),
                                Some(dao::USER_CONFIRMED_UNKNOWN | dao::REVOKED_OWNER_ARCHIVED)
                            ) && peer
                                .native_id
                                .as_ref()
                                .is_none_or(|native| native == &message)
                        }
                        ActionState::Confirmed => {
                            id == &ids[0] && peer.native_id.as_ref() == Some(&message)
                        }
                        ActionState::Settled => {
                            id == &ids[1]
                                && peer
                                    .native_id
                                    .as_ref()
                                    .is_none_or(|native| native == &message)
                        }
                        _ => false,
                    };
                    if !valid {
                        break;
                    }
                    terminal_peer = Some(peer);
                }
                if self.active_in_flight().contains(id) || self.prioritize_pair_in_flight(id) {
                    break;
                }
                let Ok(guard) = Self::action_permit_conn(tx, id).try_lock_owned() else {
                    break;
                };
                permits.push(guard);
            }
            if permits.len() != ids.len() {
                blocked = "review_required";
                continue;
            }
            let status = if matches!(row.state, ActionState::Queued | ActionState::NotSent) {
                "unsent"
            } else {
                "unknown"
            };
            return Ok(Review {
                status,
                ids,
                terminal_peer,
                _permits: permits,
            });
        }
        Ok(Review::blocked(blocked))
    }

    pub(crate) fn desktop_archive(&self, revision: Option<&str>) -> Result<Value, NativeError> {
        self.store()
            .try_with(|conn| {
                let tx = conn.unchecked_transaction().map_err(store)?;
                self.resolve_archive(tx, &Context::desktop(), revision)
            })
            .ok_or_else(busy)?
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn window_archive(
        &self,
        window: Window<'_>,
        revision: Option<&str>,
    ) -> Result<Value, NativeError> {
        self.store()
            .try_with(|conn| {
                let tx = conn.unchecked_transaction().map_err(store)?;
                let state = self.inner_state_lock_for_settlement();
                let ctx = window.resolve(self, &tx, &state)?;
                self.resolve_archive(tx, &ctx, revision)
            })
            .ok_or_else(busy)?
    }

    fn resolve_archive(
        &self,
        tx: rusqlite::Transaction<'_>,
        ctx: &Context,
        revision: Option<&str>,
    ) -> Result<Value, NativeError> {
        let at = now();
        let review = self.archive_review(&tx, ctx, at)?;
        if review.ids.is_empty() {
            return if revision.is_some() {
                Err(stale())
            } else {
                Ok(json!({"status":review.status}))
            };
        }
        let Some(revision) = revision else {
            return Ok(
                json!({"status":review.status,"revision":review_revision(&tx,ctx,&review,at).map_err(store)?}),
            );
        };
        let issued = revision
            .split_once('.')
            .and_then(|(s, _)| s.parse::<i64>().ok())
            .ok_or_else(stale)?;
        if !(0..TTL_MS).contains(&at.saturating_sub(issued))
            || review_revision(&tx, ctx, &review, issued).map_err(store)? != revision
        {
            return Err(stale());
        }
        let actor = ctx.device.as_deref().unwrap_or("desktop");
        let name = if ctx.device.is_some() {
            tx.query_row(
                "SELECT name FROM remote_devices WHERE id=?1",
                [actor],
                |r| r.get::<_, String>(0),
            )
            .map_err(store)?
        } else {
            "desktop".into()
        };
        for id in &review.ids {
            if review
                .terminal_peer
                .as_ref()
                .is_some_and(|peer| &peer.action_id == id)
            {
                continue;
            }
            hold_queue(&tx, id, false).map_err(store)?;
            let outcome = dao::archive_revoked_owner_action_in_transaction(
                &tx,
                id,
                actor,
                &name,
                super::actions::process_epoch(),
                at,
            )
            .map_err(store)?;
            let dao::ArchiveRevokedOutcome::Archived(row) = outcome else {
                return Err(stale());
            };
            let expected = if review.status == "unsent" {
                ActionState::NotSent
            } else {
                ActionState::UnknownConfirmed
            };
            if row.state != expected
                || row.reason_code.as_deref() != Some(dao::REVOKED_OWNER_ARCHIVED)
            {
                return Err(stale());
            }
        }
        // 第二行更新或审计触发器也可能改坏第一行，提交前再次核实整组。
        for id in &review.ids {
            if let Some(peer) = review
                .terminal_peer
                .as_ref()
                .filter(|peer| &peer.action_id == id)
            {
                if dao::get_action_conn(&tx, id).map_err(store)?.as_ref() != Some(peer) {
                    return Err(stale());
                }
                continue;
            }
            let valid:bool=tx.query_row(
                "SELECT reason_code IS ?2 AND state=?3 AND
                    NOT EXISTS(SELECT 1 FROM opencode_outbox o WHERE o.action_id=?1 AND o.command_json IS NOT NULL)
                    FROM opencode_native_actions WHERE action_id=?1",
                params![id,dao::REVOKED_OWNER_ARCHIVED,if review.status=="unsent"{"not_sent"}else{"unknown_confirmed"}],
                |r|r.get(0)
            ).map_err(store)?;
            if !valid {
                return Err(stale());
            }
        }
        tx.commit().map_err(store)?;
        Ok(json!({"archived":true}))
    }
}

// 进程随机密钥只做短时修订，原动作、凭据、载荷及其可复用指纹均不离开本机。
fn review_revision(
    tx: &Connection,
    ctx: &Context,
    review: &Review,
    at: i64,
) -> rusqlite::Result<String> {
    use rusqlite::types::ValueRef;
    let mut mac = Hmac::<Sha256>::new_from_slice(&*KEY).expect("HMAC key");
    mac.update(b"tuvis-opencode-local-archive-v1");
    mac.update(&at.to_be_bytes());
    mac.update(&(ctx.binding.len() as u64).to_be_bytes());
    mac.update(&ctx.binding);
    for id in &review.ids {
        tx.query_row("SELECT a.*,x.*,s.*,o.*,d.first_paired_at,d.last_seen_at,d.revoked,d.validity_gap,c.*
            FROM opencode_native_actions a LEFT JOIN opencode_windows_queue_actions x USING(action_id)
            LEFT JOIN opencode_windows_queue_scopes s ON s.scope=x.scope
            LEFT JOIN opencode_outbox o USING(action_id)
            LEFT JOIN remote_devices d ON d.id=a.device_id
            LEFT JOIN opencode_native_claims c USING(action_id) WHERE a.action_id=?1",[id],|row|{
            for i in 0..row.as_ref().column_count(){
                match row.get_ref(i)?{
                    ValueRef::Null=>mac.update(&[0]),
                    ValueRef::Integer(n)=>{mac.update(&[1]);mac.update(&n.to_be_bytes())}
                    ValueRef::Text(bytes)=>{mac.update(&[2]);mac.update(&(bytes.len() as u64).to_be_bytes());mac.update(bytes)}
                    _=>return Err(rusqlite::Error::InvalidQuery),
                }
            }
            Ok(())
        })?;
    }
    let digest: String = mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok(format!("{at}.{digest}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::opencode_native::DiscoveryInput;
    use std::sync::Arc;

    #[test]
    fn r3_queue_recovery_b1b_no_window_matrix_and_expiry() {
        let root = tempfile::tempdir().unwrap();
        let hub = NativeHub::with_sources(
            pairing::DeviceStore::memory(),
            DiscoveryInput {
                state_file: root.path().join("absent"),
                home: root.path().to_owned(),
            },
            Arc::new(|_| None),
            None,
            None,
        );
        let review = |rev: Option<&str>| crate::commands::settings::desktop_archive_with(&hub, rev);
        for op in [
            "send",
            "set_agent",
            "stop_session",
            "answer",
            "decide",
            "retract",
            "promote_inbox",
            "rebind_outbox",
            "prioritize_outbox",
        ] {
            for state in ["not_sent", "dispatching", "acknowledged", "unconfirmed"] {
                hub.store().with(|c|{
                    c.execute_batch("DELETE FROM opencode_native_claims; DELETE FROM opencode_native_actions; DELETE FROM write_audit").unwrap();
                    c.execute("INSERT INTO opencode_native_actions (action_id,device_id,session_id,service_id,runtime_pid,runtime_started_at_ms,directory,operation,payload_sha256,occupancy_key,state,created_at,updated_at)
                        VALUES ('private-action','expired','sid','svc',1,2,'/project',?1,'digest','object',?2,1,1)",params![op,state]).unwrap();
                    c.execute("INSERT INTO opencode_native_claims VALUES('object','private-action','sid',1,1)",[]).unwrap();
                });
                let initial = review(None).unwrap();
                if state == "dispatching" || (op == "prioritize_outbox" && state != "not_sent") {
                    assert_eq!(initial, json!({"status":"review_required"}));
                    assert!(review(Some("fake")).is_err());
                    continue;
                }
                let revision = initial["revision"].as_str().unwrap();
                let status = if state == "not_sent" {
                    "unsent"
                } else {
                    "unknown"
                };
                assert_eq!(initial, json!({"status":status,"revision":revision}));
                let expired = hub.store().with(|c| {
                    let ctx = Context::desktop();
                    let item = hub.archive_review(c, &ctx, now()).unwrap();
                    review_revision(c, &ctx, &item, now() - TTL_MS - 1).unwrap()
                });
                assert_eq!(
                    review(Some(expired.as_str())).unwrap_err(),
                    "OC_ACTION_CONFLICT"
                );
                assert_eq!(review(Some(revision)).unwrap(), json!({"archived":true}));
                assert_eq!(review(None).unwrap(), json!({"status":"none"}));
                hub.store().with(|c|{
                    let kept:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM opencode_native_claims)",[],|r|r.get(0)).unwrap();
                    assert_eq!(kept,state!="not_sent" && matches!(op,"answer"|"decide"));
                    let count:i64=c.query_row("SELECT count(*) FROM write_audit WHERE action='archive_revoked' AND device_id='desktop'",[],|r|r.get(0)).unwrap();
                    assert_eq!(count,1);
                });
            }
        }
    }
}
