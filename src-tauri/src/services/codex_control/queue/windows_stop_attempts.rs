//! #239 专属接口。既有顺序 stop facts → 写许可 → DeviceStore → SQLite；
//! DB 闭包不 await/不调用原生系统。这里不通知 worker、不释放任何旧屏障。
//! T4 只在显式恢复已 commit 后通知原 FIFO 重新评估。
#![allow(dead_code)]
use super::ActionStore;
use crate::database::dao::codex_windows_stop_attempt as stop;
use crate::remote::codex_native_queue_reader::reader_client::{FreshStopPreProof, FreshStopProof};
type Result<T> = std::result::Result<T, stop::Refusal>;
impl ActionStore {
    fn with_stop239_read<T>(
        &self,
        f: impl FnOnce(&rusqlite::Connection) -> Result<T>,
    ) -> Result<T> {
        self.with(|c| Ok(f(c)))
            .map_err(|_| stop::Refusal::Unavailable)?
    }
    fn with_stop239_write<T>(
        &self,
        f: impl FnOnce(&rusqlite::Connection) -> Result<T>,
    ) -> Result<T> {
        let _stop = self.stop_facts_gate();
        let gate = self.uia_write_permit_gate();
        let _permit = gate.write().map_err(|_| stop::Refusal::Unavailable)?;
        self.with_stop239_read(f)
    }
    /// Invalidate the legacy question/Stop live fact *before* changing the
    /// dedicated hold, then publish the actual combined pause state read back
    /// under the same stop/permit/DeviceStore lock order. Failure keeps Unknown,
    /// not a previously cached Clear.
    fn with_stop239_hold_write<T>(
        &self,
        thread: &str,
        f: impl FnOnce(&rusqlite::Connection) -> Result<T>,
    ) -> Result<T> {
        let key = crate::services::codex_desktop_ipc::types::ThreadKey {
            host_id: "local".into(),
            thread_id: thread.into(),
        };
        let _stop = self.stop_facts_gate();
        let ticket = self.begin_stop_ticket(&key);
        let gate = self.uia_write_permit_gate();
        let Ok(permit) = gate.write() else {
            let _ = super::finish_stop_write::<()>(
                ticket,
                Err(super::StoreError::Database(
                    "stop permit unavailable".into(),
                )),
            );
            return Err(stop::Refusal::Unavailable);
        };
        let outcome = self.with(|c| {
            let result = f(c);
            let facts = (|| {
                let running =
                    super::dao::thread_stop_running_conn(c, thread).map_err(super::db_err)?;
                let persistent = super::dao::thread_has_stop_protection_conn(c, thread)
                    .map_err(super::db_err)?;
                Ok(((), running, persistent))
            })();
            Ok((result, facts))
        });
        // Match the established Stop write lock order: publish the fact after
        // returning the DeviceStore connection and permit, but while still
        // holding the shared stop_facts gate. Until then Updating denies.
        drop(permit);
        match outcome {
            Ok((result, facts)) => {
                // Don't discard an actually committed claim if readback fails.
                // The failed fact becomes Unknown and prevents legacy bypass.
                let _ = super::finish_stop_write(ticket, facts);
                result
            }
            Err(error) => {
                let _ = super::finish_stop_write::<()>(ticket, Err(error));
                Err(stop::Refusal::Unavailable)
            }
        }
    }
    pub(crate) fn read_pending_windows_stop(
        &self,
        host: &str,
        thread: &str,
    ) -> Result<Option<stop::Attempt>> {
        self.with_stop239_read(|c| stop::read_pending_attempt(c, host, thread))
    }
    pub(crate) fn read_windows_stop(&self, target: &stop::Target) -> Result<Option<stop::Attempt>> {
        self.with_stop239_read(|c| stop::read_attempt(c, target))
    }
    pub(crate) fn begin_windows_stop_attempt(
        &self,
        f: &stop::Frozen,
        pre: FreshStopPreProof,
        final_admit: impl FnOnce(stop::Commit<'_>) -> Result<()>,
    ) -> Result<stop::Begin> {
        if !f.dispatcher.is_this_process() {
            return Err(stop::Refusal::InvalidEvidence);
        }
        self.with_stop239_hold_write(&f.target.thread_id, |c| {
            stop::begin_with_fresh_pre(c, f, pre, final_admit)
        })
    }
    pub(crate) fn release_windows_stop_not_sent(&self, n: stop::NotSent) -> Result<()> {
        let thread = n.thread_id().to_owned();
        self.with_stop239_hold_write(&thread, |c| stop::release_known_not_sent(c, n))
    }
    pub(crate) fn record_windows_stop_dispatch(
        &self,
        k: &stop::AttemptRef,
        w: &stop::WorkerClaim,
        o: stop::DispatchObservation,
    ) -> Result<stop::Attempt> {
        self.with_stop239_write(|c| stop::record_dispatch(c, k, w, o))
    }
    pub(crate) fn finish_windows_stop_dispatch(
        &self,
        k: &stop::AttemptRef,
        w: &stop::Finished,
    ) -> Result<stop::Attempt> {
        self.with_stop239_write(|c| stop::mark_dispatch_finished(c, k, w))
    }
    pub(crate) fn record_windows_stop_terminal(
        &self,
        k: &stop::AttemptRef,
        p: FreshStopProof,
    ) -> Result<stop::Attempt> {
        self.with_stop239_write(|c| stop::record_terminal(c, k, p))
    }
    pub(crate) fn resume_verified_windows_stop(
        &self,
        k: &stop::AttemptRef,
        p: FreshStopProof,
        final_still_current: impl FnOnce(stop::Commit<'_>) -> Result<()>,
    ) -> Result<stop::Attempt> {
        self.with_stop239_hold_write(&k.target.thread_id, |c| {
            stop::resume_verified_attempt(c, k, p, final_still_current)
        })
    }
}

// The write permit and DeviceStore connection stay locked throughout each
// authenticated transaction, including auth recheck at the actual commit.
fn authorized(conn: &rusqlite::Connection, device: &str) -> Result<()> {
    if crate::remote::pairing::device_valid_checked(
        conn,
        device,
        chrono::Utc::now().timestamp_millis(),
    )? {
        Ok(())
    } else {
        Err(stop::Refusal::NotEligible)
    }
}

impl ActionStore {
    pub(crate) fn begin_windows_stop_authenticated(
        &self,
        device: &str,
        f: &stop::Frozen,
        pre: FreshStopPreProof,
        final_admit: impl FnOnce(stop::Commit<'_>) -> Result<()>,
    ) -> Result<stop::Begin> {
        if !f.dispatcher.is_this_process() {
            return Err(stop::Refusal::InvalidEvidence);
        }
        self.with_stop239_hold_write(&f.target.thread_id, |c| {
            authorized(c, device)?;
            stop::begin_with_fresh_pre(c, f, pre, |commit| {
                final_admit(Box::new(|| {
                    authorized(c, device)?;
                    commit()
                }))
            })
        })
    }

    pub(crate) fn finish_windows_stop_authenticated(
        &self,
        device: &str,
        k: &stop::AttemptRef,
        w: &stop::Finished,
        deadline: std::time::Instant,
    ) -> Result<stop::Attempt> {
        self.with_stop239_write(|c| {
            authorized(c, device)?;
            stop::mark_dispatch_finished_guarded(c, k, w, |commit| {
                authorized(c, device)?;
                if std::time::Instant::now() >= deadline {
                    return Err(stop::Refusal::NotEligible);
                }
                commit()
            })
        })
    }

    pub(crate) fn record_windows_stop_terminal_authenticated(
        &self,
        device: &str,
        k: &stop::AttemptRef,
        p: FreshStopProof,
    ) -> Result<stop::Attempt> {
        self.with_stop239_write(|c| {
            authorized(c, device)?;
            stop::record_terminal_guarded(c, k, p, |commit| {
                authorized(c, device)?;
                commit()
            })
        })
    }

    pub(crate) fn resume_windows_stop_authenticated(
        &self,
        device: &str,
        k: &stop::AttemptRef,
        p: FreshStopProof,
        commit_entered: &std::cell::Cell<bool>,
        final_still_current: impl FnOnce(stop::Commit<'_>) -> Result<()>,
    ) -> Result<stop::Attempt> {
        self.with_stop239_hold_write(&k.target.thread_id, |c| {
            authorized(c, device)?;
            stop::resume_verified_attempt_observed(c, k, p, commit_entered, |commit| {
                final_still_current(Box::new(|| {
                    authorized(c, device)?;
                    commit()
                }))
            })
        })
    }
}
