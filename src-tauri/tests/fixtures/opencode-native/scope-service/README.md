# OpenCode scope 原生测试夹具

此独立、不可发布的 Cargo 包仅供 macOS OpenCode 回归测试。它不参与应用依赖、构建或发布。

## 为什么独立服务进程

在 Intel macOS CI 的同一候选 97c5fac 上，原夹具将整个 libtest 复制成名为 `opencode` 的服务，镜像 403121448 字节。单例取证记录：

- 进入摘要阶段：观察年龄 481 ms；
- 完成真实二进制摘要：观察年龄 22018 ms；
- 最终选窗：观察年龄 22022 ms，已超过原生产鲜度 15000 ms。

因此改为小型真实服务二进制，生产鲜度、完整 SHA-256、进程代际、原窗及内核对端核验均不变。64 MiB 仅是测试夹具体积上限，远低于已证实出问题的原镜像体积；不是生产许可条件或放宽时限。

## 构建与验收

在 `src-tauri` 目录执行：

```bash
cargo build --locked --offline --manifest-path tests/fixtures/opencode-native/scope-service/Cargo.toml --target-dir target/opencode-scope-fixture
cargo test --locked --offline --manifest-path tests/fixtures/opencode-native/scope-service/Cargo.toml --target-dir target/opencode-scope-fixture --test physical_service -- --nocapture
cargo test --locked --features opencode-coordinator-tests --lib opencode_native -- --test-threads=4
```

夹具锁文件取自主工程已锁定的依赖版本及校验和。CI 在主工程 libtest 已编译之后编译夹具，因此可离线复用已下载依赖。日常直接执行最后一行也会由父测试首次使用时构建夹具一次；夹具独立 target-dir，不递归编译主工程。只从本次成功 Cargo 编译报告识别唯一真实、可执行的小镜像，无固定目录猜测、无外部可执行路径注入。

## 守卫与测试覆盖

- 父测试把本次 Cargo 产物真实复制到各自临时根目录的 `opencode`，先核真实服务 PID、路径及镜像全量 SHA，随后才创建 PTY 与采集鲜度。
- 夹具只认专用 argv `scope-serve` / `scope-replace`，不使用真实 CLI 的裸 `serve`、`--server` 或 `--session`；生产全局服务计数对这两种夹具入口不计数（旧 libtest argv 也不计数），保持并行套件隔离。不改变真实 socket/bridge 对端验证。
- 原服务的 HTTP、Unix bridge、同 PID alternate-port、创建会话、换代服务和故障注入协议由 `src/protocol.rs` 原样承载；共享会话/消息数据在 `src/data.rs`。替代服务仍是独立 PID，不借用原桥确认。
- 删除旧 libtest 重入的 `ROOT_ENV` 分支共 66 处：scope 测试 58 处（其中 replacement/fix1 helper 各 1），queue 3 处，created queue 3 处，files 2 处。retract 使用已固定的 fix1 helper。父测试不再依赖环境变量返回跳过自身断言，所有原场景保留。
- 原父进程 `OwnedChild` 清理及 PTY SIGHUP/90 秒 alarm 不变。独立夹具自测也只启动测试临时目录里的子进程，并通过独占守卫 kill/wait 清理。
- 独立自测覆盖真实镜像体积/全摘要、Cargo 产物错误拒绝，以及真实 Unix bridge 对端 PID、正常与已创建会话的同进程 TCP 读写、错误会话桥确认拒绝、同 PID alternate-port 和独立 replacement PID。
- 夹具自测不替代主应用原生回归（含安全负例）；受限执行器若不允许本机 socket 监听，真实连接部分必须在原生 CI 运行，不以纯逻辑测试冒充通过。
