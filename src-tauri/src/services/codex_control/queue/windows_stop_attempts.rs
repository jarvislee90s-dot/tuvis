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
        self.with_stop239_write(|c| stop::begin_with_fresh_pre(c, f, pre, final_admit))
    }
    pub(crate) fn release_windows_stop_not_sent(&self, n: stop::NotSent) -> Result<()> {
        self.with_stop239_write(|c| stop::release_known_not_sent(c, n))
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
        self.with_stop239_write(|c| stop::resume_verified_attempt(c, k, p, final_still_current))
    }
}
