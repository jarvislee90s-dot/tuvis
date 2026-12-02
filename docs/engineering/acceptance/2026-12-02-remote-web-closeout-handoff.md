# Remote Web 收尾交接

## 1. 基线与候选

- 工作区：`/Users/jarvis/Documents/tuvis-remote-web-integration`；分支：`feat/remote-web-ui-integration`；HEAD：`a25e44fdf78e10656587addecd93f458d7572eed`。
- `git diff HEAD --binary | shasum -a 256`：`580a03cd0798d4f29ed84d95da4e7867c7678715d96ea694d17eae48bcc50035`；工作区 183 entries，其中 61 untracked。
- 最终评审包指纹：`de6b70a963a7443e75bfe15553f3f1dc3a0c5c97745c3b2ad2fd2c59b3af94c9`。D56 create-phase 修复在评审包生成后落地，评审未看到最终改动；不能声称最终候选按原样通过评审。
- NOT committed、NOT pushed、NOT tagged、NOT released。`docs/MASTER-PLAN.md` 未改动。
- 最终评审 **BLOCKED**；候选不可发布。

## 2. C00–C15 状态

数字为账本所记的本地结果；除明确列出的实机证据外，实机未验。评审发现优先于先前完成声明。

| 任务 | 判定 | 本地已验证：关键数字 | 已声明缺口 | 最小剩余动作 |
| --- | --- | --- | --- | --- |
| C00 保留门禁 | 本地通过实机未验 | 两项各 1/1；`r02_` 44/44；`r03_` 11/11 | 实机未验 | 随最终候选复验。 |
| C01 ZCode 索引与写入 | BLOCKED | `bridge::` 185/185；`wire_e2e` 101/101；`c01_` 160/160；`d23_jump` 9/9；`zcode_control_remote` 37/37 | C-2、C-4；最终写入同步校验与覆盖证明未成立；R13/R26 被评审判定 OVERSTATED | 解决 C-2/C-4，补生产发送路径回归并复验。 |
| C02 入队事务 | BLOCKED | `services::zcode_control` 1168/1168；remote 37/37；bridge 185/185；wire_e2e 101/101；B1–B6 7/7 | C-3：idle 自动释放 `unknown:unattributed_active`；R21 被判定 WRONG / OVERSTATED | 以可归因自然终态约束释放并复验 B–C 顺序。 |
| C03 Codex | BLOCKED | 17/17；569/569（2 ignored）；12/12；110/110；adjacency 45/45 | 评审指出提前零写退出未封存、DB requeue 失败丢冻结文本；超时后零写证据能否恢复原队列项未证明；完成声明 OVERSTATED | 修复两项 Important 并验证超时后的恢复。 |
| C04 主机身份 | BLOCKED | 前端 5 files / 404 tests；Rust `c04_guarded_session_messages` 6/6；写路由矩阵 10/10 | C-1、C-6；归档同 ID 主键测试未证明替换后的旧删除安全；完整双宿主端到端未验 | 修复上传、读取、发送的 host/tool 隔离及归档替换风险，完成双宿主实测。 |
| C05 新建会话 | BLOCKED | `c05_` 10/10；`create_discover` 12/12；创建与看板 198；D56 专项 12/12、103/103 | C-7、C-8；Windows 注入路径未编译／实机未验；live attribution 总为 None，A/B/C 产品裁决未做 | 修复记录读取和并发启动归因；Windows 编译、打包及实机验证。 |
| C06 双标签偏好 | NOT PASSED | 142 passed / 1 failed；两个子缺陷 RED→GREEN；协议设计已交付 | publish-interleave 仍失败：`expected ['/a','/b','/c'] to deeply equal ['/b','/a','/c']`；checkpoint ids 累积；双标签实机未验 | 实现并验证跨页原子协议，保留复现测试直至通过。 |
| C07 发送所有权 | BLOCKED | 10 files / 320 tests；额外 19 targeted + 224 component-regression | C-5；rejected/null 验证无法解锁、每次挂载仅一次 GET；跨标签测试跳过；完成声明 OVERSTATED | 实现跨页持久原子槽，修复回执复核；恢复跳过测试。 |
| C08 Apply | 部分 | 5 files / 169；后续 6 files / 176 tests；C08-1/3 有测试但缺 mutation-check | final network failures 被吞；非空不匹配 options 仍报 confirmed；完成声明 OVERSTATED | 修复终态读回与身份核验，补超时及错配回归。 |
| C09 定位正文 | 本地通过实机未验 | 6 files / 270 tests | 实际终端屏读未验 | 在真实终端核对正文定位与草稿。 |
| C10 视觉对比 | 本地通过实机未验 | 3 files / 247；24 screenshots；72 focus checks；边框最低 3.0739:1、普通文字最低 4.756:1 | touch、软键盘、PWA 实机未验 | 手机实测触控、软键盘和 PWA。 |
| C11 紧凑布局 | 本地通过实机未验 | 6 files/362 + 2 files/85；窄屏修复 3 files / 115 | 320px 项目名已修；触控与实机未验 | 手机核验布局、输入与附件交互。 |
| C12 问答卡与长题 | 本地通过实机未验 | 4 files / 179；后续 5 files / 315；7 fault injections caught | 真实设备软键盘未验 | 手机检查长题、焦点和软键盘。 |
| C13 链接与预览 | 部分 | 7 files / 118；隔离 1 file / 42，图片和回执泄漏修复并 mutation-verified | 共享解析地址对象、旧页恢复 e2e、mobile back 未验；初列的切换隔离本地通过但同 URL A/B 完整场景未验；评审另发现恢复不可达及定位缺口 | 完成共享地址、恢复／定位修复，并核验 shell、实机 Back 和 A/B 切换。 |
| C14 工具摘要 | 本地通过实机未验 | 5 files / 96；320px 检查 73；宽度 320/320 | 实机未验 | 手机核对展开、复制及溢出。 |
| C15 最终门禁 | BLOCKED | 最后完整前端 4515 passed / 2 failed / 31 skipped / 4 todo；最后完整 Rust 5682 passed / 1 failed / 42 ignored，提前中止 | D56 后未重跑全量前端；Rust 全量未完成；Windows link 失败、package UNVERIFIED；最终评审 8 Critical / 10 Important / 2 Minor | 清除评审阻塞，重跑最终候选完整门禁和实机检查，重新独立评审。 |

## 3. C15 门禁

| 门禁 | 退出码 | 摘要与状态 |
| --- | --- | --- |
| 前端 format | 0 | D54 green；D56 专项后仍为 0。 |
| 前端 lint | 0 | D54 green；D56 后 0 errors；此前记录 20 warnings。 |
| 前端 test | 1 | D54 最后完整运行：4515 passed / 2 failed / 31 skipped / 4 todo；2 failed files / 304 passed / 3 skipped。create-phase 随后专项 12/12 通过；C06 仍红。D56 后完整套件未重跑。 |
| `build:mobile` | 0 | D54 green；D56 后完整门禁未重跑。 |
| i18n | 0 | D54 green；D56 后完整门禁未重跑。 |
| Rust fmt | 0 | D45 green；最终候选完整复验未记录。 |
| Rust check | 0 | D45 green；最终候选完整复验未记录。 |
| Rust clippy host | 0 | D45 green；最终候选完整复验未记录。 |
| Rust test | 101 | D48：5682 passed / 1 failed / 42 ignored，suite aborted at `c04_guarded_archive_delete_same_session_id_across_tools_never_deletes_decoy`。之后夹具修订及相关专项通过，未证明其后完整套件通过。 |
| bridge 默认并行 | 0 | D48：185/185 PASS；后续专项 185 通过。 |
| Windows check | 0 | D45 cross-compile check green。 |
| Windows clippy | 0 | D52：`cargo clippy --target x86_64-pc-windows-gnu --all-targets --features marker-helper -- -D warnings` exit 0。 |
| Windows link | 未记录数字退出码 | FAIL：`export ordinal too large: 335328`，生成 `multi_agents_manager_lib.dll` 时失败。 |
| Windows package | UNVERIFIED | 打包及启动结果未知；不可由 check/clippy 代替。 |

## 4. 最终评审结论

**BLOCKED — 8 Critical / 10 Important / 2 Minor。** 评审位置按账本原文；相对路径中的模块前缀按原记录保留。

Critical：

1. **C-1** `api.ts:824`, `api.rs:2973`, `useCodexThread.ts:371`, `codexIpcApi.ts:1026`：附件上传只携带 sessionId+filename、服务端取首个同 ID 会话；host 解析前 SSE/GET 可把 B 的同 ID 消息放入 A，造成跨宿主泄露。
2. **C-2** `relay.rs:1109,1688,783`：仅一次资格检查后异步 SplitSink 发送；断连改变 generation 后旧 stop/send 仍可能开始写入。
3. **C-3** `local_queue/service.rs:1644`, `store.rs:1510`, `wire_e2e.rs:3111`：仅凭 idle 自动释放 `unknown:unattributed_active`，即使没有可归因自然成功终态，违反 D23 排序。
4. **C-4** `bridge.rs:909,947,960`：混用外部陈旧行并按历史不重叠接受 exhausted scope；所属桥已删除的目标仍可写，或 exhausted A 隐藏 B 的新重复目标。
5. **C-5** `workspace-state.ts:574`：发送 CAS 仅在单标签内；不同 ID 可重复 POST，首次 ACK 丢失并刷新后亦可重复。
6. **C-6** `remote/api.rs:1715,2569`：通用发送／列表忽略 source TOOL，尽管 `inject_queue` 行携带 `agent_type`。
7. **C-7** `remote/api.rs:10969,11101`, `settings.rs:62`：数据库读取失败或畸形创建记录被当作不存在，`INSERT OR REPLACE` 可再次预留原 ID 并重发首条消息。
8. **C-8** `inject/create.rs:221`, `api.rs:11661`：同工具同目录并发启动时按最新 PID 选择，物化归因检查之前首条文本可能进入另一进程。

Important：

1. `board-preferences.ts:284,547`：C06 偏好丢失及 checkpoint ids 累积。
2. `connection.rs:922` 对 `:198`：C03 提前零写退出未先封存，Drop 标记为可能已写。
3. `router.rs:4575`, `codex_actions.rs:477`：C03 DB requeue 失败时队列恢复丢失冻结文本。
4. `command.rs:503`, `panel.tsx:547,484`：C07 rejected/null 的 guarded verify 无法解锁，且每次挂载只 GET 一次。
5. `SessionOptions.tsx:2050`, `panel.tsx:2631`：C08 终态网络失败被吞；ZCode 非空错配 options 仍 reported confirmed。
6. `archive.rs:92`, `api.rs:5014`：C04 主键不能证明旧删除安全；agent_type 可原地改变，删除仅按 SID。
7. `api.rs:1134`, `FilePreview.tsx:476`：C13 恢复入口不可达，`/file` 的 400 与 409 契约不符。
8. `message-render.tsx:451`, `SessionDetail.tsx:3855`：C13 合法未列出链接可打开但反向搜索丢失，通用详情未挂载 Locate。
9. `SessionDetail.tsx:584,628`：partial workspace props 读取外部状态却修改 fallback。
10. `bridge.rs:3309,1796`：释放先前锁后使用 `expect`，generation reset 可触发 panic。

Minor：`bridge.rs:3591` 每次成功订阅泄漏两个字符串和 Arc，TTL watcher 永久持有 Shared；untracked `.vitest/json/output.json` 过期且含本机绝对路径。账本将这两类列为 2 Minor。

## 5. 计划偏差

| 原要求 | 实际完成 | 原因 | 影响 |
| --- | --- | --- | --- |
| C06 双页提交无丢失 | 协议已设计，未实现；NOT PASSED | 三次实现尝试未收敛，新协议需要结构性重写（R17） | 交错 group-move 丢失；失败测试保留。 |
| C13 四项收尾 | 共享地址对象、旧页恢复、切换隔离、mobile back 最初均未闭合；随后切换隔离三项本地通过 | 缺共享对象及跨组件／实机验证；四轮未完成 | 剩余三项仍开放；评审另发现恢复和定位缺口。 |
| 生产路径失效后不写 | 两个设计探针标记 `#[ignore]`，未建立可注入生产 sink | 探针自建 `ControlledSocket`，不调用生产路径（R26） | 正常运行 2 ignored；`--ignored` exit 101；实际生产风险仍需验证，R26 结论被评审判为 OVERSTATED。 |
| 完整前端测试覆盖 | 三个文件、26 tests 跳过 | 记录的跨标签原子槽缺失、SessionDetail 并发所有权阻塞 | `C07ZcodeCrossTabSend`、`SessionDetailWorkspaceDegraded`、`SessionDetailWorkspaceAttachmentRegression` 未验；不可视为通过。 |
| C05 确定首写事实 | 类型化 write fact 在 macOS 验证，Windows 路径未编译／实机未验 | 账本所记平台验证边界 | Windows 零写与部分写不能据此认定。 |
| Windows 构建与打包 | check/clippy 通过，link 失败；package UNVERIFIED | `export ordinal too large: 335328`；改 `crate-type` 可能影响打包契约，未验证 | 无法证明 Windows 包可链接、启动。 |
| 最终候选完整门禁及评审 | D56 后只有专项验证；最后完整 Rust 在归档测试中止；评审包早于 D56 | 修复和评审时序 | 最终树未通过完整门禁，也未按原样评审。 |

## 6. 裁决记录

以下按账本顺序转录；被后续裁决或评审否定的内容保留原意。未写原因或代价处标为「未记录」。

- Ruling R1: 每个候选工作区须有自身新鲜完整快照，或 exhausted 且确认视图曾报告该路径的行才算覆盖；曾报告行本身不是发布判据 — 依据 C01a 的可证明覆盖和唯一性要求 — 代价：健康绑定可能保守 NOT_READY。R11 后续否定等价覆盖。
- Ruling R2: cursor 故障重订阅，payload 拒绝保留订阅并由同订阅完整快照恢复 — 流断裂与单帧无效的可信度不同 — 代价：额外有界重订阅，或错误接受断裂流。
- Ruling R3: `all_rows()` 为确认视图的并集，每个视图自身 delta/快照证明删除 — 唯一性需考虑任一视图，不能假定按桥分区 — 代价：陈旧视图可能保守阻止绑定。
- Ruling R4: 同视图同 path/taskId 的不同显式 identity 整帧拒绝；不同 source/remoteSession 保留为合法歧义，按完整地址 upsert — identity 冲突无法证明唯一性，跨来源多行合法 — 代价：可能丢合法行或放行歧义，依赖 TARGET_AMBIGUOUS 防护。
- Ruling R5: 确认视图覆盖或完整快照覆盖该工作区时释放隔离行，缺席视为删除 — 同覆盖范围替换旧视图，避免永久隔离 — 代价：隔离滞留导致保守 NOT_READY。
- Ruling R6: 取消 controller subscribe 时清除 in-flight，不增加 backoff — 否则永久卡在 `controller_subscribing=true` — 代价：取消后重试更紧，但受 attempt 计数限制。
- Ruling R7: assembly TTL 到期主动重订阅 — 静默丢末片时不会再调用 `accept()` — 代价：真正失效的 assembly 多一次订阅。
- Ruling R8: `Shared.state` 使用 `Arc<Mutex<Inner>>`，供取消守卫和 TTL watcher 持有 — 无需持有整个 manager — 代价：未观察到，内部类型变更。
- Ruling R9: 同工作区一次只允许一个运行 cargo 的子代理，pnpm 可并行 — cargo target-dir 锁串行化 Rust 工作 — 代价：未记录。
- Ruling R10: 已证明完整但无目标时返回 NO_SESSION；合法删除的保守拒绝测试接受 NO_SESSION 或 NOT_READY — 完整且确实缺行不同于索引不可证明 — 代价：调用方可能显示不同消息，两者均不允许写。
- Ruling R11: exhausted/failed 桥的自身工作区覆盖未知并 NOT_READY，不从其他视图单行推导完整性 — 单行不能证明整个工作区覆盖 — 代价：该工作区目标需新鲜快照；简单形式由 R12 修订。
- Ruling R12: 分别证明目标自身覆盖、确认视图与 quarantine 的全窗口唯一性、exhausted 不能推定为空；无同 taskId 隔离行时健康工作区可用 — 保留 N1 健康工作区，同时阻止已知重复 — 代价：过度保守或漏掉潜在重复；R13 修订，最终评审指出 C-4 可达。
- Ruling R13: 增加 exhausted-workspace opacity；任一不可信候选未被证明与目标工作区不相交时 NOT_READY；按历史路径证据判断，并要求检查三个夹具的实际证据 — exhausted 桥无法枚举可能重复的 taskId — 代价：可能过度保守。最终评审：OVERSTATED，C-4 可隐藏新重复。
- Ruling R14: epoch 复查、checkpoint 发布、日志裁剪须成为跨页事务，或并发 checkpoint 合并且不能提前剪原日志 — recheck 后 publish 不是事务 — 代价：看板偏好静默丢失。
- Ruling R15: C13 共享地址对象暂列 deferred minor；切换隔离再补测试；旧页恢复和 mobile back 列本地未验／实机待验 — 当时集成测试证明各表面一致，后两项需要 shell 或设备 — 代价：未来解析漂移或隐藏恢复／返回缺陷；R22 后列 PARTIAL。
- Ruling R16: C06 保持 NOT PASSED，再尝试一次 round-numbered checkpoint，失败则保留精确复现 — 三次实现未收敛且架构回复丢失 — 代价：跨标签偏好丢失仍存在。
- Ruling R17: 不在本批实施 C06 存储布局结构性重写；保留失败测试、设计文档和两个已修子缺陷 — 该协议超出收尾修补范围且树在集成中 — 代价：跨标签 group-move 丢失仍在候选中。
- Ruling R18: 仅有可证明前序或必须记录阻塞时持久化分类；可证明无前序不形成阻塞，offline/idle 仍需 claim-time 重验 — 事务不能破坏离线和空闲入队 — 代价：离线错误阻塞或遗漏真实前序。
- Ruling R19: 仅显式排序关系且前序终态未知时阻塞，普通入队无关系可发送 — 当时认为 wire fixture 要求独立发送 — 代价：阻塞合法发送或同回合竞态。R20 明确指出此裁决错误。
- Ruling R20: running predecessor 持久化阻塞，观察到终态后从同一持久行幂等释放并恰好发送一次；idle 的 `provable-none` 立即发送 — 重新读取 wire 测试发现其要求先等待终态 — 代价：漏释放永久卡住或非幂等重复发送。
- Ruling R21: `active_works` 为空被视为终态观察，在包括同步 `flush_one` 的路径释放阻塞，第二次不得重发 — 对 fixture 的判断认为存在释放机会 — 代价：队列永久卡住或重复发送。最终评审判定该妥协 WRONG / OVERSTATED：idle 不等于可归因自然成功（C-3）。
- Ruling R22: C13 报 PARTIAL / NOT PASSED，仅再尝试三项切换隔离测试，其余按精确缺口开放 — 四轮耗尽，其他项需要重构、跨组件 harness 或设备 — 代价：预览与跳转漂移、跨宿主／工具泄漏。之后三项隔离本地通过。
- Ruling R23: 将 76 项失败归为本轮新建 untracked 测试，范围内实现、延期项有理由跳过 — 当时依据文件跟踪判断 — 代价：跳过掩盖缺口或超范围实现。D49 纠正该判断，R27 修订。
- Ruling R24: 优先修 C07 未跟踪回执隔离及 C01 反馈；其余范围外扩展保持开放，不静默删除或跳过 — 遵守不扩大 C04 写闸范围的要求 — 代价：前端门禁不能声称全绿。后续 C04 按逐端点范围重查。
- Ruling R25: 两项 split-sink 写安全失败阻塞 C15 — 当时认为断言精确对应生产失效后不得写 — 代价：未记录；R26 纠正其对探针性质的判断。
- Ruling R26: 两个自建 sink 的设计探针标记 `#[ignore]`，保留风险而不称为已知生产缺陷；生产写拒绝以 C01 测试验证 — 探针未调用生产发送路径，建立注入缝未纳入本批 — 代价：若生产缺少写前复查则风险未验。最终评审判定 OVERSTATED，并以 C-2 指出真实生产风险。
- Ruling R27: 先修 6 个 tracked 失败，再判定 C04 38 项范围，重跑 flaky observer，保留 3 个有理由跳过的文件 — D49 发现 R23 的「全为新文件」错误 — 代价：未记录。
- Ruling R28: 候选 NOT RELEASABLE，不再启动修复波次，交付 BLOCKED 报告 — 8 Critical / 10 Important 仍在，部分需要设计决策或结构重写 — 代价：发布会有跨宿主泄漏、陈旧写入和静默队列释放风险。

## 7. 最终评审推翻或削弱的完成声明

- C-1 → C04 的宿主隔离完成声明：上传及 Codex 读取可跨宿主泄露。
- C-2 → C01 的写安全完成声明和 R26：生产 SplitSink 最终写入无同步复核；OVERSTATED。
- C-3 → C02 的事务和队列释放 PASSED、R21：idle 不能代替可归因自然成功；R21 WRONG / OVERSTATED。
- C-4 → C01 完成声明及 R13：历史不重叠与外部陈旧行不能证明当前唯一性；R13 OVERSTATED。
- C-5 → C07 完成声明：跨标签 CAS 不存在；OVERSTATED。
- C-6 → C04 通用发送／列表隔离声明：source TOOL 被忽略。
- C-7、C-8 → C05 新建完成声明：数据库异常可重复首发，并发启动可误投。
- Important 1 → C06：NOT PASSED 的偏好丢失之外还有 checkpoint ids 累积。
- Important 2–3 → C03 完成声明：提前退出封存与失败恢复均不完整，OVERSTATED。
- Important 4 → C07 完成声明：guarded verify 的 rejected/null 与复查次数不足，OVERSTATED。
- Important 5 → C08 完成声明：终态网络失败被吞、错配选项仍确认，OVERSTATED。
- Important 6 → C04 归档安全声明：主键测试不覆盖原地替换后的旧删除。
- Important 7–8 → C13 局部完成声明：恢复不可达、状态码契约不一致、未列出链接反向搜索及 Locate 缺口。
- Important 9 → C04/C07 工作区状态隔离：partial workspace props 的读取与修改分裂。
- Important 10 → C01 bridge 稳定性：generation reset 可触发 panic。
- D50 混合了夹具修改与产品修复；D52 归档 SQL 测试未覆盖替换行。D54 是最后完整前端运行，D56 仅专项；最后完整 Rust 在归档测试中止。

## 8. 发布前最小人工验证

以下按要求保留五项原文；这些检查不能替代修复评审阻塞及重新运行完整门禁。

1. ZCode A/B index coverage + backpressure disconnect + seq
2. ZCode/Codex B–C ordering across A natural success/failure/cancel/restart/lost-ACK
3. same URL A/B swap with same IDs (preview, upload, queue/create, audit)
4. Windows package link/launch, directory aliases, concurrent launch zero-vs-partial injection
5. real phone HTTP/HTTPS two tabs + installed PWA lost-ACK/reordering, soft keyboard, system Back

## 9. 证据索引

SDD 目录：`/Users/jarvis/Documents/tuvis-remote-web-integration/.superpowers/sdd/2026-12-02-remote-web-closeout-remaining-design/`。以下文件名均相对此目录；仅根据指定记录和目录中文件名标注，未读取其他报告。

- `progress.md` — 完整账本、D55 评审原文、最终指纹。
- `ttl-send-fix-report.md` — TTL watcher Send-error 修复报告；账本 D1。
- `c00-report.md` — C00 保留门禁报告；账本 D2。
- `c01d-report.md` — C01d 报告；内容未记录。
- `c03-report.md` — C03 报告；内容未记录。
- `c04-report.md` — C04 报告；内容未记录。
- `c05-report.md` — C05 报告；内容未记录。
- `c06-report.md` — C06 报告；内容未记录。
- `c06-protocol-design.md` — C06 round-numbered checkpoint 协议设计；账本 D23b。
- `c07-report.md` — C07 报告；内容未记录。
- `c08-report.md` — C08 报告；内容未记录。
- `c08b-report.md` — C08b 报告；内容未记录。
- `c07c08b-report.md` — C07/C08 报告；内容未记录。
- `c09-report.md` — C09 报告；内容未记录。
- `c13-report.md` — C13 报告；内容未记录。
- `c14-report.md` — C14 报告；内容未记录。
- `rust-batch-report.md` — Rust 批次报告；内容未记录。
- `c15-c04-matrix.md` — C04 写路由范围、门禁和 session-create 接线记录。
- `c15-frontend-confirmed.md` — D56 新建会话专项及 format/lint 结果。
- `c15-frontend-fixes.md` — 前端修复报告；内容未记录。
- `c15-in-scope-fixes.md` — 范围内修复报告；内容未记录。
- `c15-tracked-regressions.md` — tracked 回归报告；内容未记录。
- `c15-write-safety.md` — 写安全报告；内容未记录。
- `c15-rust-fixes.md` — Rust 修复报告；内容未记录。
- `c15-rust-last.md` — Rust 收尾、Windows clippy 和链接问题。
- `final-review.md` — 不存在；评审原文在 `progress.md` D55。
- `c15-rust-complete.md` — 不存在；D48 结果在 `progress.md`。
- `c10-report.md` — 账本明确称无此文件；证据为 `c10-shots/computed.json` 和 D12。
- `brief-c01.md` 至 `brief-c14.md` — 各任务简报；内容未读取。
- `c10-shots/`、`c11b-shots/`、`c12-shots/`、`c14-shots/` — 账本所引截图和 C10 测量证据；另有 `docs/engineering/evidence/c11-gallery/`。

记录引用的 `/tmp/c15*` 日志：

- `/tmp/c15_fe_test.log` — 初次前端完整测试。
- `/tmp/c15_fe_lint.log` — 初次前端 lint。
- `/tmp/c15_clippy.log` — 初次 Rust clippy。
- `/tmp/c15_fmt.log` — 初次 Rust fmt。
- `/tmp/c15f_lint3.log` — C04 矩阵阶段 lint。
- `/tmp/c15f_fmt3.log` — C04 矩阵阶段 format。
- `/tmp/c15r_win.log` — Windows 链接失败，`:365` 报导出序号。
