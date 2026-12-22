// Tauri IPC 命令 - 按功能域拆分到子模块

// 开机自动启动（2026-10-11）：官方 autostart 插件命令封装（真值源 = OS 侧插件状态）
pub mod antigravity;
pub mod autostart;
pub mod data_management;
// DSH 本机管理 IPC（2026-10-29 计划 T05）：§2.4 九命令（按字母序排在 data_management 之后）
pub mod dsh;
// 导出落盘（计划① Task 21，契约 §3 新增 2 条命令；按字母序排在 data_management 之后）
pub mod export;
pub mod manifest;
pub mod mcp;
pub mod notification;
pub mod pet;
pub mod plugin;
pub mod preset;
pub mod resource;
pub mod screenshot;
pub mod session;
pub mod settings;
pub mod skill;
// TPS 短时抽样（2026-10-24 计划 Task 7）：调度/查询/租约/一次统计七命令（按字母序排在 skill 之后）
pub mod tps;
// 用量域（计划① Task 20）：6 条查询/设置命令（按字母序排在 skill 之后）
pub mod usage;
// 用量看板 V2（Task 5）：身份 / Token / 计费配置命令
pub mod usage_v2;
// 升级检查（prerelease 渠道）：GitHub 发现层 + 动态端点安装 + 临时残留清理
pub mod updater;
// ZCode 统一远控的官方链接配置（A4）：桌面端读写命令，校验单点在 services::zcode_control
pub mod zcode_remote;
// 四页工作区导航（2026-10-26 计划 Task 7）：请求/peek/ack 三命令（按字母序排在 updater 之后）
pub mod workspace;

pub use screenshot::capture_window_screenshot;
pub use session::get_all_sessions;
