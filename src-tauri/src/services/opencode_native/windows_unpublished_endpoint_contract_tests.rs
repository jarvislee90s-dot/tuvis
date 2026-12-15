//! 未接线测试契约，不是可执行测试。仅在生产接缝实现后接入 `windows_bridge_tests`。
//! 本文件不定义测试替身状态机，也不声明已经覆盖或通过。
//!
//! 测试夹具：每例使用独立 `tempfile::TempDir`，临时 `BridgePaths`、`DiscoveryInput`
//! 和 `DeviceStore::memory()`；两个 Hub 共享同一临时桥路径，各自绑定回环临时 HTTP
//! listener。禁止生产路径、真实 OpenCode 服务、真实用户配置或凭据。断言端点时使用
//! bind 后生产监听器实际返回的完整管道名，而不是从配置路径或 token 推算。
//!
//! 需要的生产路径测试接缝（以下名称为建议，尚不存在）：
//! - `hold_after_pipe_bind_for_tests`：在真实 bind 成功并登记未发布所有权后、配置
//!   读取/发布之前阻塞；提供到达通知、实际端点名和放行能力。取消启动任务时仍能
//!   独立观察并恢复所有权。同步点不得持有阻止另一 Hub 进入回收检查的锁。
//! - `pending_endpoint_for_tests(endpoint)`：只读查询该 Hub 对实际端点的未发布
//!   所有权，能区分各次 bind 的不透明所有权身份；不得通过 token 推断身份。
//! - `release_pending_checked_for_tests(endpoint, owner)`：调用生产 checked 回收
//!   路径，暴露成功、未确认及非所有者结果；可重复调用旧 owner 用于验证代际隔离。
//! - `fail_next_release_for_tests(endpoint)` 已存在，用于端点定向注入释放失败；
//!   另需可观测真实 bind 尝试次数的接缝，以区分禁止重绑与碰撞后报错。
//! - 使用既有 `start_bridge_with`、`set_bridge_desired`、`bridge_runtime`、
//!   `bridge_status`、`reserve_listener_token_for_tests` 和隔离 listener 接缝；
//!   用真实管道连接/注册确认新桥仍可服务，不仅检查状态快照。
//!
//! 以下为拟接线后的测试过滤名和行为，每项单独测试，通知/屏障控制交错，不依赖睡眠：
//!
//! `windows_unpublished_invalid_config_checked_reclaim`：真实 bind 后放入无效临时
//! 配置，启动失败；端点仍按实际管道名归原 Hub 的未发布 owner，且 runtime/status
//! 不公开。checked 回收成功后该 owner 消失，同端点首次重绑成功。
//!
//! `windows_unpublished_cancel_after_bind_checked_reclaim`：bind 后同步点取消并等待
//! 启动任务退出；不发布桥，owner 仍可由原 Hub checked 回收；回收成功后首次重绑。
//!
//! `windows_unpublished_superseded_after_bind_checked_reclaim`：bind 后推进原 Hub
//! 代际，再放行旧启动；旧启动不得发布，旧 owner 仍能 checked 回收，随后首次重绑。
//!
//! `windows_unpublished_foreign_hub_same_listener_token_cannot_reclaim`：两个独立 Hub
//! 的已激活 listener token 数值相等，A 持有 bind 后未发布端点；B 针对相同实际端点
//! 请求 checked 回收必须拒绝，A 的 owner 和管道仍在，A 才能成功回收。覆盖 Hub
//! 身份与 token 数值冲突；不得通过不同端点或不同 token 使负例偶然通过。
//!
//! `windows_unpublished_release_failure_blocks_rebind`：对实际端点注入一次 checked
//! 释放失败，断言明确的未确认错误、owner 仍可重试、runtime/status 未发布；在
//! 释放再次失败时启动同端点，bind 尝试计数不增加，不能仅断言启动返回错误。
//!
//! `windows_unpublished_first_rebind_after_checked_release`：对同一未发布 owner
//! 先注入释放失败，再成功 checked 回收；不循环重试，第一次启动即 bind 成功，
//! 管道名与原实际端点相同，且新桥能完成真实插件注册。
//!
//! `windows_unpublished_stale_release_preserves_rebound_bridge`：保存旧 owner，成功
//! checked 回收并首次重绑；对旧 owner 重复释放必须是安全的拒绝或幂等完成，不能
//! 关闭/摘除新 owner。验证新桥身份未变，且经真实管道完成新连接注册。
//!
//! 风险：以上所有权、取消与跨 Hub 竞态均为高风险，直到接入生产路径并在 Windows
//! 上实际运行前仍未覆盖；现有配置失败测试不证明取消或跨 Hub 的所有权安全。
