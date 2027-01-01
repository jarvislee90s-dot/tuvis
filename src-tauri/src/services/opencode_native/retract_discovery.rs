//! 仅补原生待发项的读面。列表装配与显式找回共用设备终验，
//! 不发布别窗动作、不向当前窗移交凭据，不代替原动作的恢复授权。
use super::*;
use crate::database::dao::opencode_actions;
use crate::services::opencode_native::types::{RetractBlock, RetractReviewItem};

fn stale() -> NativeError {
    NativeError::new(
        codes::OC_BINDING_STALE,
        "the native inbox observation is no longer current",
    )
}

impl NativeHub {
    fn read_retract_ledger<T>(
        &self,
        device: &str,
        read: impl FnOnce(&rusqlite::Connection, i64) -> rusqlite::Result<T>,
    ) -> Result<T, NativeError> {
        self.store()
            .try_with(|conn| {
                let tx = conn.unchecked_transaction().map_err(|_| read_busy())?;
                let now = chrono::Utc::now().timestamp_millis();
                if !crate::remote::pairing::device_valid_checked(&tx, device, now)
                    .map_err(|_| read_busy())?
                {
                    return Err(NativeError::new(
                        codes::OC_UNAUTHORIZED,
                        "device is no longer paired",
                    ));
                }
                read(&tx, now).map_err(|_| read_busy())
            })
            .ok_or_else(read_busy)?
    }

    /// 在发布之后只改交付副本。失去证据时保留可读正文，不把查不出当作没有屏障。
    pub(super) fn decorate_retracts(
        &self,
        view: &mut PublicNativeView,
        device: &str,
        target: &NativeTarget,
        verified: bool,
        receipt_available: bool,
    ) -> Result<(), NativeError> {
        if view.inbox.is_empty() {
            return Ok(());
        }
        let blocks = if verified {
            match self.read_retract_ledger(device, |conn, now| {
                opencode_actions::retract_blocks_conn(conn, target, device, now)
            }) {
                Ok(blocks) => Some(blocks),
                Err(e) if e.code == codes::OC_READ_BUSY => None,
                Err(e) => return Err(e),
            }
        } else {
            None
        };
        for item in &mut view.inbox {
            item.retract_block = match (&blocks, &item.object_revision) {
                (Some(blocks), Some(_)) => blocks.get(&item.id).copied(),
                _ => Some(RetractBlock::Unavailable),
            };
            item.retract_receipt_available =
                Some(verified && receipt_available && item.object_revision.is_some());
        }
        Ok(())
    }

    /// 用户显式找回。既要本设备曾看见该原项，也要同窗新鲜只读投影再次核实。
    /// 不调用正式 /view 的发布口，不把新读到的条目签作本设备点击凭据。
    pub(crate) async fn review_inbox_retract(
        &self,
        session: &Session,
        device: &str,
        identity: &str,
        token: &str,
        item: &str,
        revision: &str,
    ) -> Result<Vec<RetractReviewItem>, NativeError> {
        let epoch = self.inner.epoch();
        let key = (device.to_owned(), session.id.clone(), token.to_owned());
        let observed = || {
            self.inner
                .observed_revisions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&key)
                .is_some_and(|snapshot| {
                    !snapshot.capability_revision.is_empty()
                        && snapshot
                            .inbox_revisions
                            .get(item)
                            .is_some_and(|(rev, _)| rev == revision)
                })
        };
        if !observed() {
            return Err(stale());
        }
        let core = self
            .windows_readonly_core(
                session,
                Some(token),
                Some(identity),
                Some(device),
                false,
                None,
            )
            .await?;
        let facts = core.facts.ok_or_else(stale)?;
        if !facts
            .review_inbox?
            .iter()
            .any(|row| row.id == item && row.object_revision.as_deref() == Some(revision))
        {
            return Err(stale());
        }
        let items = self.read_retract_ledger(device, |conn, now| {
            opencode_actions::own_pending_retracts_conn(conn, &facts.target, device, now, item)
        })?;
        // 取账本时若经历了重新发布或来源退代，不能把迟到的结果交给新页。
        self.inner.ensure_epoch(epoch)?;
        if !observed() {
            return Err(stale());
        }
        Ok(items)
    }
}
