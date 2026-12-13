# ZCode 4.2.0.11320 在 macOS 上的协作模式候选

2026-12-13，仅检查本机已安装的桌面发行包。目标是通过原有官方桥接切换既有会话的协作模式。未连接用户会话、触发写入或启动新实例。

- N1 发行包。核对 ZCode.app 的 Contents/Info.plist，短版本 4.2.0，构建 4.2.0.11320。
- N2 实例归属。本次没有绑定运行实例。实际使用仍要求当前连接、账户、会话与代际匹配。
- N3 静态契约。只读解包 Resources/app.asar，核对 out/host/index.js 及 out/host/chunk-LKOZGWCO.js 的 hello、clientHello.protocolVersion（3）、switchCollaborationMode、sessionId、baseRevision、mode 和 config.mode、planEnabled。枚举含 build、edit、plan、yolo、guarded。沿用原有可选集，兼容读值 edit 不新增为写入目标。
- N4 语义回执。未实机切换。仅在 macOS 精确构建、协议 3 下登记 Mode 的 InterfaceMatched，运行时要求方法与配置形状齐全，降级账本优先。保留空闲、待处理项、版本冲突和扩权确认检查。动作后须回读同一目标的配置，未知结果不自动重发。

后续真机核对可在隔离测试会话中记录原模式，切至计划并对照官方界面和回读值，再按原权限确认流程恢复。未覆盖 Windows、其他构建、消息或队列操作。
