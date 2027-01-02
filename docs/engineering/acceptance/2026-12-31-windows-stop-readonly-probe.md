# #239 Windows 原窗口 Stop：只读取证交接（T2）

**这不是停止按钮的真机验收证明。** 本候选 Windows 生产 profile 是空表。运行下列命令不启动 Codex、不切换窗口、不按按钮；即使两次采样等值也不会打开远程写权限。

在安装官方 Codex、可使用 MSVC Rust 的 Windows 11 电脑上，进入本候选的 `src-tauri`。只用自建无敏感信息的测试会话，不必分享真实会话 ID、控件原始 ID、窗口标题、用户目录、截图或提示词。

```powershell
cargo test --target x86_64-pc-windows-msvc --test codex_stop239_windows_probe -- --ignored --nocapture
```

- **第一次不填任何值即可运行。** 每个可核实的可见官方包窗口分别报告包构建、UIA culture、是否完整读完树、Button 总数、UIA 显式返回已启用、可见且支持 Invoke 三项布尔值的数量。缺少属性时整棵树不算完整。preflight_same_login_and_unlocked 仅说明枚举开始时核实通过；same_login_and_unlocked 为 Some(true) 才说明完整遍历后的最后一次宿主核实也通过，为 None 则最后状态未证。没有完整样本则命令失败；完成采样不等于 G-live-read 或功能通过。
- **定向比对，不做猜测。** 仅在已从实测确认目标语义时，设置本机环境变量 `TUVIS_STOP239_LABEL`（确切控件名）、`TUVIS_STOP239_CONTROL_ID`（确切 AutomationId）。如实测还暴露 *实际加载* 的 thread 及 *活动* turn 的祖先 AutomationId，可给出 `TUVIS_STOP239_THREAD_ANCHOR`、`TUVIS_STOP239_TURN_ANCHOR`。未知留空；它们只是比较值，不是授权凭据，不写入 profile，不打印原值。缺锚点时不得拿标题、唯一窗口、其它会话列表里的相同字符串顶替。
- **切换采样。** `$env:TUVIS_STOP239_SAMPLES='3'` 后运行同一命令。在采样间隔由人切换 A → 同名 B、A/T1 → A/T2，另测锁屏、退出、重开。保存每次的构建、语言、操作顺序及已脱敏输出。`same_named_button_runtime_id_as_previous` 与 `same_named_button_parent_chain_as_previous` 分别比较叶节点身份及不包含叶节点的父链，可在原锚点已消失时仍揭示按钮重复使用；`None` 不是“没有复用”。`both_on_candidate_chain` 仅说明人工提供的等值位于该按钮祖先上，不证明这些节点属于活动回合。禁止用它单独作为生产凭据。
- 如遇 `incomplete_tree`、`probe_deadline`、锁屏、外部 renderer 归属不能核实、泛用控件可跨回合重定向、没有活跃 thread/turn 见证：记为「受限」，保持禁用。生产只接受与绑定 PID/创建时间、登录会话/交互桌面、HWND、包构建和语言均一致的完整树；深度上限 48、节点上限 12000；不以部分树/控件消失证明唯一或已中断。候选窄通道还需在同一官方进程代际内完整枚举窗口，并给每个相关窗口提供正向的活动 thread/turn 见证；另一个窗口无证、同 thread 或同 turn、隐藏或不可归属窗口未有排除证据、枚举前后窗口集合变化均拒绝。无实机样本时不会臆定哪些辅助 HWND 可以排除。跨进程 UIA 不提供 expected-turn CAS。
- G-live-read 由独立审阅核对，满足条件才能评估另外的隔离型一次写试验；此探针及其环境变量没有写入口。未经 G-live-write 与单独代码审阅，不增加生产 profile。请在桌面手动停止不受支持的原回合。
