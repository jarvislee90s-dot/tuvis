use super::super::{
    command::{PreparedResult, PreparedSend},
    types::{
        ActionContext, ActionReceipt, BoundTarget, HeldQueueChoice, SessionView, TargetKey, ZResult,
    },
};
use futures::future::BoxFuture;
use std::{sync::Arc, time::Duration};
use tokio::sync::Mutex;

pub(crate) struct BoundQueueSession {
    pub target: BoundTarget,
    pub view: SessionView,
}
pub(crate) trait QueueHostPort: Send + Sync {
    fn publish_queue_change(&self, _session_id: &str) {}
    fn session_lock(&self, key: &TargetKey) -> Arc<Mutex<()>>;
    fn enqueue_snapshot(&self, _key: &TargetKey) -> Option<SessionView> {
        None
    }
    fn activation_epoch(&self) -> Option<u64> {
        None
    }
    fn read<'a>(
        &'a self,
        key: &'a TargetKey,
        timeout: Duration,
    ) -> BoxFuture<'a, ZResult<BoundQueueSession>>;
    fn refresh_target<'a>(
        &'a self,
        _key: &'a TargetKey,
        _timeout: Duration,
    ) -> BoxFuture<'a, ZResult<BoundTarget>> {
        Box::pin(async {
            Err(super::super::types::ZcodeError::of(
                super::super::types::codes::NOT_READY,
            ))
        })
    }
    fn activate<'a>(
        &'a self,
        _key: &'a TargetKey,
        _timeout: Duration,
    ) -> BoxFuture<'a, ZResult<()>> {
        Box::pin(async {
            Err(super::super::types::ZcodeError::of(
                super::super::types::codes::NOT_READY,
            ))
        })
    }
    fn send_prepared<'a>(
        &'a self,
        ctx: &'a ActionContext,
        target: &'a BoundTarget,
        body: &'a PreparedSend,
        held: Option<&'a HeldQueueChoice>,
    ) -> BoxFuture<'a, PreparedResult<ActionReceipt>>;
    /// 插队发送：把动作前已核验的官方队列身份带到发送端口的**最终写帧前**复核。
    ///
    /// 默认退化为 [`Self::send_prepared`]（仅记录调用的测试 fake 没有队列管道）；
    /// 生产 [`super::super::hub::ZcodeHub`] 覆写为真正把期待值交给
    /// `execute_prepared_send` 的新鲜视图复核，失配按既有 BeforeWrite 收口（零
    /// send 帧）。手动/自动排水发送继续走 [`Self::send_prepared`]，契约不变。
    ///
    /// `deadline` 是本次插队事务的**预算终点**。生产实现在阻塞性新鲜目标刷新
    /// 返回之后、真正派发之前复核它：超预算按「确证零写」收口。`prioritize()`
    /// 的 `timeout_at` 只让调用方返回，detached worker 仍会继续运行——预算必须
    /// 在写帧边界由 worker 自己守住，否则超时后仍会写出 stop/send。
    fn send_prepared_priority<'a>(
        &'a self,
        ctx: &'a ActionContext,
        target: &'a BoundTarget,
        body: &'a PreparedSend,
        held: Option<&'a HeldQueueChoice>,
        _expected_queue: &'a super::types::PriorityQueueExpectation,
        _send_state: (bool, tokio::time::Instant),
    ) -> BoxFuture<'a, PreparedResult<ActionReceipt>> {
        self.send_prepared(ctx, target, body, held)
    }
    fn stop<'a>(
        &'a self,
        ctx: &'a ActionContext,
        target: &'a BoundTarget,
        execution_id: &'a str,
    ) -> BoxFuture<'a, PreparedResult<ActionReceipt>>;
    /// 插队停止：把动作前已核验的官方队列身份带到停止端口的**最终写帧前**复核。
    ///
    /// 默认退化为 [`Self::stop`]（仅记录调用的测试 fake 没有队列管道）；生产
    /// [`super::super::hub::ZcodeHub`] 覆写为真正把期待值交给 `confirm_view` 的复核，
    /// 失配按既有 BeforeWrite 收口（零 stop 帧）。手动停止继续走 [`Self::stop`]，
    /// 契约不变。
    /// `deadline` 语义与 [`Self::send_prepared_priority`] 相同：阻塞性刷新返回后、
    /// 派发之前复核，超预算按确证零写收口。
    fn stop_priority<'a>(
        &'a self,
        ctx: &'a ActionContext,
        target: &'a BoundTarget,
        execution_id: &'a str,
        _expected_queue: &'a super::types::PriorityQueueExpectation,
        _deadline: tokio::time::Instant,
    ) -> BoxFuture<'a, PreparedResult<ActionReceipt>> {
        self.stop(ctx, target, execution_id)
    }
    fn receipt<'a>(
        &'a self,
        action_id: &'a str,
        device_id: &'a str,
    ) -> BoxFuture<'a, ZResult<Option<ActionReceipt>>>;
}

impl QueueHostPort for super::super::hub::ZcodeHub {
    fn publish_queue_change(&self, session_id: &str) {
        self.queue_publish_change(session_id);
    }
    fn enqueue_snapshot(&self, key: &TargetKey) -> Option<SessionView> {
        self.queue_enqueue_snapshot(key)
    }
    fn activation_epoch(&self) -> Option<u64> {
        self.queue_bridge_epoch()
    }
    fn session_lock(&self, key: &TargetKey) -> Arc<Mutex<()>> {
        self.session_write_lock(&key.session_id)
    }
    fn read<'a>(
        &'a self,
        key: &'a TargetKey,
        timeout: Duration,
    ) -> BoxFuture<'a, ZResult<BoundQueueSession>> {
        Box::pin(async move {
            if timeout.is_zero() {
                self.queue_read(key).await
            } else {
                tokio::time::timeout(timeout, self.queue_read(key))
                    .await
                    .map_err(|_| {
                        super::super::types::ZcodeError::of(super::super::types::codes::NOT_READY)
                    })?
            }
        })
    }
    fn refresh_target<'a>(
        &'a self,
        key: &'a TargetKey,
        timeout: Duration,
    ) -> BoxFuture<'a, ZResult<BoundTarget>> {
        Box::pin(async move {
            tokio::time::timeout(timeout, self.queue_refresh_target(key))
                .await
                .map_err(|_| {
                    super::super::types::ZcodeError::of(super::super::types::codes::NOT_READY)
                })?
        })
    }
    fn activate<'a>(&'a self, key: &'a TargetKey, timeout: Duration) -> BoxFuture<'a, ZResult<()>> {
        Box::pin(async move {
            tokio::time::timeout(timeout, self.session(key))
                .await
                .map_err(|_| {
                    super::super::types::ZcodeError::of(super::super::types::codes::NOT_READY)
                })??;
            Ok(())
        })
    }
    fn send_prepared<'a>(
        &'a self,
        ctx: &'a ActionContext,
        target: &'a BoundTarget,
        body: &'a PreparedSend,
        held: Option<&'a HeldQueueChoice>,
    ) -> BoxFuture<'a, PreparedResult<ActionReceipt>> {
        Box::pin(async move { self.queue_send_prepared(ctx, target, body, held).await })
    }
    fn send_prepared_priority<'a>(
        &'a self,
        ctx: &'a ActionContext,
        target: &'a BoundTarget,
        body: &'a PreparedSend,
        held: Option<&'a HeldQueueChoice>,
        expected_queue: &'a super::types::PriorityQueueExpectation,
        send_state: (bool, tokio::time::Instant),
    ) -> BoxFuture<'a, PreparedResult<ActionReceipt>> {
        Box::pin(async move {
            self.queue_send_prepared_priority(ctx, target, body, held, expected_queue, send_state)
                .await
        })
    }
    fn stop<'a>(
        &'a self,
        ctx: &'a ActionContext,
        target: &'a BoundTarget,
        execution_id: &'a str,
    ) -> BoxFuture<'a, PreparedResult<ActionReceipt>> {
        Box::pin(async move { self.queue_stop(ctx, target, execution_id).await })
    }
    fn stop_priority<'a>(
        &'a self,
        ctx: &'a ActionContext,
        target: &'a BoundTarget,
        execution_id: &'a str,
        expected_queue: &'a super::types::PriorityQueueExpectation,
        deadline: tokio::time::Instant,
    ) -> BoxFuture<'a, PreparedResult<ActionReceipt>> {
        Box::pin(async move {
            self.queue_stop_priority(ctx, target, execution_id, expected_queue, deadline)
                .await
        })
    }
    fn receipt<'a>(
        &'a self,
        action_id: &'a str,
        device_id: &'a str,
    ) -> BoxFuture<'a, ZResult<Option<ActionReceipt>>> {
        Box::pin(async move { self.queue_receipt(action_id, device_id) })
    }
}
