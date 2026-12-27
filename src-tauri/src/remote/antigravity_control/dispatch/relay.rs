//! 每轮先核对原动作，再尝试一次全局队首。观察、正式记录读取和执行都在事务外。
use super::*;
use crate::services::antigravity_control::queue::can_relay;
use ledger::RelayCandidate;
use rusqlite::{params, Connection, Transaction, TransactionBehavior};

pub(crate) fn sweep(st: &RemoteState, rt: &Runtime) {
    #[cfg(all(feature = "agy-r6-harness", debug_assertions, target_os = "macos"))]
    if !crate::r6_harness::flow::hold_sweep() {
        return;
    }
    crate::services::antigravity_control::transport::resume_settle_queue();
    // 生产提供者不承接原生队列接力（队列未取得准入），只做受控夹具下的接力扫描。
    let Some(endpoint) =
        provider(rt).filter(|p| p.queue_proven() || !p.requires_dev_authorization())
    else {
        return;
    };
    let lanes=st.store.with(|c|->rusqlite::Result<Vec<(String,String)>>{
        let mut stmt=c.prepare("SELECT host,scope FROM agy_lanes l WHERE waiting_action IS NOT NULL OR EXISTS(SELECT 1 FROM agy_outbox o WHERE o.host=l.host AND o.scope=l.scope)")?;
        let rows=stmt.query_map([],|r|Ok((r.get(0)?,r.get(1)?)))?;
        rows.collect()
    });
    let Ok(lanes) = lanes else { return };
    for (host, scope) in lanes {
        for _ in 0..2 {
            if rt.current().is_err() {
                return;
            }
            let Ok(Some(candidate)) = st.store.with(|c| ledger::relay_candidate(c, &host, &scope))
            else {
                break;
            };
            if !matches!(advance(st, rt, endpoint, &candidate), Ok(true)) {
                break;
            }
        }
    }
}

fn cookie(c: &Connection, x: &RelayCandidate) -> rusqlite::Result<Option<String>> {
    let mut stmt = c.prepare("SELECT id FROM remote_devices WHERE revoked=0")?;
    for id in stmt.query_map([], |r| r.get::<_, String>(0))? {
        let id = id?;
        if ledger::device_key(&id) == x.row.device
            && ledger::granted(c, &id, x.paired)?
            && pairing::device_valid_checked(c, &id, chrono::Utc::now().timestamp_millis())?
        {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

fn hold(
    st: &RemoteState,
    rt: &Runtime,
    x: &RelayCandidate,
    reason: &str,
) -> Result<bool, StatusCode> {
    let a = &x.row;
    rt.accept(&st.store,|c|{
        let tx=Transaction::new_unchecked(c,TransactionBehavior::Immediate)?;
        // 在途引导或中断后认领期间，不能把将要移走的条目写成旧阻断主人。
        if turn_stop::unsettled(&tx,&a.host,&a.scope)? ||
            ledger::relay_candidate(&tx,&a.host,&a.scope)?.as_ref()!=Some(x){return Ok(None)}
        if tx.execute("INSERT INTO agy_relay(host,scope,reason) VALUES(?1,?2,?3) ON CONFLICT(host,scope) DO UPDATE SET reason=excluded.reason,resume_seq=NULL WHERE reason IS NULL",params![a.host,a.scope,reason])?==1 {
            if !x.waiting {
                ledger::checked(tx.execute("INSERT INTO agy_hold_owner(host,scope,device,action,view_stamp)
                    SELECT host,scope,device,action,view_stamp FROM agy_outbox
                    WHERE host=?1 AND scope=?2 AND device=?3 AND action=?4 AND seq=?5",
                    params![a.host,a.scope,a.device,a.action,x.seq])?)?;
            }
            ledger::checked(tx.execute("UPDATE agy_lanes SET revision=revision+1 WHERE host=?1 AND scope=?2",(&a.host,&a.scope))?)?;
        }
        tx.commit()?;
        Ok(Some(()))
    }).map_err(|_|BUSY)?;
    Ok(false)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Draft {
    text: String,
    object_ids: Vec<String>,
}
fn draft(x: &RelayCandidate) -> Option<Draft> {
    let d: Draft = serde_json::from_str(x.payload.as_deref()?).ok()?;
    let a = &x.row;
    if d.object_ids.len() > 32
        || d.text.len() > 32768
        || !["queue", "direct"].iter().any(|kind| {
            ledger::digest(
                "http-send",
                &[
                    &a.device,
                    &x.paired.to_string(),
                    &a.host,
                    &a.session,
                    &d.text,
                    &ledger::digest(
                        "objects",
                        &d.object_ids.iter().map(String::as_str).collect::<Vec<_>>(),
                    ),
                    kind,
                ],
            ) == x.digest
        })
    {
        return None;
    }
    Some(d)
}

fn advance(
    st: &RemoteState,
    rt: &Runtime,
    endpoint: &dyn Provider,
    x: &RelayCandidate,
) -> Result<bool, StatusCode> {
    let a = &x.row;
    if !x.waiting && a.phase != "queued" {
        return Ok(false);
    }
    let Some(id) = st.store.with(|c| cookie(c, x)).map_err(|_| BUSY)? else {
        return hold(st, rt, x, "deviceRevoked");
    };
    let stopped = !x.waiting
        && st
            .store
            .with(|c| outbox::stopped_head(c, &a.host, &a.scope))
            .map_err(|_| BUSY)?;
    if !x.waiting && x.paused && !stopped {
        return Ok(false);
    }
    let t = match observe(st, rt, &id, &a.host, &a.session, Purpose::Background) {
        Ok(Some(t)) => t,
        Err(BUSY) => return Err(BUSY),
        _ => return hold(st, rt, x, "targetChanged"),
    };
    let (scope, view, _) = transport::binding(&t, "", &[], false);
    let authorized = st
        .store
        .with(|c| {
            c.query_row(
                "SELECT EXISTS(SELECT 1 FROM agy_reauthorized WHERE seq=?1 AND view=?2)",
                (x.seq, &view),
                |r| r.get::<_, bool>(0),
            )
        })
        .map_err(|_| BUSY)?;
    let original = x.waiting && st.store.with(|c| c.query_row(
        "SELECT EXISTS(SELECT 1 FROM agy_delivery_identity WHERE device=?1 AND host=?2 AND action=?3 AND physical=?4)",
        params![a.device,a.host,a.action,transport::physical(&t)],|r|r.get::<_,bool>(0))).map_err(|_|BUSY)?;
    if scope != a.scope
        || t.device != a.device
        || t.pairing as i64 != x.paired
        || (view != a.view && !original && (x.waiting || !authorized))
        || (!x.waiting && x.stamp.as_ref() != Some(&outbox::stamp(&t)))
    {
        return hold(st, rt, x, "targetChanged");
    }
    if !can_control(st)? {
        return hold(st, rt, x, "disabled");
    }
    let target = receipt::Target {
        dir: endpoint.data_root(),
        root: &t.peer.root,
        form: ProcessForm::Cli,
        scope: &scope,
        view: if x.waiting { &a.view } else { &view },
    };
    if x.waiting && a.phase != "applied" {
        if matches!(a.phase.as_str(), "unknown" | "accepted" | "dispatching") {
            let result = query(
                st, rt, &id, &a.device, t.pairing, &a.host, &a.session, &a.action,
            )?;
            return Ok(result.state == "applied");
        }
        return Ok(false);
    }
    let p = endpoint.progress()?;
    let queue = endpoint.queue_state(&t)?;
    if p.disconnected || t.turn.trim().is_empty() {
        return Ok(false);
    }
    let matched = p.turn == t.turn
        && p.order == t.order
        && p.source.as_ref() == Some(&Progress::source_for(&t));
    if !matched {
        return Ok(false);
    }
    let witness = if x.waiting {
        let Some(reference) = &x.native_ref else {
            return Ok(false);
        };
        Some(Witness {
            owner: receipt::owner((&a.device, &a.host, &a.action), &target),
            reference: reference.clone(),
            device: a.device.clone(),
            action: a.action.clone(),
        })
    } else if let Some(previous) = &x.previous {
        let Some(reference) = &previous.reference else {
            return Ok(false);
        };
        let prior = receipt::Target {
            dir: target.dir,
            root: target.root,
            form: target.form,
            scope: target.scope,
            view: &previous.view,
        };
        Some(Witness {
            owner: receipt::owner((&previous.device, &a.host, &previous.action), &prior),
            reference: reference.clone(),
            device: previous.device.clone(),
            action: previous.action.clone(),
        })
    } else {
        None
    };
    if x.waiting {
        let owner = receipt::owner((&a.device, &a.host, &a.action), &target);
        if !matched
            || p.owner.as_ref() != Some(&owner)
            || !endpoint.successor(&owner, &t)
            || endpoint.link(&owner, &t)?.is_none()
        {
            return Ok(false);
        }
        if x.turn.as_ref().is_some_and(|turn| turn != &p.turn) {
            return hold(st, rt, x, "turnConflict");
        }
    } else if queue.is_none() {
        return hold(st, rt, x, "queueUnavailable");
    }
    let idle = queue != Some(true) && !p.pending && !p.running_child;
    if !x.waiting && !idle {
        return Ok(false);
    }
    let ready = can_relay(
        p.term,
        matched && x.turn.as_ref() == Some(&p.turn),
        idle,
        // 暂停只挡新认领。已有动作仍按同一正式回合和回执核销，不产生派发许可。
        x.paused && !x.waiting && !stopped,
        false,
    );
    if !x.waiting && x.turn.is_some() && !ready {
        return Ok(false);
    }
    if !x.waiting && x.turn.is_none() {
        let resume = st
            .store
            .with(|c| {
                c.query_row(
                    "SELECT resume_seq FROM agy_relay WHERE host=?1 AND scope=?2 AND resume_turn=?3",
                    (&a.host, &scope,&t.turn),
                    |r| r.get::<_, Option<i64>>(0),
                )
                .optional()
            })
            .map_err(|_| BUSY)?
            .flatten();
        if resume.is_none() || resume != x.seq {
            return Ok(false);
        }
    }
    // 仅待重新授权的停后队列可单独核销手动回合，不准备投递，也不借此取得队首许可。
    let observe_only = stopped
        && st
            .store
            .with(|c| outbox::stop_gate(c, &t, &a.session))
            .map_err(|_| BUSY)?
            == outbox::StopGate::NeedsGrant;
    if observe_only && (!ready || witness.is_some() || p.owner.is_some()) {
        return Ok(false);
    }
    let mut prepared = None;
    if !x.waiting && !observe_only {
        let blocked = st
            .store
            .with(|c| {
                c.query_row(
                    "SELECT reason IS NOT NULL FROM agy_relay WHERE host=?1 AND scope=?2",
                    (&a.host, &scope),
                    |r| r.get::<_, bool>(0),
                )
                .optional()
            })
            .map_err(|_| BUSY)?
            .unwrap_or(false);
        if blocked {
            return Ok(false);
        }
        let Some(d) = draft(x) else {
            return hold(st, rt, x, "draftUnavailable");
        };
        if !d.object_ids.is_empty() && !attachment_allowed(rt) {
            return hold(st, rt, x, "draftUnavailable");
        }
        let Ok(delivery) =
            uploads::Delivery::prepare(rt, st, &t, &d.text, &d.object_ids, Some(&a.action))
        else {
            return hold(st, rt, x, "draftUnavailable");
        };
        if !d.object_ids.is_empty() && !attachment_allowed(rt)
            || transport::cli_args(&t.peer.root, &delivery.body).is_none()
        {
            return hold(st, rt, x, "draftUnavailable");
        }
        let Some(permit) = transport::Permit::take() else {
            return Ok(false);
        };
        let token = rt.issue_view(&a.session, t.clone(), true, !d.object_ids.is_empty())?;
        prepared = Some((d, permit, token, delivery));
    }
    let current = || {
        // 只登记已生效动作的后继回合时可以仍在运行，不借此放行下一项。
        let purpose = if x.waiting && !ready {
            Purpose::Background
        } else {
            Purpose::Effect
        };
        let now = observe(st, rt, &id, &a.host, &a.session, purpose)?.ok_or(STALE)?;
        if now != t || endpoint.progress()? != p || endpoint.queue_state(&t)? != queue {
            return Err(STALE);
        }
        Ok(now)
    };
    current()?;
    let guard = endpoint.guard(&t, queue)?;
    let progress = endpoint.progress_guard(&p, witness.as_ref())?;
    #[cfg(test)]
    if prepared.is_some() {
        if let Some(f) = rt
            .fixture
            .as_ref()
            .and_then(|f| f.before_claim.lock().unwrap().take())
        {
            f();
        }
    }
    #[cfg(test)]
    let decision = matching_pending(rt, &t)?;
    #[cfg(test)]
    if decision.as_ref().is_some_and(|p| p.is_some()) {
        return Ok(false);
    }
    let mut entered = false;
    let result=rt.accept(&st.store,|c|{
        entered=true;
        let tx=Transaction::new_unchecked(c,TransactionBehavior::Immediate)?;
        if ledger::relay_candidate(&tx,&a.host,&scope)?.as_ref()!=Some(x) || cookie(&tx,x)?.as_ref()!=Some(&id) || !tool_authorized(&tx)?{return Ok(None)}
        let (blocked,resume):(bool,Option<i64>)=tx.query_row("SELECT reason IS NOT NULL,resume_seq FROM agy_relay WHERE host=?1 AND scope=?2",(&a.host,&scope),|r|Ok((r.get(0)?,r.get(1)?))).optional()?.unwrap_or_default();
        // 停止登记与接力认领同事务串行，未知停止不能被自然结束或空闲覆盖。
        if blocked {
            // 原等待只有正式证据才能核销。暂时失去原卡或停用时留下的无主阻断只约束后继。
            if !x.waiting || !tx.query_row("SELECT EXISTS(SELECT 1 FROM agy_relay r
                WHERE r.host=?1 AND r.scope=?2 AND r.reason IN ('disabled','targetChanged')
                AND NOT EXISTS(SELECT 1 FROM agy_hold_owner o WHERE o.host=r.host AND o.scope=r.scope))",
                (&a.host,&scope),|r|r.get::<_,bool>(0))? {return Ok(None)}
            if ready {
                ledger::checked(tx.execute("UPDATE agy_relay SET reason=NULL,resume_seq=NULL,resume_turn=NULL
                    WHERE host=?1 AND scope=?2",(&a.host,&scope))?)?;
                if x.seq.is_some() {
                    ledger::checked(tx.execute("UPDATE agy_lanes SET paused=1 WHERE host=?1 AND scope=?2",(&a.host,&scope))?)?;
                    tx.execute("DELETE FROM agy_continuation WHERE host=?1 AND scope=?2",(&a.host,&scope))?;
                    tx.execute("DELETE FROM agy_reauthorized WHERE seq IN (SELECT seq FROM agy_outbox WHERE host=?1 AND scope=?2)",(&a.host,&scope))?;
                    tx.execute("UPDATE agy_stopped_queue SET granted_seq=NULL,granted_turn=NULL,granted_device=NULL,granted_action=NULL WHERE host=?1 AND scope=?2",(&a.host,&scope))?;
                }
            }
        }
        if !x.waiting {
            let gate=outbox::stop_gate(&tx,&t,&a.session)?;
            if observe_only {
                if gate!=outbox::StopGate::NeedsGrant || turn_stop::blocks_relay(&tx,&a.host,&scope,&p.turn)? {
                    return Ok(None)
                }
                consume(&tx,a,&p.turn)?;
                ledger::checked(tx.execute("UPDATE agy_lanes SET waiting_turn=NULL,revision=revision+1
                    WHERE host=?1 AND scope=?2 AND revision=?3 AND waiting_action IS NULL AND waiting_turn=?4",
                    params![a.host,scope,x.revision,p.turn])?)?;
                tx.commit()?;
                return Ok(Some(None))
            }
            if x.paused || !matches!(gate,outbox::StopGate::Open|outbox::StopGate::Granted){
                return Ok(None)
            }
        }
        // 只有结算后由队首设备明确签发的本轮恢复，才可越过已确认停止。
        let resumed = prepared.is_some() && !x.waiting && x.turn.is_none()
            && resume.is_some() && resume==x.seq && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM agy_relay WHERE host=?1 AND scope=?2 AND resume_turn=?3)",
                (&a.host,&scope,&p.turn),|r|r.get::<_,bool>(0))?;
        if turn_stop::blocks_relay(&tx,&a.host,&scope,&p.turn)? && !resumed {return Ok(None)}
        if resumed && turn_stop::unsettled(&tx,&a.host,&scope)? {return Ok(None)}
        if let Some(w)=&witness{if !w.valid(&tx,&a.host,&scope)?{return Ok(None)}}
        let key=(&a.host,&scope);
        let fresh=if let Some((d,_,token,delivery))=&prepared {
            if !delivery.matches(&tx,&t,Some(&a.action)) || (!d.object_ids.is_empty() && !attachment_allowed(rt)){return Ok(None)}
            if !ready && (x.turn.is_some() || resume.is_none() || resume!=x.seq){return Ok(None)}
            if rt.ticket(&a.session,token).as_ref()!=Ok(&t){return Ok(None)}
            if !outbox::continuation_allowed(&tx,&a.host,&scope)? {return Ok(None)}
            if ready {consume(&tx,a,&p.turn)?;}
            ledger::checked(tx.execute("UPDATE agy_lanes SET waiting_turn=NULL WHERE host=?1 AND scope=?2 AND revision=?3",params![a.host,scope,x.revision])?)?;
            if claim_head(&tx,&a.host,&scope,x.revision)?!=x.seq{return Ok(None)}
            let mut claimed=a.clone();
            if view!=a.view{
                ledger::checked(tx.execute("UPDATE agy_actions SET view=?1 WHERE host=?2 AND device=?3 AND action=?4 AND phase='queued' AND EXISTS(SELECT 1 FROM agy_reauthorized WHERE seq=?5 AND view=?1)",params![view,a.host,a.device,a.action,x.seq])?)?;
                claimed.view=view.clone();
            }
            if !ledger::send_hold_allows_tx(&tx,&claimed,&transport::hold_key(&t),&t.peer.root)? {
                return Ok(None);
            }
            tx.execute("DELETE FROM agy_continuation WHERE host=?1 AND scope=?2",key)?;
            tx.execute("DELETE FROM agy_relay WHERE host=?1 AND scope=?2",key)?;
            tx.execute("DELETE FROM agy_predecessor WHERE host=?1 AND scope=?2",key)?;
            let mut fresh=transport::claim_queued(&tx,&claimed,&t,&d.text,&d.object_ids)?;
            fresh.seal_render(&d.text,&d.object_ids,&delivery.body)?;
            Some(fresh)
        }else{
            if !ready {
                if x.turn.is_some(){return Ok(None)}
                ledger::checked(tx.execute("UPDATE agy_lanes SET waiting_turn=?3,revision=revision+1 WHERE host=?1 AND scope=?2",params![a.host,scope,p.turn])?)?;
            }else{
                // 无后继时也要核销原动作。存在队首则保留同一等待回合，重新核验它的设备。
                let confirmed_jump=outbox::stopped_head(&tx,&a.host,&scope)? && tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM agy_steer j JOIN agy_actions d USING(device,host,action)
                       WHERE j.device=?1 AND j.host=?2 AND j.source_action=?3 AND d.scope=?4
                         AND j.stage='sending' AND j.path='afterStop' AND d.phase='applied')",
                    params![a.device,a.host,a.action,scope],|r|r.get::<_,bool>(0))?;
                // B 已有自己的正式输入和完成证据。只核销 B，不把 A/C 转成已授权后继。
                if x.seq.is_none() || confirmed_jump {consume(&tx,a,&p.turn)?;}
                else{
                    ledger::checked(tx.execute("INSERT INTO agy_predecessor(host,scope,device,action) VALUES(?1,?2,?3,?4)",params![a.host,scope,a.device,a.action])?)?;
                }
                ledger::checked(tx.execute("UPDATE agy_lanes SET waiting_action=NULL,waiting_device=NULL,waiting_turn=?3,revision=revision+1 WHERE host=?1 AND scope=?2",params![a.host,scope,x.seq.filter(|_|!confirmed_jump).map(|_|&p.turn)])?)?;
            }
            None
        };
        tx.commit()?;
        Ok(Some(fresh))
    }).map_err(|_|BUSY)?;
    #[cfg(test)]
    drop(decision);
    drop(progress);
    drop(guard);
    // 仅在从未进入认领事务时，释放全部守卫和未使用许可后有界等库。
    // 外层 sweep 的下一次尝试会重读队首、授权、原回合及进度。已经认领的动作不走此分支。
    if !entered {
        drop(prepared);
        rt.wait_for_registration(&st.store)?;
        return Ok(true);
    }
    match (result, prepared) {
        (Some(Some(fresh)), Some((_, permit, token, delivery))) => {
            let job = transport::LaunchJob {
                target: &t,
                session: &a.session,
                action: &a.action,
                body: &delivery.body,
                queue_only: false,
                receipt: target,
            };
            endpoint
                .execute(
                    &Context {
                        delivery: &delivery,
                        st,
                        rt,
                        cookie: &id,
                        token: &token,
                        relay: Some((&p, witness.as_ref())),
                        steer: None,
                    },
                    Some(permit),
                    fresh,
                    &job,
                    &current,
                )
                .map_err(|_| BUSY)?;
            Ok(false)
        }
        (Some(None), None) => {
            rt.wake();
            Ok(true)
        }
        _ => Ok(false),
    }
}
fn consume(tx: &Transaction<'_>, a: &ledger::NewAction, turn: &str) -> rusqlite::Result<()> {
    ledger::checked(tx.execute(
        "INSERT OR IGNORE INTO agy_consumed(host,scope,turn) VALUES(?1,?2,?3)",
        (&a.host, &a.scope, turn),
    )?)
}

/// 只能在调用方的 IMMEDIATE 事务里使用。绝不筛掉不可领取的前项。
fn claim_head(
    c: &Connection,
    host: &str,
    scope: &str,
    expected_rev: i64,
) -> rusqlite::Result<Option<i64>> {
    if c.is_autocommit() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let Some(x) = ledger::relay_candidate(c, host, scope)? else {
        return Ok(None);
    };
    if x.revision != expected_rev
        || x.waiting
        || x.paused
        || x.turn.is_some()
        || x.row.phase != "queued"
    {
        return Ok(None);
    }
    ledger::checked(c.execute("UPDATE agy_lanes SET waiting_action=?3,waiting_device=?4,revision=revision+1 WHERE host=?1 AND scope=?2 AND revision=?5 AND waiting_action IS NULL AND waiting_turn IS NULL AND paused=0",
        params![host,scope,x.row.action,x.row.device,expected_rev])?)?;
    Ok(x.seq)
}
