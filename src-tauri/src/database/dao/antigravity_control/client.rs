//! 资源单槽独立于业务等待和人工核销。未消费的授权只能由原 Fresh 或主实例恢复作废。
use super::{checked, digest, NewAction};
use rusqlite::{params, Connection, OptionalExtension, Result, Transaction, TransactionBehavior};

pub(super) fn init(c: &Connection) -> Result<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS agy_client_lease(
        slot INTEGER PRIMARY KEY CHECK(slot=1), generation TEXT NOT NULL UNIQUE,
        device TEXT NOT NULL, host TEXT NOT NULL, action TEXT NOT NULL, physical TEXT NOT NULL,
        pairing TEXT NOT NULL, listener TEXT NOT NULL, settings TEXT NOT NULL, image BLOB NOT NULL,
        phase TEXT NOT NULL CHECK(phase IN ('prepared','launching','running','declined')),
        consumed INTEGER NOT NULL DEFAULT 0 CHECK(consumed IN (0,1)),
        proof TEXT, supervisor INTEGER, supervisor_birth INTEGER, pid INTEGER, born INTEGER,
        created_ms INTEGER NOT NULL, started_ms INTEGER, stopped INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE IF NOT EXISTS agy_client_history(
        generation TEXT PRIMARY KEY, device TEXT NOT NULL, host TEXT NOT NULL, action TEXT NOT NULL,
        physical TEXT NOT NULL, verdict TEXT NOT NULL, pid INTEGER, born INTEGER,
        started_ms INTEGER, stopped INTEGER NOT NULL, elapsed_ms INTEGER, peak_kib INTEGER);
        CREATE TRIGGER IF NOT EXISTS agy_client_no_false_abort BEFORE UPDATE OF phase ON agy_actions
        WHEN NEW.phase='notSent' AND EXISTS(SELECT 1 FROM agy_client_lease WHERE device=NEW.device
          AND host=NEW.host AND action=NEW.action AND consumed=1 AND phase<>'declined')
        BEGIN SELECT RAISE(ABORT,'client outcome pending'); END;",
    )
}

pub(crate) fn busy(c: &Connection) -> Result<bool> {
    c.query_row("SELECT EXISTS(SELECT 1 FROM agy_client_lease)", [], |r| {
        r.get(0)
    })
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Lease {
    pub generation: String,
    pub device: String,
    pub host: String,
    pub action: String,
    pub physical: String,
}

type ClientVerdict = (String, Option<u64>, Option<u64>, bool);
type CurrentLease = (Lease, Option<u32>, Option<u64>, bool);

impl Lease {
    pub(crate) fn reserve(
        tx: &Transaction<'_>,
        a: &NewAction,
        t: &crate::services::antigravity_control::evidence::Target,
        physical: String,
    ) -> Result<Self> {
        let generation = digest(
            "client-generation",
            &[&rand::random::<u128>().to_string(), &a.fingerprint],
        );
        checked(tx.execute("INSERT INTO agy_client_lease(slot,generation,device,host,action,physical,pairing,listener,settings,image,phase,created_ms)
            VALUES(1,?1,?2,?3,?4,?5,?6,?7,?8,?9,'prepared',?10)",
            params![generation,a.device,a.host,a.action,physical,t.pairing.to_string(),t.listener.to_string(),t.settings.to_string(),t.program,a.created_ms])?)?;
        Ok(Self {
            generation,
            device: a.device.clone(),
            host: a.host.clone(),
            action: a.action.clone(),
            physical,
        })
    }
    pub(crate) fn arm(
        &self,
        tx: &Transaction<'_>,
        proof: &str,
        supervisor: u32,
        birth: u64,
    ) -> Result<bool> {
        Ok(tx.execute("UPDATE agy_client_lease SET phase='launching',proof=?6,supervisor=?7,supervisor_birth=?8
          WHERE slot=1 AND generation=?1 AND device=?2 AND host=?3 AND action=?4 AND physical=?5 AND phase='prepared'
          AND consumed=0 AND EXISTS(SELECT 1 FROM agy_delivery_identity WHERE device=?2 AND host=?3 AND action=?4
          AND physical=?5 AND tool_epoch=(SELECT generation FROM agy_tool_epoch WHERE slot=1))",
          params![self.generation,self.device,self.host,self.action,self.physical,proof,supervisor,as_sql(birth)?])?==1)
    }
    pub(crate) fn consume(
        &self,
        c: &Connection,
        proof: &str,
        birth: u64,
        program: &[u8; 32],
        device_row: i64,
    ) -> Result<bool> {
        let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
        // 不传递 cookie。父方原连接选定设备行，消费仍须命中本代设备、授权和当前主机。
        let allowed: bool = tx.query_row(
            "SELECT EXISTS(
            SELECT 1 FROM agy_client_lease l JOIN remote_devices d ON d.rowid=?1
            LEFT JOIN agy_authorizations g ON g.device=l.device AND g.original=d.first_paired_at
            WHERE l.generation=?2 AND l.device=?3 AND d.revoked=0 AND d.last_seen_at>=?4
              AND CAST(coalesce(g.grant_id,d.first_paired_at) AS TEXT)=l.pairing
              AND NOT EXISTS(SELECT 1 FROM agy_pair_hold WHERE device=l.device)
              AND EXISTS(SELECT 1 FROM settings WHERE key='remote.host_id' AND value=l.host))",
            params![
                device_row,
                self.generation,
                self.device,
                chrono::Utc::now().timestamp_millis() - crate::remote::pairing::DEVICE_TTL_MS
            ],
            |r| r.get(0),
        )?;
        if !allowed
            || !matches!(
                crate::services::antigravity_cli_setup::read_intent(&tx),
                Ok(None | Some(true))
            )
        {
            return Ok(false);
        }
        let session:Option<String>=tx.query_row("SELECT a.session FROM agy_actions a JOIN agy_send_holds h USING(device,host,action,scope,view)
          JOIN agy_delivery_identity i USING(device,host,action)
          WHERE a.device=?1 AND a.host=?2 AND a.action=?3 AND a.phase='dispatching' AND a.reason='awaitingSubmit'
          AND a.kind='send' AND i.physical=?4 AND i.tool_epoch=(SELECT generation FROM agy_tool_epoch WHERE slot=1)
          AND EXISTS(SELECT 1 FROM agent_tools WHERE id='antigravity' AND enabled=1)
          AND EXISTS(SELECT 1 FROM agy_recovery WHERE slot=1 AND ready=1)",
          params![self.device,self.host,self.action,self.physical],|r|r.get(0)).optional()?;
        let Some(session) = session else {
            return Ok(false);
        };
        if !crate::services::antigravity_cli_setup::dev_authorized(
            &tx,
            &self.device,
            &self.host,
            &session,
        ) || crate::database::dao::board_hidden::is_hidden_conn(&tx, &session)?
        {
            return Ok(false);
        }
        checked(tx.execute("UPDATE agy_client_lease SET consumed=1,started_ms=?9 WHERE slot=1 AND generation=?1 AND device=?2 AND host=?3 AND action=?4
          AND physical=?5 AND phase='launching' AND consumed=0 AND proof=?6 AND supervisor=?7 AND supervisor_birth=?8
          AND image=?10 AND listener=(SELECT owner FROM agy_listener WHERE slot=1)",
          params![self.generation,self.device,self.host,self.action,self.physical,proof,std::process::id(),as_sql(birth)?,chrono::Utc::now().timestamp_millis(),program])?)?;
        tx.commit()?;
        Ok(true)
    }
    pub(crate) fn running(&self, c: &Connection, pid: u32, born: u64) -> Result<()> {
        checked(c.execute("UPDATE agy_client_lease SET phase='running',pid=?6,born=?7 WHERE slot=1 AND generation=?1 AND device=?2 AND host=?3 AND action=?4 AND physical=?5 AND phase='launching' AND consumed=1 AND supervisor=?8",
          params![self.generation,self.device,self.host,self.action,self.physical,pid,as_sql(born)?,std::process::id()])?)
    }
    pub(crate) fn decline(&self, c: &Connection) -> Result<()> {
        checked(c.execute("UPDATE agy_client_lease SET phase='declined' WHERE slot=1 AND generation=?1 AND device=?2 AND host=?3 AND action=?4 AND physical=?5 AND phase='launching' AND supervisor=?6",
          params![self.generation,self.device,self.host,self.action,self.physical,std::process::id()])?)
    }
    /// 原监督者确证未创建，迟于应用转入 unknown 时仍按全身份原子收敛。
    pub(crate) fn reconcile_declined(&self, c: &Connection) -> Result<bool> {
        let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
        let done = self.reconcile_declined_tx(&tx)?;
        tx.commit()?;
        Ok(done)
    }
    /// 只用于原进程句柄已确认监督角色退出、控制通道已关闭的路径。
    pub(crate) fn reconcile_owner_exited(&self, c: &Connection) -> Result<bool> {
        let tx = Transaction::new_unchecked(c, TransactionBehavior::Immediate)?;
        let done = self.reconcile_retired_tx(&tx)?;
        tx.commit()?;
        Ok(done)
    }
    /// 主实例恢复先撤掉旧监听，再在同一恢复事务内收敛。已消费记录仍须正面证明。
    pub(super) fn reconcile_retired_tx(&self, tx: &Transaction<'_>) -> Result<bool> {
        self.reconcile_not_created(tx, true)
    }
    pub(super) fn reconcile_declined_tx(&self, tx: &Transaction<'_>) -> Result<bool> {
        self.reconcile_not_created(tx, false)
    }
    fn reconcile_not_created(&self, tx: &Transaction<'_>, retired: bool) -> Result<bool> {
        let key = (
            self.device.as_str(),
            self.host.as_str(),
            self.action.as_str(),
        );
        let state:Option<(String,Option<String>)>=tx.query_row("SELECT a.phase,a.reason FROM agy_client_lease l JOIN agy_actions a USING(device,host,action) WHERE l.generation=?1 AND l.device=?2 AND l.host=?3 AND l.action=?4 AND l.physical=?5 AND (l.phase='declined' OR (?6 AND l.phase='launching' AND l.consumed=0)) AND a.kind='send' AND a.native_ref IS NULL",
          params![self.generation,self.device,self.host,self.action,self.physical,retired],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        let Some((phase, reason)) = state else {
            return Ok(false);
        };
        if !matches!(phase.as_str(), "unknown" | "observed" | "notSent") {
            return Ok(false);
        }
        checked(self.complete(tx, "notCreated", None, None, false)? as usize)?;
        if phase != "notSent"
            && !matches!(
                reason.as_deref(),
                Some("manualNotObserved" | "manualConfirm")
            )
        {
            checked(tx.execute("UPDATE agy_actions SET phase='notSent',reason='spawn_failed' WHERE device=?1 AND host=?2 AND action=?3 AND phase IN ('unknown','observed') AND native_ref IS NULL",key)?)?;
            super::audit_with_reason(
                tx,
                key,
                "notSent",
                chrono::Utc::now().timestamp_millis(),
                Some("spawn_failed"),
            )?;
        }
        crate::remote::antigravity_control::outbox::release_waiting(
            tx,
            &self.device,
            &self.host,
            &self.action,
        )?;
        Ok(true)
    }
    pub(crate) fn complete(
        &self,
        tx: &Transaction<'_>,
        verdict: &str,
        elapsed: Option<u64>,
        peak: Option<u64>,
        stopped: bool,
    ) -> Result<bool> {
        let n=tx.execute("INSERT INTO agy_client_history(generation,device,host,action,physical,verdict,pid,born,started_ms,stopped,elapsed_ms,peak_kib)
           SELECT generation,device,host,action,physical,?6,pid,born,started_ms,?7,?8,?9 FROM agy_client_lease
           WHERE slot=1 AND generation=?1 AND device=?2 AND host=?3 AND action=?4 AND physical=?5 AND
           ((?6='notCreated' AND (consumed=0 OR phase='declined')) OR
           (?6 IN ('natural','terminated','exitObserved') AND phase IN ('running','launching') AND consumed=1))",
           params![self.generation,self.device,self.host,self.action,self.physical,verdict,stopped,elapsed.map(as_sql).transpose()?,peak.map(as_sql).transpose()?])?;
        if n == 0 {
            // 旧代回包与不适用的结论只读；仍匹配本次结算却没有写入，禁止把吞行当作已完成。
            if let Some((active, _, _, safe)) = current(tx)? {
                if active.generation == self.generation
                    && active.device == self.device
                    && active.host == self.host
                    && active.action == self.action
                    && active.physical == self.physical
                    && safe == (verdict == "notCreated")
                {
                    return Err(rusqlite::Error::QueryReturnedNoRows);
                }
            }
            return Ok(false);
        }
        checked(tx.execute("DELETE FROM agy_client_lease WHERE slot=1 AND generation=?1 AND device=?2 AND host=?3 AND action=?4 AND physical=?5",
           params![self.generation,self.device,self.host,self.action,self.physical])?)?;
        tx.execute("DELETE FROM agy_client_history WHERE rowid IN (SELECT rowid FROM agy_client_history ORDER BY rowid DESC LIMIT -1 OFFSET 128)",[])?;
        Ok(true)
    }
    pub(crate) fn verdict(&self, c: &Connection) -> Result<Option<ClientVerdict>> {
        c.query_row("SELECT verdict,elapsed_ms,peak_kib,stopped FROM agy_client_history WHERE generation=?1 AND device=?2 AND host=?3 AND action=?4 AND physical=?5",
           params![self.generation,self.device,self.host,self.action,self.physical],|r|Ok((r.get(0)?,unsigned(r,1)?,unsigned(r,2)?,r.get(3)?))).optional()
    }
}
pub(crate) fn current(c: &Connection) -> Result<Option<CurrentLease>> {
    c.query_row("SELECT generation,device,host,action,physical,pid,born,consumed=0 OR phase='declined' FROM agy_client_lease WHERE slot=1",[],|r|Ok((Lease{generation:r.get(0)?,device:r.get(1)?,host:r.get(2)?,action:r.get(3)?,physical:r.get(4)?},r.get(5)?,unsigned(r,6)?,r.get(7)?))).optional()
}

fn as_sql(n: u64) -> Result<i64> {
    n.try_into().map_err(|_| rusqlite::Error::InvalidQuery)
}
fn unsigned(r: &rusqlite::Row<'_>, i: usize) -> Result<Option<u64>> {
    r.get::<_, Option<i64>>(i)?
        .map(|v| {
            v.try_into()
                .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(i, v))
        })
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::antigravity_control::{evidence, transport};
    fn register(c: &Connection, id: &str, root: &str) -> Result<Lease> {
        let mut t = evidence::fixture_target();
        t.peer.root = root.into();
        t.device = super::super::device_key(id);
        let (scope, view, fingerprint) = transport::binding(&t, "body", &[], false);
        let a = NewAction {
            device: t.device.clone(),
            device_name: "device".into(),
            host: t.host.clone(),
            action: id.into(),
            session: "shadow".into(),
            scope,
            view,
            kind: "send".into(),
            fingerprint,
            phase: "reserved".into(),
            created_ms: 1,
        };
        let _fresh = transport::reserve_direct(c, &a, &t)?
            .map_err(|_| rusqlite::Error::QueryReturnedNoRows)?;
        Ok(current(c)?.unwrap().0)
    }
    #[test]
    fn agy_r6_t13_fix2_restart_retired() -> Result<()> {
        for consumed in [false, true] {
            let c = Connection::open_in_memory()?;
            crate::database::schema::init(&c)?;
            let old = register(&c, "first", "root-a")?;
            c.execute(
                "UPDATE agy_actions SET phase='unknown',reason='spawn_uncertain'",
                [],
            )?;
            c.execute(
                "UPDATE agy_client_lease SET phase='launching',consumed=?1",
                [consumed],
            )?;
            assert!(!old.reconcile_declined(&c)?);
            assert!(super::super::primary_start(&c)?);
            assert!(super::super::primary_start(&c)?);
            assert_eq!(busy(&c)?, consumed);
            if consumed {
                assert!(!old.reconcile_owner_exited(&c)?);
                assert!(old.verdict(&c)?.is_none());
                assert!(register(&c, "blocked", "root-b").is_err());
            } else {
                assert_eq!(old.verdict(&c)?.unwrap().0, "notCreated");
                assert_eq!(
                    super::super::phase(&c, (&old.device, &old.host, &old.action))?,
                    "notSent"
                );
                let next = register(&c, "second", "root-b")?;
                assert!(!old.reconcile_owner_exited(&c)?);
                assert_eq!(current(&c)?.unwrap().0.generation, next.generation);
            }
        }
        Ok(())
    }
    #[test]
    fn agy_r6_t13_02_lost_owner_no_release() -> Result<()> {
        let c = Connection::open_in_memory()?;
        crate::database::schema::init(&c)?;
        let old = register(&c, "first", "root-a")?;
        c.execute_batch(
            "UPDATE agy_actions SET phase='dispatching',reason='awaitingSubmit';
            UPDATE agy_client_lease SET phase='launching',consumed=1;",
        )?;
        assert!(c
            .execute("UPDATE agy_actions SET phase='notSent'", [])
            .is_err());
        assert!(super::super::primary_start(&c)?);
        assert_eq!(
            super::super::phase(&c, (&old.device, &old.host, &old.action))?,
            "unknown"
        );
        c.execute("UPDATE agy_actions SET reason='manualNotObserved'", [])?;
        assert!(busy(&c)?);
        assert!(register(&c, "second", "root-b").is_err());
        assert_eq!(
            c.query_row("SELECT COUNT(*) FROM agy_actions", [], |r| r
                .get::<_, i64>(0))?,
            1
        );
        let tx = c.unchecked_transaction()?;
        assert!(!old.complete(&tx, "notCreated", None, None, false)?);
        tx.execute_batch("CREATE TEMP TRIGGER missing BEFORE INSERT ON agy_client_history BEGIN SELECT RAISE(IGNORE); END;")?;
        assert!(old
            .complete(&tx, "natural", Some(100), None, false)
            .is_err());
        assert!(busy(&tx)?);
        tx.execute_batch("DROP TRIGGER missing;")?;
        assert!(old.complete(&tx, "natural", Some(100), None, false)?);
        tx.commit()?;
        let new = register(&c, "second", "root-b")?;
        let tx = c.unchecked_transaction()?;
        assert!(!old.complete(&tx, "natural", Some(900), None, false)?);
        assert_eq!(current(&tx)?.unwrap().0.generation, new.generation);
        assert!(new.complete(&tx, "notCreated", None, None, false)?);
        tx.commit()
    }
}
