# #239 / #241：Windows Stop 复核与实机门禁

**结论：保持 Draft，不关闭 #239。** 本轮只改正式记录的形状识别、手机核对和 GET 成本；没有启用 UIA、改写原生控制器、扩大权限、放宽 750ms/3500ms 预算、自动解除队列暂停或替用户重发。与 main 的 13 个重叠路径中只有 migration.rs 有文本冲突，保留了主线既有迁移与 Windows Stop 专属表形状校验。自动文本合并不代表真机验收。

## 用户能看到什么

| 故障或状态 | 自动 / 手动核对与退出 | 不会发生 |
|---|---|---|
| Stop 未到达，原回合自然结束，没有新的可签目标 | 原手机重进或刷新：用设备私有的旧读取引用和原 host/session/turn 查持久账本。无同线程专属 hold、无原轮 attempt，且旧票已过期/消耗/原进程已不可准入，才清此本地标记。 | 单次无记录、no_active_turn、手机时钟或断网均不够；不称“已中断”。 |
| Resume 已提交，回包丢失 | 读原 host/session/turn 的确切 attempt；原 attemptId、已增 revision 的 resumed 墓碑可在没有新一轮时找回；继续显示其他人工暂停的实况。 | 不发第二个 Resume，不清其他暂停。若同 revision 仍可能迟到、没有正式拒绝或进阶记录，保持未知。 |
| 本页记录损坏 / 存储暂不可用 | 用户允许会话存储、在原电脑核对后点“刷新”。重新读到形状完整的原 Stop / Resume 锚时，原样导入并只核对其确切记录，不走损坏值流程。确属损坏时，宿主记录此时该设备/原会话已有的可准入票的**只读引用集合**，后来的 thread/send-info 等 GET 新票不计入。只有原集合均已不可准入且 DB 无该线程未决 attempt/专属 hold、手机仍是同一页代际及连续读到的原损坏值（页面离开后返回、其间读取失败或读到另一值均丢弃旧检查），才可本地清锚。读检查有容量和寿命上限；不能收敛时只读、重新核对，不按时间猜成功。 | 不撤任何旧/新票，不给写资格、不清库。若仍有专属 hold，先核对原正式记录；不能拿损坏锚绕过它。此页不会提供无效的“恢复”按钮。若需恢复，可在存储正常且已获授权的另一设备核对原记录，只在该设备有资格时手动恢复；否则保持暂停。 |
| claimed / accepted / uncertain；服务端不通、设备撤销、读源切换或原代际丢失 | 保留已知持久行与原因，仅核对原尝试；旧代际迟到响应不得复活本页按钮。受理不等于中断。跨刷新不携写票。 | 不自动重复、换路或降级；无正式终态不恢复队列。 |
| 正式 interrupted / terminal_verified | 用户显式恢复，仍由原 attemptId/revision、同回合最新正式 proof、dispatch_done 及暂停令牌 CAS 决定；resumed 墓碑保留。 | 自然完成不冒充中断；无 pending 证据不足时保留 hold。 |

损坏记录的核对句柄只识别绑定设备、宿主与会话的内存读检查；不是 Stop 票，不改变其他页旧票的效力。新宿主代际或内存检查失效时重新捕获当时仍有效的集合，不推定旧操作成功。恢复锚只使用 GET，不自动提交任何 POST。用户仍可在既有核对按钮获准时显式核对正式 claimed / accepted 行（原 reconcile CAS，不是第二次 Stop 或 Resume）。上述分支涉及 Stop / 显式 Resume；send / set_agent / answer / decide / retract / promote 原有门禁不变。

## 正式记录：只支持有依据的形状

[仓内 Windows 包记录](2026-11-04-codex-async-contract-windows-layout-acceptance.md)将 MSIX 26.1029.7803.0 对应到随包 CLI 0.166.0-alpha.6。核对这个[固定上游版本](https://github.com/openai/codex/tree/4f093f2748667f3b0e6a07e3d4055121cbd3ce64)，不是拿最新版接口给所有桌面版本背书：

- [view_image](https://github.com/openai/codex/blob/4f093f2748667f3b0e6a07e3d4055121cbd3ce64/codex-rs/core/src/tools/handlers/view_image.rs) 的仓内取证覆盖输入 path（remote/files.rs），并不覆盖所有输出。窄 reader 只在匹配 call_id、正确 output 种类、单个严格 input_image 内容项、受支持的内嵌数据与 detail 时收束；不会解码、访问或保存图片。任意“显示了图片”文本、未知结构都不是该成功凭据。
- [update_plan](https://github.com/openai/codex/blob/4f093f2748667f3b0e6a07e3d4055121cbd3ce64/codex-rs/core/src/tools/handlers/plan.rs) 的 todo 清单不是需要用户确认的 proposed_plan。仅识别[固定步骤结构](https://github.com/openai/codex/blob/4f093f2748667f3b0e6a07e3d4055121cbd3ce64/codex-rs/protocol/src/plan_tool.rs)的非空清单及同 call_id 的准确成功回执；plan_update 通知单独出现不解除 pending。
- [正式协议](https://github.com/openai/codex/blob/4f093f2748667f3b0e6a07e3d4055121cbd3ce64/codex-rs/protocol/src/protocol.rs)中无额外字段的 context_compacted、仅字符串 unified_diff 的 turn_diff 不制造 pending，也不消除已有 pending。额外或重复字段不视为已证形状。
- **仍有条件阻断**：未识别工具/MCP、其他事件/输出、未配对审批/提问，或只有中断、没有正式工具完成证据，仍可导致当前或后续轮无票/无法恢复。旧轮未答问题跨轮保留是已有产品约束，不能一遇 task_started / turn_aborted 就清空。上述材料是版本与协议的交叉证据，不是 #239 目标机完整 rollout 样本，不声称 W1 覆盖所有历史。

## 性能与剩余真机验收

三个 GET 的并发探测共享短生命周期的调用者专属只读结果；已完成结果最多复用 100ms，票、writer、原始 pre-proof 及权限不共享。每次签票重新核对设备、宿主/线程、IPC 代际及账本，POST 仍独立重新取证。单次冷启动仍可能串行启动两个 reader 并超出 750ms；3500ms 是独立 reader/追加 proof 的上限，不是真机耗时或 GET 下限。

1. **W1 / 冷启动**：在隔离 Windows 测试宿主记录包/CLI、冷热时三路 GET 的耗时/超时率及成功签票率，核对同轮健康 IPC 的两步确认、真正仅一次中断和原回合终态。不要用同类工具或 Linux fixture 替代。
2. **W2 / 桌面直接发起的断链回合**：现实现无 IPC active turn 时只接受 Tuvis 自身在途候选；未具备“从绑定的官方 state/history/rollout 独立发现并证明桌面原发活动 turn”的 reader 契约。先取脱敏实例：原 thread/turn、唯一最新 SQL ordinal/状态、rollout 正式开始及断链前后同源归属；绝不能用窗口标题、PID 唯一或 mtime 填空。
3. **G-live-read / G-live-write**：按[只读取证清单](2026-12-31-windows-stop-readonly-probe.md)在目标构建/语言上验证唯一可见控件、关联进程/创建代际、窗口、实际活动 thread/turn、锁屏/多窗/换轮失败。只读审查通过后再独立批准隔离的单次操作与负例；目前 production profile 仍为空。未经证实的 W2 只能在电脑手动停止。
