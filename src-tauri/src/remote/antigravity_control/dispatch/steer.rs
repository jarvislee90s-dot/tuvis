//! 插队授权只消费原行。原生引导与停止后发送共用回合锁，绝不互为重试。
use super::*;
use rusqlite::{params, Connection, Transaction, TransactionBehavior};

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Body {
    text: String,
    object_ids: Vec<String>,
}
pub(super) struct Selected {
    seq: i64,
    revision: i64,
    raw: String,
    digest: String,
    row: ledger::NewAction,
    body: Body,
    pub(super) delivery: uploads::Delivery,
    pub(super) native: bool,
}
impl Selected {
    pub(super) fn load(
        st: &RemoteState,
        rt: &Runtime,
        t: &Target,
        req: &ActionRequest,
    ) -> Result<Option<Self>, StatusCode> {
        let ActionRequest::Steer {
            item_id,
            revision,
            path,
            ..
        } = req
        else {
            return Ok(None);
        };
        let (_, sid, _, _) = req.identity();
        let (scope, view, _) = transport::binding(t, "", &[], false);
        let seq = item_id
            .split_once('.')
            .and_then(|x| x.0.parse::<i64>().ok())
            .filter(|n| *n > 0 && outbox::item_id(&scope, t, *n) == *item_id)
            .ok_or(STALE)?;
        let rev = revision.parse::<i64>().map_err(|_| STALE)?;
        if rev > i64::MAX - 8 {
            return Err(STALE);
        }
        let (raw,action,digest,fp,created_ms):(String,String,String,String,i64)=st.store.with(|c|c.query_row(
            "SELECT o.payload,o.action,h.request_digest,a.fingerprint,a.created_ms FROM agy_outbox o JOIN agy_actions a USING(device,host,action,scope)
             JOIN agy_http_actions h USING(device,host,action) JOIN agy_lanes l USING(host,scope)
             WHERE o.seq=?1 AND o.device=?2 AND o.host=?3 AND o.scope=?4 AND o.view_stamp=?5 AND a.session=?6 AND h.pairing=?7 AND l.revision=?8 AND a.view=?9 AND a.phase='queued' AND a.kind='send' AND length(CAST(o.payload AS BLOB))<=65536",
             params![seq,t.device,t.host,scope,outbox::stamp(t),sid,t.pairing as i64,rev,view],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))).map_err(|_|STALE)?;
        let body: Body = serde_json::from_str(&raw).map_err(|_| STALE)?;
        let ids = body
            .object_ids
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        if body.text.len() > 32768
            || ids.len() > 32
            || (!ids.is_empty() && !attachment_allowed(rt))
            || !["queue", "direct"].iter().any(|m| {
                ledger::digest(
                    "http-send",
                    &[
                        &t.device,
                        &t.pairing.to_string(),
                        &t.host,
                        sid,
                        &body.text,
                        &ledger::digest("objects", &ids),
                        m,
                    ],
                ) == digest
            })
        {
            return Err(STALE);
        }
        let delivery =
            uploads::Delivery::prepare(rt, st, t, &body.text, &body.object_ids, Some(&action))
                .map_err(|_| STALE)?;
        let row = ledger::NewAction {
            action,
            host: t.host.clone(),
            device: t.device.clone(),
            scope,
            view,
            session: sid.into(),
            fingerprint: fp,
            kind: "send".into(),
            phase: "queued".into(),
            created_ms,
            device_name: String::new(),
        };
        Ok(Some(Self {
            seq,
            revision: rev,
            raw,
            digest,
            row,
            body,
            delivery,
            native: path == "native",
        }))
    }
    fn valid(&self, c: &Connection, t: &Target, revision: i64) -> rusqlite::Result<bool> {
        let a = &self.row;
        Ok(self.delivery.matches(c,t,Some(&a.action)) && !ledger::send_in_flight(c,&t.host,&a.scope)? && c.query_row(
            "SELECT EXISTS(SELECT 1 FROM agy_outbox o JOIN agy_actions a USING(device,host,action,scope)
             JOIN agy_http_actions h USING(device,host,action) JOIN agy_lanes l USING(host,scope)
             WHERE o.seq=?1 AND o.device=?2 AND o.host=?3 AND o.scope=?4 AND o.view_stamp=?5 AND a.session=?6 AND h.pairing=?7 AND l.revision=?8 AND a.view=?9 AND a.phase='queued' AND a.kind='send' AND o.payload=?10 AND a.fingerprint=?11 AND o.action=?12 AND h.request_digest=?13 AND a.created_ms=?14
             AND NOT EXISTS(SELECT 1 FROM agy_relay r WHERE r.host=o.host AND r.scope=o.scope AND r.reason IS NOT NULL)
             AND NOT EXISTS(SELECT 1 FROM agy_steer j WHERE j.seq=o.seq AND j.stage IN ('interrupt','guiding')))",
             params![self.seq,t.device,t.host,a.scope,outbox::stamp(t),a.session,t.pairing as i64,revision,a.view,self.raw,a.fingerprint,a.action,self.digest,a.created_ms],|r|r.get::<_,bool>(0))?)
    }
    pub(super) fn freeze(
        &self,
        tx: &Transaction<'_>,
        t: &Target,
        action: &str,
    ) -> rusqlite::Result<bool> {
        if !self.valid(tx, t, self.revision)? {
            return Ok(false);
        }
        tx.execute("INSERT INTO agy_steer(device,host,action,source_action,seq,path,stage,revision) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",params![t.device,t.host,action,self.row.action,self.seq,if self.native{"native"}else{"afterStop"},if self.native{"guiding"}else{"interrupt"},self.revision+1])?;
        Ok(true)
    }
    pub(super) fn send(
        &self,
        st: &RemoteState,
        rt: &Runtime,
        cookie: &str,
        t: &Target,
        req: &ActionRequest,
        ticket: &runtime::DecisionTicket,
        initial: &Progress,
        witness: Option<&Witness>,
    ) -> Result<(), StatusCode> {
        let (host, sid, binding, action) = req.identity();
        #[cfg(test)]
        if let Some(hook) = rt
            .fixture
            .as_ref()
            .ok_or(STALE)?
            .stop
            .between
            .lock()
            .map_err(|_| BUSY)?
            .take()
        {
            hook()
        }
        let endpoint = provider(rt).ok_or(STALE)?;
        let p = endpoint.progress()?;
        let mut stopped = initial.clone();
        stopped.term = crate::session::TurnTermination::Aborted;
        if p != stopped
            || p.term != crate::session::TurnTermination::Aborted
            || p.turn != t.turn
            || p.order != t.order
            || p.source.as_ref() != Some(&Progress::source_for(t))
            || p.disconnected
            || p.running_child
            || p.pending
        {
            return Err(STALE);
        }
        let current = || {
            let now = observe(st, rt, cookie, host, sid, Purpose::Effect)?.ok_or(STALE)?;
            if now != *t
                || endpoint.progress()? != p
                || witness.is_some_and(|w|!endpoint.successor(&w.owner,t)
                    || !matches!(endpoint.link(&w.owner,t),Ok(Some(l)) if l.owner==w.owner && l.reference==w.reference))
                || !after_stop_proven(rt)?
                || rt.decision_ticket(sid, binding).as_ref() != Ok(ticket)
            {
                return Err(STALE);
            }
            Ok(now)
        };
        let a = &self.row;
        let token = rt.issue_view(sid, t.clone(), true, !self.body.object_ids.is_empty())?;
        let mut attempt = 0;
        let (fresh, permit) = loop {
            current()?;
            if rt.ticket(sid, &token).as_ref() != Ok(t) {
                return Err(STALE);
            }
            let permit = transport::Permit::take().ok_or(BUSY)?;
            #[cfg(test)]
            let _release = rt
                .fixture
                .as_ref()
                .unwrap()
                .stop
                .claim_busy
                .lock()
                .unwrap()
                .take()
                .map(|start| start());
            let mut missed = false;
            let fresh=rt.accept_turn(&st.store,&mut missed,|c|{
                let tx=Transaction::new_unchecked(c,TransactionBehavior::Immediate)?;
                let rev:Option<i64>=tx.query_row("SELECT revision FROM agy_steer WHERE device=?1 AND host=?2 AND action=?3 AND stage='ready'",(&t.device,host,action),|r|r.get(0)).optional()?;
                let Some(rev)=rev else{return Ok(None)};
                if Some(turn_stop::generation(&tx,host,&a.scope)?)!=ticket.turn_epoch.checked_add(1) || !self.valid(&tx,t,rev)?
                    || !tool_authorized(&tx)? || !rt.tool_granted(&tx,binding)?
                    || !pairing::device_valid_checked(&tx,cookie,chrono::Utc::now().timestamp_millis())?
                    || !ledger::granted(&tx,cookie,t.pairing as i64)?
                    || rt.decision_ticket(sid,binding).as_ref()!=Ok(ticket)
                {return Ok(None)}
                if !ledger::send_hold_allows_tx(&tx,a,&transport::hold_key(t),&t.peer.root)? {
                    return Ok(None);
                }
                ledger::checked(tx.execute("UPDATE agy_lanes SET waiting_device=?3,waiting_action=?4,revision=revision+1 WHERE host=?1 AND scope=?2 AND waiting_action IS NULL AND waiting_turn IS NULL",params![host,a.scope,t.device,a.action])?)?;
                tx.execute("UPDATE agy_steer SET stage='sending',revision=revision+1 WHERE device=?1 AND host=?2 AND action=?3",(&t.device,host,action))?;
                let mut fresh=transport::claim_queued(&tx,a,t,&self.body.text,&self.body.object_ids)?;
                fresh.seal_render(&self.body.text,&self.body.object_ids,&self.delivery.body)?;
                tx.commit()?;
                Ok(Some(fresh))
            }).map_err(|_|BUSY)?;
            #[cfg(test)]
            drop(_release);
            if !missed || attempt == 3 {
                break (fresh.ok_or(STALE)?, permit);
            }
            // 尚未进入认领事务。释放许可，仍用原决定票、原回合和原队列项复核。
            drop(permit);
            attempt += 1;
            rt.wait_for_registration(&st.store)?;
        };
        let job = transport::LaunchJob {
            target: t,
            session: sid,
            action: &a.action,
            body: &self.delivery.body,
            queue_only: false,
            receipt: receipt::Target {
                dir: endpoint.data_root(),
                root: &t.peer.root,
                form: ProcessForm::Cli,
                scope: &a.scope,
                view: &a.view,
            },
        };
        endpoint
            .execute(
                &Context {
                    delivery: &self.delivery,
                    st,
                    rt,
                    cookie,
                    token: &token,
                    relay: Some((&p, witness)),
                    steer: Some((binding, ticket)),
                },
                Some(permit),
                fresh,
                &job,
                &current,
            )
            .map_err(|_| BUSY)
    }
}

pub(super) fn finish(
    tx: &Transaction<'_>,
    key: ledger::ActionKey<'_>,
    immediate: bool,
    reference: &str,
) -> rusqlite::Result<bool> {
    let row:Option<(String,String,i64,i64)>=tx.query_row("SELECT stage,source_action,seq,revision FROM agy_steer WHERE device=?1 AND host=?2 AND action=?3",key,|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
    let Some((stage, source, seq, rev)) = row else {
        return Ok(false);
    };
    if stage == "guiding" {
        ledger::checked(tx.execute("UPDATE agy_actions SET phase='applied',native_ref=?4 WHERE device=?1 AND host=?2 AND action=?3 AND phase='queued' AND EXISTS(SELECT 1 FROM agy_outbox WHERE seq=?5 AND device=?1 AND host=?2 AND action=?3)",params![key.0,key.1,source,ledger::digest("guided-item",&[reference]),seq])?)?;
        // 空队列不再需要手动回合的接续条件，不触碰应用发送的真实等待和前驱证据。
        tx.execute("UPDATE agy_lanes AS l SET waiting_turn=NULL
            WHERE (host,scope) IN (SELECT host,scope FROM agy_actions WHERE device=?1 AND host=?2 AND action=?3)
            AND waiting_action IS NULL AND waiting_device IS NULL
            AND NOT EXISTS(SELECT 1 FROM agy_predecessor p WHERE p.host=l.host AND p.scope=l.scope)
            AND NOT EXISTS(SELECT 1 FROM agy_outbox o WHERE o.host=l.host AND o.scope=l.scope)", key)?;
        // 只冻结剩余队首，不构造自然结束。
        tx.execute(
            "INSERT INTO agy_stopped_queue(host,scope,through_seq)
          SELECT a.host,a.scope,max(o.seq) FROM agy_actions a JOIN agy_outbox o USING(host,scope)
          WHERE a.device=?1 AND a.host=?2 AND a.action=?3 GROUP BY a.host,a.scope
          ON CONFLICT(host,scope) DO UPDATE SET through_seq=excluded.through_seq,
          granted_seq=NULL,granted_turn=NULL,granted_device=NULL,granted_action=NULL",
            key,
        )?;
        tx.execute("INSERT OR IGNORE INTO agy_guided_queue(host,scope) SELECT host,scope FROM agy_actions WHERE device=?1 AND host=?2 AND action=?3",key)?;
        ledger::audit_phase(
            tx,
            (key.0, key.1, &source),
            "applied",
            chrono::Utc::now().timestamp_millis(),
        )?;
        tx.execute(
            "UPDATE agy_steer SET stage='guided' WHERE device=?1 AND host=?2 AND action=?3",
            key,
        )?;
        // 只释放已正式引导的互斥键。代际已在同事务更新，旧票与旧操作仍可只读核对。
        ledger::checked(tx.execute(
            "DELETE FROM agy_decision_locks WHERE device=?1 AND host=?2 AND action=?3
            AND kind='steer' AND phase='applied'",
            key,
        )?)?;
        return Ok(true);
    }
    let unchanged:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM agy_lanes JOIN agy_outbox USING(host,scope) WHERE seq=?1 AND revision=?2)",(seq,rev),|r|r.get(0))?;
    turn_stop::release_wait(tx, key)?;
    tx.execute("UPDATE agy_steer SET stage=?4,revision=(SELECT revision FROM agy_lanes JOIN agy_outbox USING(host,scope) WHERE seq=?5) WHERE device=?1 AND host=?2 AND action=?3",params![key.0,key.1,key.2,if unchanged && immediate{"ready"}else{"held"},seq])?;
    Ok(true)
}

fn after_stop_proven(rt: &Runtime) -> Result<bool, StatusCode> {
    #[cfg(test)]
    {
        Ok(rt.fixture.as_ref().ok_or(STALE)?.stop.path()? == Some("afterStop"))
    }
    #[cfg(not(test))]
    {
        let _ = rt;
        Ok(false)
    }
}

// 已认领后的最后一道队列检查。普通发送无对应插队阶段，仍沿既有契约核验。
pub(super) fn delivery_current(c: &Connection, t: &Target, action: &str) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT NOT EXISTS(
      SELECT 1 FROM agy_steer j JOIN agy_actions a
        ON a.host=j.host AND a.device=j.device AND a.action=j.source_action
      LEFT JOIN agy_lanes l ON l.host=a.host AND l.scope=a.scope
      LEFT JOIN agy_outbox o ON o.seq=j.seq
      WHERE j.device=?1 AND j.host=?2 AND j.source_action=?3 AND j.stage='sending'
      AND (j.revision IS NOT l.revision OR l.waiting_action IS NOT j.source_action
        OR l.waiting_device IS NOT j.device OR o.action IS NOT j.source_action
        OR o.device IS NOT j.device OR o.view_stamp IS NOT ?4))",
        params![t.device, t.host, action, outbox::stamp(t)],
        |r| r.get(0),
    )
}

pub(super) fn owns_ready(c: &Connection, key: ledger::ActionKey<'_>) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM agy_steer j JOIN agy_actions a USING(device,host,action)
        WHERE j.device=?1 AND j.host=?2 AND j.action=?3 AND j.stage='ready' AND a.phase='applied')",
        key,
        |r| r.get(0),
    )
}

// 未进入认领的原栈退出时，失效过渡阶段的队列页。已进入 sending 的动作不再退回。
pub(super) fn release_ready(c: &Connection, key: ledger::ActionKey<'_>) -> rusqlite::Result<()> {
    let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
    if tx.execute("UPDATE agy_steer SET stage='held' WHERE device=?1 AND host=?2 AND action=?3 AND stage='ready'",key)?==1 {
        tx.execute("UPDATE agy_lanes SET revision=revision+1 WHERE (host,scope) IN
            (SELECT host,scope FROM agy_actions WHERE device=?1 AND host=?2 AND action=?3)",key)?;
    }
    tx.commit()
}
