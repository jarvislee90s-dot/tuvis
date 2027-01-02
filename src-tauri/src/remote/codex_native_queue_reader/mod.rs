//! Windows 官方 Codex App 原生队列 · 隔离读者。
//!
//! 设计依据：`docs/engineering/decisions/2026-12-08-native-queue-p1-r6-reader-plan.md`
//! §2–§4、§6、§9，与 Task 1 接线设计
//! `docs/engineering/decisions/2026-12-09-codex-native-task1-reader-wiring-design.md`。
//! 父进程持有期望定位描述、准入与账本权限；每次读取启动一个**新进程**，只执行
//! 一个固定操作，在本次绑定内完成校验/消费，明确关闭 SQLite、释放 pin 后才写
//! 响应并正常退出。父进程只接受完整响应、EOF、相符退出与正常回收。
//!
//! # Task 1 边界
//!
//! - 只交付：生产候选宿主的首分支、协议 v1、七操作真实业务（绑定、正文/忙闲/
//!   水位/追加证据）、父端 `ProcessReaderClient` 监督器与预算。
//! - 两门 `VerifyWatermarkA` 的生产门位与 `ReadAppendEvidenceA` 的对账接线归
//!   Task 2；本模块只提供操作本身。
//! - 测试构建（`native-queue-reader-tests`，蕴含 `native-queue-e2e`）才接受
//!   `test` 字段与 ready/resume 停点；生产候选不编译/不接受。
//!
//! # 模块
//!
//! - [`protocol`]：4 字节小端长度 + UTF-8 JSON 单帧、信封、七操作 DTO、严格校验。
//! - [`reader_host`]：`main.rs` 第一分支命中的纯同步单请求宿主（无 Tauri/日志/监听）。
//! - [`reader_client`]：父端端口与 `ProcessReaderClient::run_once` 监督器。
//! - `windows_process`：CreateProcess/私有管道/句柄清单/Job Object。
//! - 绑定内核：`remote::codex_native_queue_identity::bound`（私有，宿主只经
//!   `execute_reader_operation` 调用）。

pub mod protocol;
pub mod reader_client;
mod reader_host;
mod stop_deadline;
pub(crate) mod stop_proof;
#[cfg(all(windows, feature = "codex-ordinary-native"))]
mod stop_read_proof;
// Task 1：启动范围对位（父端私有启动描述 + reader 侧核对）需要从
// `codex_native_queue_identity`（绑定内核的父模块）访问，故提升为 `pub(crate)`；
// 其余内容仍是模块私有，不构成对外 API。
#[cfg(target_os = "macos")]
pub(crate) mod posix_process;
#[cfg(windows)]
pub(crate) mod windows_process;

// 跨平台统一进程层别名：Windows 委托 `windows_process`，macOS 委托 `posix_process`。
#[cfg(target_os = "macos")]
pub(crate) use posix_process as process;
#[cfg(windows)]
pub(crate) use windows_process as process;

pub use protocol::RESERVED_ARG;
pub use reader_host::dispatch_process_args;
