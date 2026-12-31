//! 消息、pending 与 inbox 的权威只读投影（计划任务 4）。
//!
//! 纪律：
//!
//! * **只读**：本模块只调用 [`NativeClient::read_json`] 与
//!   [`NativeClient::read_events`]；任何写能力都在后续任务里由动作账本持有，这里连
//!   `write_once` 都不引用。投影层自己**不建** `reqwest::Client`——唯一 HTTP 通道是
//!   任务 3 的 [`NativeClient`]。
//! * **代际优先**：每次投影都重读登记文件；`RuntimeKey` 变化即新代际：旧连接作废、
//!   旧 SSE 停止、投影缓存清空。每代最多一条投影 SSE，事件只触发**只读重建**。本次审批的临时取证流不参与投影。
//! * **证据分级**：分页读只有走到游标耗尽才算完整；部分历史可以展示，但
//!   [`NativeHub::delivery_evidence`] 为 false，调用方不得用「列表里没有某 id」证明
//!   未投递。pending 读失败或回执目录不是本会话时，返回受控错误，**不**降级成空列表。
//! * **token 只随身份/内容变化**：`binding_token` 锚定服务代际 + 会话 id + 归一目录；
//!   `context_token` 再锚定该项内容（表单 `content_hash`）。消息增长不轮换，
//!   回答过程中新消息不会把 token 作废。
//! * **生命周期**：`NativeHub::new` 只是惰性容器（不发现、不连接、不启任务）；
//!   SSE 与缓存只在有订阅者时存活，最后一个订阅者离开后释放；`shutdown` 停止上游并
//!   关闭所有订阅频道。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

#[cfg(any(windows, target_os = "macos"))]
use crate::adapter::opencode::OpenCodeSummaryState;
use crate::remote::attachments::attachment_dir;
use crate::remote::content::SessionMessage;
use crate::remote::pairing::DeviceStore;
use crate::session::Session;

use super::actions::NativeActionStore;
use super::bridge::{BridgePaths, BridgeRuntime, BridgeStatus};
use super::client::{NativeClient, MAX_RESPONSE_BYTES};
#[cfg(test)]
use super::contract::evaluate_contract;
use super::contract::parse_form;
use super::discovery::{bind_session, discover};
use super::types::{
    codes, Capabilities, DeliveryKind, DiscoveryInput, FieldKind, FormAnswerValue, FormField,
    FormSpec, InboxView, NativeAgentOption, NativeAgentView, NativeError, NativeFileView,
    NativeFormAnswerView, NativeFormResult, NativeOperationId, NativeTarget, PendingView,
    PublicNativeView, RuntimeKey, ServiceDescriptor,
};

/// 桥 start/stop 共用的进程内串行锁（局部 static 会各自独立，不能互斥）。
static BRIDGE_LIFECYCLE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// 桥命令（安装/重载/卸载/远控启停）被更新一代生命周期超越时的统一错误码。
pub const BRIDGE_LIFECYCLE_SUPERSEDED: &str = "OPENCODE_BRIDGE_LIFECYCLE_SUPERSEDED";
/// 生产停服等待旧 HTTP 任务与桥释放的统一上限；超时不是释放成功。
const BRIDGE_SHUTDOWN_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// 服务信息（代际互证用）。
const INFO_PATH: &str = "/api/info";

/// C1：对**实际写通道**重新执行完整服务身份核对（pid/version/urls 与代际锚互证）。
///
/// 快照时的核对与 claim 之间隔着会话锁等待与操作特有读取——期间同端口接收方可能
/// 已被换成冒名服务（登记与原 PID 事实仍可读，共享 DB 使后续会话读取也可能成功），
/// 只有写通道自己的 `/api/info` 能证伪。在全部异步等待与操作特有读取结束之后、
/// claim 之前调用；读不到身份即拒绝（fail-closed，零写出）。
pub(crate) async fn reverify_write_channel_identity(source: &Source) -> Result<(), NativeError> {
    let info = source.client.read_json(INFO_PATH, &[]).await?;
    super::discovery::verify_service_info(&info, &source.descriptor)
}
/// 契约（能力判定）来源；每个代际只读一次。
const OPENAPI_PATH: &str = "/openapi.json";
/// 全局 pending 集合端点：必须带 `location[directory]`（任务 0 回填第 6 条）。
const GLOBAL_FORM_PATH: &str = "/api/form";
const GLOBAL_PERMISSION_PATH: &str = "/api/permission/request";
/// 作用域参数是 deepObject，裸 `location=` 任务 0 已证为 400。
const SCOPE_QUERY_KEY: &str = "location[directory]";
/// 模型清单（只读展示名解析；不参与任何写入/能力判定）。
const MODEL_LIST_PATH: &str = "/api/model";
/// 单页响应超限时的降档阶梯：同一 cursor 依次折半 20→10→5→2→1（R3）。
const MESSAGE_LIMIT_LADDER: [usize; 5] = [20, 10, 5, 2, 1];
/// 单页消息条数（服务端 `limit`，任务 0 已证分页参数）：取阶梯首档，避免两处常量漂移。
const MESSAGE_LIMIT: usize = MESSAGE_LIMIT_LADDER[0];
/// 基础投影预算 20 页。仅已核验的 macOS 托管原窗允许沿严格游标链继续补齐。
const MAX_MESSAGE_PAGES: usize = 20;
/// 单次投影最多发出的页请求数：成功页预算 × 阶梯长度。降档重试不占页预算，但总量
/// 有界，不会因为服务端持续回超限或游标异常而无限重试。
const MAX_MESSAGE_PAGE_ATTEMPTS: usize = MAX_MESSAGE_PAGES * MESSAGE_LIMIT_LADDER.len();
/// 无订阅时的释放检查周期。
const REAP_INTERVAL: Duration = Duration::from_millis(100);
/// 上游收尾等待上限（只用于让连接干净关闭，不影响任何读预算）。
const PUMP_DRAIN: Duration = Duration::from_millis(500);

/// 与 actions::is_agent_id 同形态；列表展示和实际可切换目标用同一判据。
fn agent_id_shape_ok(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn session_agent(root: &Value, contract: Option<&Value>) -> Result<Option<String>, NativeError> {
    match root.get("agent") {
        None if contract.is_some_and(super::contract::session_agent_optional) => Ok(None),
        Some(Value::String(id)) if agent_id_shape_ok(id) => Ok(Some(id.clone())),
        _ => Err(contract_missing("invalid current session agent")),
    }
}

// 逐窗 GET 已有本次契约。共享动作和历史路径仅在需要判断缺省语义时补读原连接。
pub(super) async fn checked_session_agent(
    root: &Value,
    client: &NativeClient,
    digest: &str,
) -> Result<Option<String>, NativeError> {
    if root.get("agent").is_some() {
        return session_agent(root, None);
    }
    let doc = client.read_json(OPENAPI_PATH, &[]).await?;
    if super::client::contract_sha256(&doc) != digest {
        return Err(contract_missing("session agent contract changed"));
    }
    session_agent(root, Some(&doc))
}

pub(super) fn primary_agents(
    list: &Value,
    directory: &str,
) -> Result<Vec<NativeAgentOption>, NativeError> {
    if list.pointer("/location/directory").and_then(Value::as_str) != Some(directory) {
        return Err(NativeError::new(
            codes::OC_DIRECTORY_MISMATCH,
            "agent list directory mismatch",
        ));
    }
    let invalid = || contract_missing("agent list is invalid");
    let agents = list
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(invalid)?;
    let mut ids = std::collections::HashSet::new();
    let mut options = Vec::new();
    for agent in agents {
        let id = agent
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(invalid)?;
        let name = agent
            .get("name")
            .and_then(Value::as_str)
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(invalid)?;
        let hidden = agent
            .get("hidden")
            .and_then(Value::as_bool)
            .ok_or_else(invalid)?;
        let mode = agent
            .get("mode")
            .and_then(Value::as_str)
            .ok_or_else(invalid)?;
        if !ids.insert(id) || !matches!(mode, "primary" | "subagent" | "all") {
            return Err(invalid());
        }
        if !hidden && mode == "primary" && agent_id_shape_ok(id) {
            options.push(NativeAgentOption {
                id: id.to_owned(),
                name: name.to_owned(),
                description: agent
                    .get("description")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            });
        }
    }
    Ok(options)
}

fn contract_missing(message: &str) -> NativeError {
    NativeError::new(codes::OC_CONTRACT_MISSING, message)
}

fn stopped() -> NativeError {
    NativeError::new(codes::OC_TRANSPORT_FAILED, "opencode native hub is stopped")
}

/// 监听代际已前进（pause/shutdown 之后）：本次投影属于旧监听，不得发布到新监听。
fn detached() -> NativeError {
    NativeError::new(
        codes::OC_TRANSPORT_FAILED,
        "opencode native listener generation changed",
    )
}

/// 阶段 (a)：**会话绑定本身**失败——原生会话记录缺 `location`，或它与绑定目录不符。
///
/// 这一层失败必须整包拒绝：拿不到可信的会话绑定，就没有任何可发布的正文基础。
/// 仅 Windows 逐窗投影（`windows_projection`）的附属读路径使用；本文件的正文投影
/// 直接用 [`session_binding_mismatch`]。
#[cfg(any(windows, target_os = "macos"))]
pub(super) fn session_binding_mismatch_for_children() -> NativeError {
    session_binding_mismatch()
}

fn session_binding_mismatch() -> NativeError {
    NativeError::new(
        codes::OC_DIRECTORY_MISMATCH,
        "native session binding does not match the bound directory",
    )
}

/// 同一个物理目录可以有不同的 OpenCode location。逐窗详情与看板预取共用逐字校验。
fn require_native_directory(expected: &str, actual: Option<&str>) -> Result<(), NativeError> {
    if actual == Some(expected) {
        Ok(())
    } else {
        Err(session_binding_mismatch())
    }
}

/// 阶段 (b)：**带作用域的附属读**（pending 列表）失败——回执缺 `location` 回显，
/// 或回显与本次请求的作用域不符。
///
/// 与 (a) 分开：正文与工具结果已经读到并可信，只有这张待处理列表不可用。
/// 调用方据此降级（正文照常发布、待处理项标记不可用），而不是整包拒绝。
fn pending_scope_mismatch() -> NativeError {
    NativeError::new(
        codes::OC_DIRECTORY_MISMATCH,
        "native pending scope does not match the bound directory",
    )
}

/// 阶段 (c)：回退/回执行**无法证明属于原会话**。
fn row_scope_unproven() -> NativeError {
    NativeError::new(
        codes::OC_DIRECTORY_MISMATCH,
        "native row cannot be proven to belong to the bound session",
    )
}

/// 生产发现读源：只读给定登记文件（不探其它路径、不起服务）。
fn read_state_file(path: &Path) -> Result<Vec<u8>, NativeError> {
    std::fs::read(path).map_err(|_| {
        NativeError::new(
            codes::OC_SERVICE_NOT_REGISTERED,
            "opencode background service is not registered",
        )
    })
}

/// 进程启动秒 → 代际毫秒锚：只做单位换算，不掺墙钟或 uptime。
///
/// `start_time()` 是「进程启动时刻距 UNIX_EPOCH 的整秒数」，同一进程每次读都相同，
/// 因此同一代际的 [`RuntimeKey`] / binding token 也恒定。0/不可用即 `None`
/// （发现侧 fail-closed 为 `OC_RUNTIME_UNVERIFIED`），绝不用当前时间顶替。
fn started_at_ms_from_started_secs(started_secs: u64) -> Option<i64> {
    let started_secs = i64::try_from(started_secs).ok()?;
    if started_secs <= 0 {
        return None;
    }
    started_secs.checked_mul(1000)
}

/// 生产进程事实：pid 的启动时刻（epoch 毫秒）。拿不到即返回 `None`（发现侧 fail-closed）。
fn production_process_fact(pid: u32) -> Option<i64> {
    let pid = sysinfo::Pid::from_u32(pid);
    let mut system = sysinfo::System::new();
    system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    let process = system.process(pid)?;
    started_at_ms_from_started_secs(process.start_time())
}

/// G3/C6 三形态代际事实：pid → [`ProcessFactProbe`]。
pub(crate) type GenerationFact = Arc<dyn Fn(u32) -> super::actions::ProcessFactProbe + Send + Sync>;

/// H2：单一事实机制对一个 pid 的一次**可区分**观测（生产探针的源级注入缝形态）。
///
/// 「可区分」= 观测自己声明属于哪一类：在场（是否可证启动时刻）、明确缺席、
/// 机制不可用。死亡判定只消费**明确缺席**；其余形态一律 fail-closed。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FactSighting {
    /// 在场且启动时刻可读（epoch 毫秒；只有 sysinfo 源能给）。
    Present(i64),
    /// 在场已正面证明但启动时刻不可证（sysinfo `start_time` = 0；libproc 读到
    /// 路径或 `EPERM`——后者是「进程存在但路径不可读」，存在性已被正面证明）。
    PresentUnprovenAge,
    /// 机制健康且明确报告无此 pid（正向缺席证据：sysinfo = 健康刷新下的 None；
    /// libproc = `ESRCH`）。
    Absent,
    /// 机制对该 pid 无法给出可区分回答（未识别错误/机制级失败）。
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    Unavailable,
}

/// 健康探针的「必真在场」只认正面在场形态（缺席/不可用都不算机制健康）。
fn fact_sighting_is_presence(sighting: FactSighting) -> bool {
    matches!(
        sighting,
        FactSighting::Present(_) | FactSighting::PresentUnprovenAge
    )
}

/// H2 生产三形态判定本体（源级注入缝）：目标 pid 的三形态由事实机制的观测组合。
///
/// * 主源正面报告在场 → [`ProcessFactProbe::Alive`]（lstart 可读）或
///   `ReadFailure`（在场但启动时刻不可证）——在场是安全方向，不咨询死亡机制；
/// * 主源报告目标缺席时，「缺席」只是**候选死亡**。双源形态（`crosscheck` =
///   `Some`，macOS 生产）要求**四证据齐备**才升级为
///   [`ProcessFactProbe::NoSuchProcess`]：主源目标缺席、交叉机制独立确认缺席、
///   两机制各自的自身健康探针都正面在场——单源缺席、交叉矛盾、任一机制健康
///   不可证一律 `ReadFailure`（能读取自身进程或服务登记，不能证明另一个
///   pid 已退出）；
/// * 单源形态（`crosscheck` = `None`，非 macOS 生产保持 G 轮既有语义）：主源
///   自身健康探针在场 + 目标缺席 ⇒ `NoSuchProcess`，机制健康也不可证 ⇒
///   `ReadFailure`（零收紧零放宽）。
fn production_generation_fact_with(
    target: u32,
    sysinfo_source: &dyn Fn(u32) -> FactSighting,
    crosscheck: Option<&dyn Fn(u32) -> FactSighting>,
) -> super::actions::ProcessFactProbe {
    use super::actions::ProcessFactProbe;
    let myself = std::process::id();
    match sysinfo_source(target) {
        FactSighting::Present(started) => ProcessFactProbe::Alive(started),
        // 在场但启动时刻不可证 / 目标观测不可用：死亡不可证（fail-closed）。
        FactSighting::PresentUnprovenAge | FactSighting::Unavailable => {
            ProcessFactProbe::ReadFailure
        }
        FactSighting::Absent => {
            let probe_healthy = fact_sighting_is_presence(sysinfo_source(myself));
            match crosscheck {
                None => {
                    if probe_healthy {
                        ProcessFactProbe::NoSuchProcess
                    } else {
                        ProcessFactProbe::ReadFailure
                    }
                }
                Some(crosscheck) => {
                    let cross_confirms = crosscheck(target) == FactSighting::Absent;
                    let cross_healthy = fact_sighting_is_presence(crosscheck(myself));
                    if probe_healthy && cross_healthy && cross_confirms {
                        ProcessFactProbe::NoSuchProcess
                    } else {
                        ProcessFactProbe::ReadFailure
                    }
                }
            }
        }
    }
}

/// macOS 非逐窗 `opencode_native` 附件上传签发 `opencode_upload_objects` 时使用的目标元数据。
#[cfg(target_os = "macos")]
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct MacosUploadTargetMeta {
    pub window_identity: String,
    pub window_pid: i64,
    pub window_creation: i64,
    pub window_boot: String,
    pub address: String,
    pub service_creation: i64,
}

/// 无逐窗参数的已绑定上传。捕获门返回的原窗，发布及签发时不允许重新选窗。
#[cfg(target_os = "macos")]
pub(crate) struct MacosUploadScope {
    pub target: NativeTarget,
    pub metadata: MacosUploadTargetMeta,
    route_version: i64,
    source: Arc<Source>,
    window: Option<super::binding_gate::LockedWindow>,
    click: Arc<MacClick>,
}

/// H2 源 A：sysinfo 单 pid 刷新（macOS 底层 = sysctl `KERN_PROC_PID`）。
/// 目标缺席（None）与机制级局部失效在此源**不可区分**——这正是缺席判据必须
/// 交叉确认的原因；机制健康由判定本体另行探测（自身 pid 必真在场）。
fn sysinfo_sighting(pid: u32) -> FactSighting {
    let pid = sysinfo::Pid::from_u32(pid);
    let mut system = sysinfo::System::new();
    system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    match system.process(pid) {
        Some(process) => started_at_ms_from_started_secs(process.start_time())
            .map(FactSighting::Present)
            .unwrap_or(FactSighting::PresentUnprovenAge),
        None => FactSighting::Absent,
    }
}

/// H2 源 B（macOS）：libproc `proc_pidpath`（libSystem，与 sysinfo 的 sysctl
/// 路径相互独立）。errno 语义自带可区分回答：返回 >0 = 在场且路径可读；
/// `ESRCH` = **明确无此 pid**（正向缺席证据）；`EPERM` = **在场**但路径不可读
/// （他用户进程，存在性已被正面证明）；其余 = 机制不可用。
#[cfg(target_os = "macos")]
fn proc_pidpath_sighting(pid: u32) -> FactSighting {
    const BUFFER_SIZE: u32 = 4096;
    let Ok(pid) = libc::c_int::try_from(pid) else {
        return FactSighting::Unavailable;
    };
    let mut buffer = vec![0i8; BUFFER_SIZE as usize];
    let written =
        unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr() as *mut libc::c_void, BUFFER_SIZE) };
    if written > 0 {
        return FactSighting::PresentUnprovenAge;
    }
    match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::ESRCH) => FactSighting::Absent,
        Some(libc::EPERM) => FactSighting::PresentUnprovenAge,
        _ => FactSighting::Unavailable,
    }
}

/// 生产三形态进程事实（G3 建形、H2 深化判据）。
///
/// macOS 生产 = **双源交叉**：sysinfo（源 A）+ libproc `proc_pidpath`（源 B）。
/// 目标 pid 的「缺席」只有在两个相互独立的内核机制一致报告缺席、且两机制各自
/// 的自身健康探针都正面在场时，才构成正向死亡证明（`NoSuchProcess`）；其余一切
/// 形态（正面在场 / 读取失败 / 单源缺席 / 双源矛盾 / 机制不健康）fail-closed 为
/// `ReadFailure`。非 macOS 生产保持 G 轮单源形态（自身健康探针对冲机制级失败），
/// 零行为变化。
fn production_generation_fact(pid: u32) -> super::actions::ProcessFactProbe {
    #[cfg(target_os = "macos")]
    let crosscheck: Option<&dyn Fn(u32) -> FactSighting> = Some(&proc_pidpath_sighting);
    #[cfg(not(target_os = "macos"))]
    let crosscheck: Option<&dyn Fn(u32) -> FactSighting> = None;
    production_generation_fact_with(pid, &sysinfo_sighting, crosscheck)
}

/// 两态事实 → 三形态事实的保守适配（注入构造的默认桥）：`Some(lstart)` ⇒
/// `Alive`；`None` ⇒ `ReadFailure`——两态缝无法区分「明确缺席 vs 通道失败」，
/// 一律按**读取失败**处理（G3 fail-closed：不做超出缝语义的猜测）。需要表达
/// 「明确无此 pid」的用例走 [`NativeHub::with_coordinator_facts`] 注入三形态缝。
fn generation_fact_from_two_state(fact: ProcessFact) -> GenerationFact {
    Arc::new(move |pid: u32| match fact(pid) {
        Some(started) => super::actions::ProcessFactProbe::Alive(started),
        None => super::actions::ProcessFactProbe::ReadFailure,
    })
}

/// 一个原生消息页 → 统一消息列表。
///
/// `seq` 是**本数组内**的稳定序号（去重之后才生成），不是跨请求身份；跨请求身份只有
/// 原生 `id`。`user` 的两种形态（顶层 `text` / `payload.text`）都必须保留。
pub fn project_messages(page: &Value) -> Result<Vec<SessionMessage>, NativeError> {
    let items = page
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| contract_missing("native message page has no data array"))?;
    project_records(items)
}

fn project_records(records: &[Value]) -> Result<Vec<SessionMessage>, NativeError> {
    Ok(project_records_with_seq(records)?.messages)
}

/// 一次消息投影 + 每条记录产生的**第一条**消息在消息数组里的下标。
///
/// 附件按消息 `seq` 关联：user 记录恰好产出一条消息，assistant 记录可能产出多条
/// （text/thinking/tool-call/tool-result）。保存记录起点后，附件映射不需要再猜消息
/// 与记录的对应关系。
struct MessageProjection {
    message_ids: BTreeMap<i64, String>,
    messages: Vec<SessionMessage>,
    /// 投影下标 → 该条 `question` 调用的正式答案（题目 + 答案文本）。
    question_answers: BTreeMap<i64, Vec<NativeFormAnswerView>>,
    /// 投影下标 → 该条 tool-call 的原生调用 id（`block.id`）。
    ///
    /// 表单结果的原生关联同时带 `messageID` 与调用 `id`：只有两者都对上才算同一组题。
    /// 同一消息里可能有多组提问，仅凭 messageID 无法区分——所以调用 id 必须透出。
    tool_call_ids: BTreeMap<i64, String>,
    /// 与 `records` 一一对应；`None` = 该记录不是消息（idle 等）。
    starts: Vec<Option<usize>>,
}

fn project_records_with_seq(records: &[Value]) -> Result<MessageProjection, NativeError> {
    let mut messages: Vec<SessionMessage> = Vec::new();
    let mut message_ids = BTreeMap::new();
    let mut tool_call_ids: BTreeMap<i64, String> = BTreeMap::new();
    let mut question_answers: BTreeMap<i64, Vec<NativeFormAnswerView>> = BTreeMap::new();
    let mut starts: Vec<Option<usize>> = Vec::with_capacity(records.len());
    for record in records {
        let start = messages.len();
        match record.get("type").and_then(Value::as_str) {
            Some("user") => {
                messages.push(SessionMessage {
                    event_id: None,

                    blocks: Vec::new(),
                    media: Vec::new(),
                    seq: 0,
                    role: "user".to_string(),
                    kind: "user".to_string(),
                    // 只有附件、没有正文的用户消息也保留（不丢记录），正文为空。
                    content: text_of(record).unwrap_or_default().to_string(),
                    ts: record.pointer("/time/created").and_then(Value::as_i64),
                    tool_name: None,
                    tool_args: None,
                    collapsed: false,
                });
            }
            Some("assistant") => {
                let ts = record.pointer("/time/created").and_then(Value::as_i64);
                project_assistant(
                    record,
                    ts,
                    &mut messages,
                    &mut tool_call_ids,
                    &mut question_answers,
                );
            }
            // `synthetic` = OpenCode 的系统注入记录（切 agent 时的模式提醒等，
            // 正文形如 `<system-reminder> You are in Plan mode … </system-reminder>`）。
            // 它不是用户消息、也不进待发队列（见 `read_inbox`），但属于会话可见历史的
            // 一部分：以默认折叠的过程消息（`kind="system-note"`）保留在正文区，
            // 包裹标签剥掉，只把提醒正文交给前端。没有正文的记录不产空消息。
            Some("synthetic") => {
                if let Some(text) = text_of(record) {
                    let body = strip_system_reminder_tags(text);
                    if !body.is_empty() {
                        messages.push(SessionMessage {
                            event_id: None,

                            blocks: Vec::new(),
                            media: Vec::new(),
                            seq: 0,
                            role: "assistant".to_string(),
                            kind: "system-note".to_string(),
                            content: body,
                            ts: record.pointer("/time/created").and_then(Value::as_i64),
                            tool_name: None,
                            tool_args: None,
                            collapsed: true,
                        });
                    }
                }
            }
            // `idle`（回合终态）、`agent-switched` 等是记录/状态，不是消息：只进 runtime_state。
            _ => {}
        }
        if let Some(id) = record
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            for index in start..messages.len() {
                message_ids.insert(index as i64, id.to_string());
            }
        }
        starts.push((messages.len() > start).then_some(start));
    }
    for (index, message) in messages.iter_mut().enumerate() {
        message.seq = index as i64;
    }
    Ok(MessageProjection {
        messages,
        starts,
        message_ids,
        tool_call_ids,
        question_answers,
    })
}

/// 附件名缺失时的受控占位：条目仍然展示，不因缺名被丢掉。
const ATTACHMENT_PLACEHOLDER: &str = "attachment";

/// 原生 user 消息的附件 → 按消息 `seq` 关联的最小展示视图（R5c）。
///
/// 只解析元数据；`data` 仅用于估算大小（不保留、不下发）。`preview_path` 只对
/// **canonical 后仍位于该会话 `.tuvis-attachments/<session_id>/` 内**的 `file://`
/// 产生；其他 URI（`data:`、`http(s):`、裸路径、越界路径）只给名称/类型/大小。
/// 任何异常形态（`files` 不是数组、条目不是对象、字段类型不对）都只跳过该条/该段，
/// 绝不让整份投影失败。
fn project_attachments(
    records: &[Value],
    projection: &MessageProjection,
    target: Option<&NativeTarget>,
) -> BTreeMap<i64, Vec<NativeFileView>> {
    // 受控根每次投影只归一一次；不存在/不可读 ⇒ 任何 URI 都不给 previewPath。
    let root = target.and_then(|target| {
        attachment_dir(&target.directory, &target.session_id)
            .canonicalize()
            .ok()
    });
    let mut files = BTreeMap::new();
    for (record, start) in records.iter().zip(&projection.starts) {
        // 附件只属于 user 消息（顶层 `files` 与 `payload.files` 两种形态）。
        if record.get("type").and_then(Value::as_str) != Some("user") {
            continue;
        }
        let Some(start) = start else {
            continue;
        };
        let views = attachment_views(record, root.as_deref());
        if !views.is_empty() {
            files.insert(*start as i64, views);
        }
    }
    files
}

/// 顶层 `files` 优先，退回 `payload.files`（读回是顶层、写应答在 payload）。
/// 顶层存在但为空数组时仍看 payload：空数组不携带任何附件，不应遮住另一形态。
fn attachment_entries(record: &Value) -> Option<&[Value]> {
    record
        .get("files")
        .and_then(Value::as_array)
        .filter(|files| !files.is_empty())
        .or_else(|| record.pointer("/payload/files").and_then(Value::as_array))
        .map(Vec::as_slice)
}

fn attachment_views(record: &Value, controlled_root: Option<&Path>) -> Vec<NativeFileView> {
    attachment_entries(record)
        .unwrap_or_default()
        .iter()
        .filter_map(|entry| attachment_view(entry, controlled_root))
        .collect()
}

fn attachment_view(entry: &Value, controlled_root: Option<&Path>) -> Option<NativeFileView> {
    // 非对象不是文件条目：跳过，不伪造一条「attachment」。
    let object = entry.as_object()?;
    let name = object
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| ATTACHMENT_PLACEHOLDER.to_string());
    let mime = object
        .get("mime")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|mime| !mime.is_empty())
        .map(str::to_string);
    // 只按 base64 字符数估算，不 decode、不保留内容。
    let size = object
        .get("data")
        .and_then(Value::as_str)
        .and_then(approximate_base64_bytes);
    let preview_path = object
        .get("uri")
        .and_then(Value::as_str)
        .or_else(|| {
            object
                .get("source")
                .and_then(|source| source.get("uri"))
                .and_then(Value::as_str)
        })
        .and_then(|uri| controlled_file_path(uri, controlled_root));
    Some(NativeFileView {
        name,
        mime,
        size,
        preview_path,
    })
}

/// base64 近似原始字节数：`长度 ×3/4`，尾部 `=` 不计（最多 2 个）。
fn approximate_base64_bytes(data: &str) -> Option<u64> {
    let trimmed = data.trim();
    if trimmed.is_empty() {
        return None;
    }
    let padding = trimmed
        .bytes()
        .rev()
        .take_while(|byte| *byte == b'=')
        .count()
        .min(2) as u64;
    Some(
        (trimmed.len() as u64)
            .saturating_mul(3)
            .saturating_div(4)
            .saturating_sub(padding),
    )
}

/// `file://` URI → 受控预览路径：只有 canonical 后位于会话附件目录内且确实是文件
/// 才返回；其余一律 None（不信任任意本机 URI，也不把越界路径下发给手机）。
fn controlled_file_path(uri: &str, controlled_root: Option<&Path>) -> Option<String> {
    let root = controlled_root?;
    let url = reqwest::Url::parse(uri.trim()).ok()?;
    if url.scheme() != "file" {
        return None;
    }
    let path = url.to_file_path().ok()?;
    let canonical = path.canonicalize().ok()?;
    if !canonical.starts_with(root) || !canonical.is_file() {
        return None;
    }
    Some(canonical.to_string_lossy().into_owned())
}

fn project_assistant(
    record: &Value,
    ts: Option<i64>,
    messages: &mut Vec<SessionMessage>,
    tool_call_ids: &mut BTreeMap<i64, String>,
    question_answers: &mut BTreeMap<i64, Vec<NativeFormAnswerView>>,
) {
    let Some(blocks) = record.get("content").and_then(Value::as_array) else {
        // 没有分块时退回顶层 `text`（与 user 侧同一条「不丢已确认内容」纪律）。
        if let Some(text) = text_of(record) {
            messages.push(assistant_text(text, ts));
        }
        return;
    };
    for block in blocks {
        match block.get("type").and_then(Value::as_str) {
            Some("text") => {
                let Some(text) = block.get("text").and_then(Value::as_str) else {
                    continue;
                };
                messages.push(assistant_text(text, ts));
            }
            Some("reasoning") => {
                let Some(text) = block.get("text").and_then(Value::as_str) else {
                    continue;
                };
                messages.push(SessionMessage {
                    event_id: None,

                    blocks: Vec::new(),
                    media: Vec::new(),
                    seq: 0,
                    role: "assistant".to_string(),
                    kind: "thinking".to_string(),
                    content: text.to_string(),
                    ts,
                    tool_name: None,
                    tool_args: None,
                    collapsed: true,
                });
            }
            Some("tool") => {
                let name = block
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("tool")
                    .to_string();
                let tool_args = block.pointer("/state/input").map(|input| input.to_string());
                let content = match block
                    .pointer("/state/error/message")
                    .and_then(Value::as_str)
                {
                    Some(error) => format!("{name}: {error}"),
                    None => name.clone(),
                };
                // 调用 id 与**这一条** tool-call 的投影下标绑定：必须在 push 之前取索引。
                // （不能用 content 顺序二次推断：completed 工具随后还会多推一条 tool-result，
                //   游标会从那里起错位，导致整条消息的 toolCallIds 全空——实机验证发现。）
                if let Some(call_id) = block
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                {
                    tool_call_ids.insert(messages.len() as i64, call_id.to_string());
                }
                let call_index = messages.len() as i64;
                // `question` 工具的正式答案随回合落在消息记录里（`state.metadata.answers`
                // + `state.input.questions`）。这是表单被删除后**唯一**可持久展示的来源，
                // 因此在这里就派生可读答案并绑定到本条 tool-call 的投影下标。
                if matches!(block.get("name").and_then(Value::as_str), Some("question")) {
                    if let Some(answers) = question_answers_from(block) {
                        if !answers.is_empty() {
                            question_answers.insert(call_index, answers);
                        }
                    }
                }
                messages.push(SessionMessage {
                    event_id: tool_call_ids.get(&call_index).cloned(),

                    blocks: Vec::new(),
                    media: Vec::new(),
                    seq: 0,
                    role: "assistant".to_string(),
                    kind: "tool-call".to_string(),
                    content,
                    ts,
                    tool_name: Some(name),
                    tool_args,
                    collapsed: true,
                });
                // R5a：终态工具结果也要成为一等消息（此前只有 input/error，前端只能
                // 自造 tool-result）。running 没有结果；未知 output 形态如实序列化，
                // 空/不可序列化则不伪造。H06 D1：collapsed 遵守 content.rs 契约——
                // 默认折叠只归 thinking / tool-call，tool-result 出场即展开
                // （运行态收起由前端「过程折叠」叠加层负责，wire 层不得整体折叠）。
                if block.pointer("/state/status").and_then(Value::as_str) == Some("completed") {
                    let output = block
                        .pointer("/state/output")
                        .or_else(|| block.pointer("/state/content"));
                    if let Some(text) = render_tool_output(output) {
                        messages.push(SessionMessage {
                            event_id: tool_call_ids.get(&call_index).cloned(),

                            blocks: Vec::new(),
                            media: Vec::new(),
                            seq: 0,
                            role: "assistant".to_string(),
                            kind: "tool-result".to_string(),
                            content: text,
                            ts,
                            tool_name: None,
                            tool_args: None,
                            collapsed: false,
                        });
                    }
                }
            }
            // 未覆盖的分块类型不猜语义：跳过，不让整份视图失败。
            _ => {}
        }
    }
}

/// 生产显式形态扫描：进程表 argv 匹配 `--server <url> --session <sid>`，且该 pid
/// 到 server 端口存在 ESTABLISHED 连接（argv 意图 + 实连复核，lsof 失败按无证据处理）。
fn production_explicit_scan(session_id: &str) -> Vec<(u32, Vec<String>)> {
    let system = sysinfo::System::new_all();
    let mut matched = Vec::new();
    for process in system.processes().values() {
        let args: Vec<String> = process
            .cmd()
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let Some((server, session)) = argv_server_session(&args) else {
            continue;
        };
        if session != session_id {
            continue;
        }
        let Some(port) = reqwest::Url::parse(&server)
            .ok()
            .and_then(|url| url.port_or_known_default())
        else {
            continue;
        };
        if !desktop_process_connected(process.pid().as_u32(), port) {
            continue;
        }
        matched.push((process.pid().as_u32(), args));
    }
    matched
}

#[cfg(any(windows, target_os = "macos"))]
fn windows_target_unverified() -> NativeError {
    NativeError::new(
        codes::OC_RUNTIME_UNVERIFIED,
        "the OpenCode window's local service connection could not be verified",
    )
}

#[cfg(any(windows, target_os = "macos"))]
fn windows_socket_addr(
    url: &reqwest::Url,
    observed_ip: std::net::IpAddr,
) -> Option<std::net::SocketAddr> {
    if url.scheme() != "http"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let host = url.host_str()?;
    let ip: std::net::IpAddr = if host.eq_ignore_ascii_case("localhost") {
        observed_ip
    } else {
        host.trim_matches(['[', ']']).parse().ok()?
    };
    ip.is_loopback()
        .then(|| std::net::SocketAddr::new(ip, url.port_or_known_default().unwrap_or(80)))
}

/// 预读当前存活的已登记服务身份提示 `(addr, pid)`，供 `established_service_peer_detailed`
/// 识别合法登记服务；最终凭据与归属校验仍由调用方在选出 `actual` 后严格复核。
#[cfg(any(windows, target_os = "macos"))]
fn windows_registered_identity_hint(
    input: &super::types::DiscoveryInput,
    process_fact: &dyn Fn(u32) -> Option<i64>,
) -> Option<(std::net::SocketAddr, u32)> {
    let bytes = std::fs::read(&input.state_file).ok()?;
    let descriptor = discover(input, &|_| Ok(bytes.clone()), process_fact).ok()?;
    let addr = windows_socket_addr(
        &descriptor.endpoint,
        std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
    )
    .filter(|addr| addr.port() != 0)?;
    Some((addr, descriptor.runtime.pid))
}

/// 一次读取登记快照；无法判断其与当前服务关系时拒绝，不能回退显式凭据。
#[cfg(any(windows, target_os = "macos"))]
fn windows_registered_for_peer(
    input: &super::types::DiscoveryInput,
    process_fact: &dyn Fn(u32) -> Option<i64>,
    peer: std::net::SocketAddr,
) -> Result<Option<ServiceDescriptor>, NativeError> {
    let bytes = match std::fs::read(&input.state_file) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(windows_target_unverified()),
    };
    let summary = super::discovery::parse_registration_summary(&bytes)
        .ok_or_else(windows_target_unverified)?;
    let endpoint =
        reqwest::Url::parse(&summary.endpoint).map_err(|_| windows_target_unverified())?;
    let address = windows_socket_addr(&endpoint, peer.ip())
        .filter(|address| address.port() != 0)
        .ok_or_else(windows_target_unverified)?;
    match discover(input, &|_| Ok(bytes.clone()), process_fact) {
        Ok(descriptor) => Ok(Some(descriptor)),
        Err(_) if address != peer => Ok(None),
        Err(_) => Err(windows_target_unverified()),
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn windows_explicit_endpoint(pid: u32) -> Result<Option<reqwest::Url>, NativeError> {
    super::platform_target::explicit_endpoint(pid)
}

/// 生产显式形态凭据读取：**客户端**进程环境的 `OPENCODE_PASSWORD`。
/// 读不到/为空 = fail closed，生产来源真机验收归 R4。
fn production_process_env(pid: u32, key: &str) -> Option<String> {
    let mut system = sysinfo::System::new();
    let pid = sysinfo::Pid::from_u32(pid);
    // sysinfo 默认刷新集合**不含 environ**（macOS 仅显式启用才填充）——必须
    // specifics + with_environ(UpdateKind::Always)，否则凭据恒缺失、显式路径恒拒。
    system.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::Some(&[pid]),
        true,
        sysinfo::ProcessRefreshKind::nothing().with_environ(sysinfo::UpdateKind::Always),
    );
    let process = system.process(pid)?;
    process.environ().iter().find_map(|entry| {
        let rendered = entry.to_string_lossy();
        let (name, value) = rendered.split_once('=')?;
        let matched = if cfg!(windows) {
            name.eq_ignore_ascii_case(key)
        } else {
            name == key
        };
        (matched && !value.is_empty()).then(|| value.to_string())
    })
}

/// 生产显式形态服务信息读取：向 argv 指认端点带凭据 GET `/api/info`。
/// 凭据核对内含于该读（401 = 凭据代际消失 → `OC_UNAUTHORIZED`，绝不重放写）。
/// 在 `fetch_explicit_service_info` 的 spawn_blocking 内执行（reqwest blocking）。
fn production_explicit_info_fetch(
    endpoint: reqwest::Url,
    password: String,
) -> Result<Value, NativeError> {
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        // Policy::none：不跟随重定向（与 NativeClient 同规则）——argv 端点虽已验证
        // 回环，但 302 Location 可指向外部地址；urls 核对发生在请求之后拦不住越界
        // 访问，Basic 头也不允许被搬到别的主机/端口。
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .map_err(|_| {
            NativeError::new(
                codes::OC_TRANSPORT_FAILED,
                "explicit opencode info client failed",
            )
        })?;
    let url = format!("{}/api/info", endpoint.as_str().trim_end_matches('/'));
    let response = client
        .get(url)
        .basic_auth("opencode", Some(&password))
        .send()
        .map_err(|_| {
            NativeError::new(
                codes::OC_TRANSPORT_FAILED,
                "explicit opencode service is unreachable",
            )
        })?;
    if !response.status().is_success() {
        let code = if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            codes::OC_UNAUTHORIZED
        } else {
            // 3xx（重定向被禁后原样返回）与其余非 2xx 一样走受控状态错误。
            codes::OC_HTTP_STATUS
        };
        return Err(NativeError::new(
            code,
            "explicit opencode service info is unavailable",
        ));
    }
    let body = read_explicit_body_capped(response, super::client::MAX_RESPONSE_BYTES)?;
    serde_json::from_slice::<Value>(&body).map_err(|_| {
        NativeError::new(
            codes::OC_RESPONSE_INVALID,
            "explicit opencode service info is not valid JSON",
        )
    })
}

/// 显式身份读的响应体预算：先看声明长度，再按累计字节停下（与
/// `NativeClient::read_body_capped` 同一语义的 blocking 版；超限 `OC_RESPONSE_TOO_LARGE`）。
fn read_explicit_body_capped(
    mut response: reqwest::blocking::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, NativeError> {
    if response
        .content_length()
        .is_some_and(|length| length > max_bytes as u64)
    {
        return Err(super::client::response_too_large());
    }
    use std::io::Read;
    let mut body = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        let read = response
            .read(&mut chunk)
            .map_err(|_| super::client::transport_failed())?;
        if read == 0 {
            break;
        }
        if body.len() + read > max_bytes {
            return Err(super::client::response_too_large());
        }
        body.extend_from_slice(&chunk[..read]);
    }
    Ok(body)
}

/// 工具终态结果的展示文本：字符串原样；其它 JSON 序列化；空/null 不产出。
///
/// 只做**展示**，不解析业务语义；未知形态保留为 JSON 文本，避免把结构悄悄丢掉。
/// `question` 工具终态 → 可读答案（题目 + 答案文本）。
///
/// 数据形态（实机取证，OpenCode 2.2.5）：
/// `state.input.questions[] = {question, header?, options[]{label,description?}, multiple?}`
/// `state.metadata.answers = [["绿"], ["probe"]]`（按题序，每组是该题选中的 label 列表）。
///
/// 规则：只按官方 `answers` 展示；题目文本取 `question`（缺失时退回 `header`）；
/// 答案逐项用 `、` 并列；题数与答案组数不一致时**不猜**（返回 None，宁可缺失）。
fn question_answers_from(block: &Value) -> Option<Vec<NativeFormAnswerView>> {
    let questions = block.pointer("/state/input/questions")?.as_array()?;
    let answers = block.pointer("/state/metadata/answers")?.as_array()?;
    if questions.is_empty() || questions.len() != answers.len() {
        return None;
    }
    let mut out = Vec::with_capacity(questions.len());
    for (question, answer) in questions.iter().zip(answers) {
        let title = question
            .get("question")
            .and_then(Value::as_str)
            .or_else(|| question.get("header").and_then(Value::as_str))
            .map(str::trim)
            .filter(|text| !text.is_empty())?;
        let picked: Vec<String> = answer
            .as_array()?
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
            .collect();
        if picked.is_empty() {
            continue; // 该题没答：不展示空行（不等于「未作答」结论）
        }
        out.push(NativeFormAnswerView {
            title: title.chars().take(200).collect(),
            answer: picked.join("、"),
        });
    }
    if out.is_empty() {
        return None;
    }
    Some(out)
}

fn render_tool_output(output: Option<&Value>) -> Option<String> {
    match output? {
        Value::String(text) => {
            let trimmed = text.trim();
            (!trimmed.is_empty()).then(|| text.clone())
        }
        Value::Null => None,
        other => {
            let text = serde_json::to_string(other).ok()?;
            (!text.trim().is_empty()).then_some(text)
        }
    }
}

fn assistant_text(text: &str, ts: Option<i64>) -> SessionMessage {
    SessionMessage {
        event_id: None,

        blocks: Vec::new(),
        media: Vec::new(),
        seq: 0,
        role: "assistant".to_string(),
        kind: "assistant".to_string(),
        content: text.to_string(),
        ts,
        tool_name: None,
        tool_args: None,
        collapsed: false,
    }
}

/// 消息正文：顶层 `text` 优先，其次 `payload.text`（任务 0 实证的两种 user 形态）。
fn text_of(value: &Value) -> Option<&str> {
    value
        .get("text")
        .and_then(Value::as_str)
        .or_else(|| value.pointer("/payload/text").and_then(Value::as_str))
}

/// OpenCode `session.synthetic` 记录的系统提醒 XML 包裹标签。
const SYSTEM_REMINDER_OPEN: &str = "<system-reminder>";
const SYSTEM_REMINDER_CLOSE: &str = "</system-reminder>";

/// 剥掉 `<system-reminder>…</system-reminder>` 包裹，只留内部正文。
///
/// 判据（按形态、不猜语义）：
/// - 有成对包裹 → 取**第一段**内部正文（trim；多段时第一段即当前生效提醒）；
/// - 只有开标签、没有闭标签 → 取开标签之后的全部文本（trim）；
/// - 没有标签（上游可能注入裸文本）→ 原样 trim 返回；
/// - 孤立闭标签按分隔符丢掉；
/// - 正文为空白（如 `<system-reminder>   </system-reminder>`）→ 返回空串，
///   调用方据此跳过，不产空消息。
///
/// 任何分支下返回文本都**不含** `<system-reminder>` 标签（验收条件：标签不展示给用户）。
fn strip_system_reminder_tags(text: &str) -> String {
    match text.find(SYSTEM_REMINDER_OPEN) {
        Some(start) => {
            let rest = &text[start + SYSTEM_REMINDER_OPEN.len()..];
            match rest.find(SYSTEM_REMINDER_CLOSE) {
                Some(close_rel) => rest[..close_rel].trim().to_string(),
                // 只有开标签：其后全部算提醒正文（仍需去掉可能残留的闭标签）。
                None => rest.replace(SYSTEM_REMINDER_CLOSE, "").trim().to_string(),
            }
        }
        // 无开标签：裸文本照常展示，孤立闭标签当分隔符丢掉。
        None => text.replace(SYSTEM_REMINDER_CLOSE, "").trim().to_string(),
    }
}

/// 回合状态（**仅展示**）：尾部 `idle` 记录是原生回合终态标记，其余视为仍在进行。
/// 它不参与投递判定，也不把待答表单变成已答。
///
/// 当前会话模型（只读展示）：只接受 `data.model` 的 `{id, providerID, variant?}` 完整
/// 可读形态；任一必填字段缺失/空白/非字符串 → `None`（序列化省略）。**不猜**默认模型，
/// 也不拿消息级 `assistant.model` 顶替——那描述的是上一回合。
fn session_model_from(native: &Value) -> Option<super::types::NativeModelRef> {
    let model = native.pointer("/data/model")?;
    let id = model.get("id").and_then(Value::as_str)?.trim();
    let provider_id = model.get("providerID").and_then(Value::as_str)?.trim();
    if id.is_empty() || provider_id.is_empty() {
        return None;
    }
    let variant = model
        .get("variant")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.chars().take(64).collect());
    Some(super::types::NativeModelRef {
        id: id.chars().take(128).collect(),
        provider_id: provider_id.chars().take(128).collect(),
        variant,
    })
}

/// 模型展示名：`/api/model` 清单里按 `providerID + id` **精确且唯一**命中时取其 `name`。
///
/// 任何不确定（清单读失败、无命中、多条同名不同 provider、`name` 空白）都返回 `None`：
/// 前端据此只显示 id。**绝不**用相近名字或默认模型顶替当前模型。
async fn model_display_name(
    client: &NativeClient,
    reference: &super::types::NativeModelRef,
) -> Option<String> {
    let value = client.read_json(MODEL_LIST_PATH, &[]).await.ok()?;
    let items = value.get("data").and_then(Value::as_array)?;
    // 匹配用**未截断的原值**：截断后再比会把两个长 id 的前缀当成同一项（假命中）。
    let mut matched: Option<&str> = None;
    for item in items {
        let provider = item
            .get("providerID")
            .and_then(Value::as_str)
            .or_else(|| item.get("canonical").and_then(Value::as_str));
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .or_else(|| item.get("modelID").and_then(Value::as_str));
        if provider != Some(reference.provider_id.as_str()) || id != Some(reference.id.as_str()) {
            continue;
        }
        let name = item.get("name").and_then(Value::as_str).map(str::trim)?;
        if name.is_empty() || name.chars().count() > 128 {
            // 空白或超长展示名都按「不可用」处理（不截断、不伪造）。
            return None;
        }
        if matched.is_some() {
            // 同一 provider+id 出现多条（歧义）：不选，交给前端显示 id。
            return None;
        }
        matched = Some(name);
    }
    matched.map(str::to_owned)
}

/// 只读原始权限规则：不排序、不合并、不推断默认 effect；形状不完整时 known=false。
pub(super) fn permission_rules_from(
    native: &Value,
) -> (Vec<super::types::NativePermissionRule>, bool) {
    let root = native
        .get("data")
        .filter(|inner| inner.is_object())
        .unwrap_or(native);
    let Some(value) = root.get("permissions") else {
        // Session.Info.permissions 可选；缺席表示没有额外规则。
        return (Vec::new(), true);
    };
    let Some(items) = value.as_array() else {
        return (Vec::new(), false);
    };
    let mut rules = Vec::new();
    for item in items {
        let action = item.get("action").and_then(Value::as_str);
        let resource = item.get("resource").and_then(Value::as_str);
        let effect = item.get("effect").and_then(Value::as_str);
        let (Some(action), Some(resource), Some(effect)) = (action, resource, effect) else {
            return (Vec::new(), false);
        };
        if action.trim().is_empty()
            || resource.trim().is_empty()
            || !matches!(effect, "allow" | "deny" | "ask")
        {
            return (Vec::new(), false);
        }
        // 显示最多一百条，仍须完整验证其余规则。
        if rules.len() == 100 {
            continue;
        }
        rules.push(super::types::NativePermissionRule {
            action: action.chars().take(128).collect(),
            resource: resource.chars().take(256).collect(),
            effect: effect.to_owned(),
        });
    }
    (rules, true)
}

// 每次以这份会话事实收紧操作，不能改写同服务其他窗口共用的契约。
fn restrict_unknown_rules(capabilities: &mut Capabilities, known: bool) {
    if !known {
        if let Some(cap) = capabilities.get_mut(&NativeOperationId::PermissionAlways) {
            if cap.allowed {
                cap.allowed = false;
                cap.reason_code = Some(codes::OC_CONTRACT_MISSING.to_owned());
            }
        }
    }
}

/// argv 解析（显式形态证据）：可执行名必须是 `opencode`，提取 `--server <url>` 与
/// `--session <sid>`；缺任一即 None。args 已是完整 argv（含 argv[0]）。
fn argv_server_session(args: &[String]) -> Option<(String, String)> {
    let exe = args.first().map(|arg| arg.as_str()).unwrap_or_default();
    let exe_name = std::path::Path::new(exe)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if exe_name != "opencode" {
        return None;
    }
    let mut server = None;
    let mut session = None;
    let mut index = 0;
    while index + 1 < args.len() {
        match args[index].as_str() {
            "--server" => server = Some(args[index + 1].trim_end_matches('/').to_string()),
            "--session" | "-s" => session = Some(args[index + 1].clone()),
            _ => {}
        }
        index += 1;
    }
    Some((server?, session?))
}

/// 桌面进程参数校验：必须同时出现 `--server <固定服务>` 与 `--session <本会话>`。
/// 只认 `opencode` 可执行文件；`--stdio`/其他工具进程不算。
fn desktop_argv_matches(args: &[String], session_id: &str, endpoint: &str) -> bool {
    let Some((server, session)) = argv_server_session(args) else {
        return false;
    };
    server == endpoint.trim_end_matches('/') && session == session_id
}

pub(crate) fn desktop_client_bound(session_id: &str, endpoint: &str) -> bool {
    let Some(port) = reqwest::Url::parse(endpoint)
        .ok()
        .and_then(|url| url.port_or_known_default())
    else {
        return false;
    };
    let system = sysinfo::System::new_all();
    system.processes().values().any(|process| {
        let args: Vec<String> = process
            .cmd()
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        desktop_argv_matches(&args, session_id, endpoint)
            && desktop_process_connected(process.pid().as_u32(), port)
    })
}

/// 在进程 argv 匹配后，再要求该 PID 到固定服务端口存在 ESTABLISHED 连接。
/// 仅凭同名/同参数进程不构成绑定；lsof 失败按未绑定处理（fail closed）。
fn desktop_process_connected(pid: u32, port: u16) -> bool {
    let pid_arg = pid.to_string();
    let network_arg = format!("-iTCP:{port}");
    let args = [
        "-nP",
        "-a",
        "-p",
        pid_arg.as_str(),
        network_arg.as_str(),
        "-sTCP:ESTABLISHED",
    ];
    // GUI 进程的 PATH 不一定含 /usr/sbin；绝对路径失败再回落 PATH。
    let output = std::process::Command::new("/usr/sbin/lsof")
        .args(args)
        .output()
        .or_else(|_| std::process::Command::new("lsof").args(args).output());
    output.is_ok_and(|out| out.status.success())
}

fn runtime_state(records: &[Value]) -> String {
    for record in records.iter().rev() {
        match record.get("type").and_then(Value::as_str) {
            Some("idle") => {
                return match record.get("outcome").and_then(Value::as_str) {
                    Some(outcome) => format!("idle:{outcome}"),
                    None => "idle".to_string(),
                };
            }
            Some("assistant") | Some("user") => return "running".to_string(),
            _ => continue,
        }
    }
    "unknown".to_string()
}

/// 原生 id → 单段路径参数：只允许 `[A-Za-z0-9_-]`，杜绝借 id 改写请求路径。
pub(crate) fn segment(raw: &str) -> Result<&str, NativeError> {
    let valid = !raw.is_empty()
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if valid {
        Ok(raw)
    } else {
        Err(NativeError::new(
            codes::OC_PATH_INVALID,
            "native identifier is not accepted",
        ))
    }
}

/// `short_hex` 取摘要的前多少字节（16 字节 → 32 位十六进制）。
const SHORT_HEX_BYTES: usize = 16;

/// `contract::content_hash` 的输出长度（SHA-256 全长，64 位十六进制）。
const CONTENT_HASH_LEN: usize = 64;

fn hash_text(hasher: &mut Sha256, text: &str) {
    hasher.update(text.len().to_string().as_bytes());
    hasher.update(b":");
    hasher.update(text.as_bytes());
}

fn short_hex(hasher: Sha256) -> String {
    hasher
        .finalize()
        .iter()
        .take(SHORT_HEX_BYTES)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 上下文 token：同一 binding 下同一项、同一内容 → 稳定；内容变化 → 换新。
///
/// 本函数是 token 的**唯一**派生处：表单与审批共用它，只由 `kind` 区分。回答校验
/// （`forms::same_form_context_for`）也调它重算，不要在别处另抄一份哈希配方。
pub(crate) fn context_token(binding: &str, kind: &str, id: &str, content: &str) -> String {
    let mut hasher = Sha256::new();
    hash_text(&mut hasher, "context");
    hash_text(&mut hasher, binding);
    hash_text(&mut hasher, kind);
    hash_text(&mut hasher, id);
    hash_text(&mut hasher, content);
    short_hex(hasher)
}

/// 投影产出的 token 形状：`short_hex` 的小写十六进制、`SHORT_HEX_BYTES * 2` 位。
///
/// 形状与 `context_token` 同源，随 `SHORT_HEX_BYTES` 一起变；调用方用它挡住「表单 id /
/// 展示文案 / 手搓串被当成 token」。
pub(crate) fn is_context_token(value: &str) -> bool {
    value.len() == SHORT_HEX_BYTES * 2 && is_lower_hex(value)
}

/// `parse_form` 的 `content_hash` 形状：`format!("{byte:02x}")` 只产出小写 hex，
/// 长度 `CONTENT_HASH_LEN`。大写串不是解析产物。
pub(crate) fn is_content_hash(value: &str) -> bool {
    value.len() == CONTENT_HASH_LEN && is_lower_hex(value)
}

fn is_lower_hex(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// 待处理表单（已解析出字段与内容锚）。
struct PendingForm {
    id: String,
    title: String,
    fields: Vec<FormField>,
    content_hash: String,
}

#[cfg(any(windows, target_os = "macos"))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct LocalQueueAdmission {
    pub(super) steer_admitted: bool,
    pub(super) prioritize_admitted: bool,
    pub(super) rebind_admitted: bool,
}

/// 仅用于展示。原生记录可能被合并或完全不产生可见消息，需在丢弃原页前核对。
fn summary_page_valid(
    page: &Value,
    items: &[Value],
    sid: &str,
    limit: usize,
    descending: bool,
) -> bool {
    if page
        .get("sessionID")
        .is_some_and(|id| id.as_str() != Some(sid))
        || page.get("error").is_some_and(|error| !error.is_null())
    {
        return false;
    }
    if items.is_empty() {
        return matches!(next_cursor(page), PageCursor::End)
            && page.pointer("/cursor/previous").is_none_or(Value::is_null);
    }
    if items.len() > limit || !summary_ordered(items, descending) {
        return false;
    }
    let mut ids = HashMap::new();
    for item in items {
        if item
            .get("type")
            .and_then(Value::as_str)
            .is_none_or(|kind| kind.trim().is_empty())
            || item
                .get("sessionID")
                .is_some_and(|id| id.as_str() != Some(sid))
        {
            return false;
        }
        if let Some(id) = item.get("id") {
            let Some(id) = id.as_str().filter(|id| !id.trim().is_empty()) else {
                return false;
            };
            if ids.insert(id, item).is_some_and(|old| old != item) {
                return false;
            }
        }
    }
    true
}

fn summary_ordered(items: &[Value], descending: bool) -> bool {
    let times = items
        .iter()
        .filter_map(|item| item.pointer("/time/created").and_then(Value::as_i64));
    times
        .clone()
        .zip(times.skip(1))
        .all(|(a, b)| if descending { a >= b } else { a <= b })
}

#[cfg(any(windows, target_os = "macos"))]
fn summary_message(messages: &[SessionMessage]) -> Option<&SessionMessage> {
    messages
        .iter()
        .rev()
        .find(|m| matches!(m.kind.as_str(), "assistant" | "user") && !m.content.trim().is_empty())
}

#[cfg(any(windows, target_os = "macos"))]
fn summary_state(
    valid: bool,
    complete: bool,
    records: &[Value],
    messages: &[SessionMessage],
) -> OpenCodeSummaryState {
    if !valid {
        OpenCodeSummaryState::Unknown
    } else if records.is_empty() {
        if complete {
            OpenCodeSummaryState::Empty
        } else {
            OpenCodeSummaryState::Unknown
        }
    } else if summary_message(messages).is_some() {
        OpenCodeSummaryState::Text
    } else {
        OpenCodeSummaryState::NoText
    }
}

/// 一次成功投影的完整快照（watch 发布的修订号与它对应）。
struct Snapshot {
    #[cfg(any(windows, target_os = "macos"))]
    summary_state: OpenCodeSummaryState,
    native_busy: Option<i64>,
    native_idle: Option<i64>,
    native_agent: Option<String>,
    source_client: Arc<NativeClient>,
    #[cfg(any(windows, target_os = "macos"))]
    native_title: Option<String>,
    #[cfg(any(windows, target_os = "macos"))]
    native_updated_at_ms: Option<i64>,
    message_ids: BTreeMap<i64, String>,
    tool_call_ids: BTreeMap<i64, String>,
    question_answers: BTreeMap<i64, Vec<NativeFormAnswerView>>,
    session: Session,
    target: NativeTarget,
    capabilities: Capabilities,
    contract_attachments: bool,
    contract_steer: bool,
    #[allow(dead_code)]
    contract_sha256: String,
    #[cfg(any(windows, target_os = "macos"))]
    local_queue_admission: Option<LocalQueueAdmission>,
    messages: Vec<SessionMessage>,
    /// R5c：原生 user 消息附件，按消息 `seq` 关联。
    files: BTreeMap<i64, Vec<NativeFileView>>,
    /// 分页是否读到游标耗尽：只有 true 才能作为「缺席即未投递」的证据。
    complete: bool,
    /// D-N5-4：`Some(OC_RESPONSE_TOO_LARGE)` = 消息枚举因「单页降到 limit=1 仍超预算」
    /// 终止——「部分内容过大未载入」是可归因事实，必须与预算耗尽等其它部分原因区分。
    /// None = 部分历史另有原因或读到完整。
    partial_reason: Option<String>,
    pending: Vec<PendingView>,
    /// `Some(reason)` = 本次**待处理列表读取失败**，正文与工具结果仍可信。
    ///
    /// 这是 Task 1 的降级语义：只有绑定/会话层失败才整包拒绝；pending 读失败时
    /// 正文照常发布，前端把待处理区域标为「暂不可用 / 待重试」，既不显示成空列表，
    /// 也不当成已处理或已取消。
    pending_unavailable: Option<String>,
    forms_unavailable: Option<String>,
    permissions_unavailable: Option<String>,
    messages_unavailable: Option<String>,
    inbox_unavailable: Option<String>,
    agents_unavailable: Option<String>,
    inbox: Vec<InboxView>,
    runtime_state: String,
    service_url: String,
    permission_rules: Vec<super::types::NativePermissionRule>,
    permission_rules_known: bool,
    /// 只读：当前会话后续回合使用的官方模型；形状不可读时 None。
    model: Option<super::types::NativeModelRef>,
    binding_token: String,
}

/// 一次只读重建的**原始**产物：保留原生 `id` 的消息记录。
///
/// 与 [`Snapshot`] 的差别只有一处：消息保留原始 JSON（带 `id`）。投影给手机看的
/// [`SessionMessage`] 没有 `id` 字段，而 `Confirmed` 的唯一确定性依据正是原生 id
/// 出现在消息列表里——所以任务 7 的回读必须能拿到原始记录。
struct RawSnapshot {
    retract: RetractRead,
    #[cfg(any(windows, target_os = "macos"))]
    summary_valid: bool,
    #[cfg(target_os = "macos")]
    creation: super::lifecycle::location::CreationObservation,
    #[cfg(target_os = "macos")]
    initial_mode: Option<String>,
    native_busy: Option<i64>,
    native_idle: Option<i64>,
    native_agent: Option<String>,
    native_directory: Option<String>,
    native_project_id: Option<String>,
    source_client: Arc<NativeClient>,
    #[cfg(any(windows, target_os = "macos"))]
    native_title: Option<String>,
    #[cfg(any(windows, target_os = "macos"))]
    native_updated_at_ms: Option<i64>,
    /// `Some(code)` = 待处理列表读取失败（正文仍可信，见 `Snapshot::pending_unavailable`）。
    pending_unavailable: Option<String>,
    forms_unavailable: Option<String>,
    permissions_unavailable: Option<String>,
    messages_unavailable: Option<String>,
    inbox_unavailable: Option<String>,
    agents_unavailable: Option<String>,
    message_ids: BTreeMap<i64, String>,
    tool_call_ids: BTreeMap<i64, String>,
    question_answers: BTreeMap<i64, Vec<NativeFormAnswerView>>,
    session: Session,
    target: NativeTarget,
    capabilities: Capabilities,
    contract_attachments: bool,
    contract_steer: bool,
    #[cfg_attr(not(any(windows, target_os = "macos", test)), allow(dead_code))]
    contract_sha256: String,
    #[cfg(any(windows, target_os = "macos"))]
    local_queue_admission: Option<LocalQueueAdmission>,
    ambiguous_first_ids: HashSet<String>,
    records: Vec<Value>,
    /// 已投影消息（与 `records` 同源）：`refresh` 直接复用，避免对同一页投影两次。
    messages: Vec<SessionMessage>,
    /// R5c：附件视图（与 `messages` 的 `seq` 对齐），同一次投影算出。
    files: BTreeMap<i64, Vec<NativeFileView>>,
    complete: bool,
    /// D-N5-4：见 [`Snapshot::partial_reason`]。
    partial_reason: Option<String>,
    pending: Vec<PendingView>,
    /// 审批列表的负面证据是否可信：任一条目归属不可证（`sessionID` 缺失/非字符串）⇒
    /// false。只有 true 时「列表里没有该 requestId」才可作「请求已消失」的证据。
    permissions_trusted: bool,
    inbox: Vec<InboxView>,
    runtime_state: String,
    service_url: String,
    permission_rules: Vec<super::types::NativePermissionRule>,
    permission_rules_known: bool,
    /// 只读：当前会话后续回合使用的官方模型；形状不可读时 None。
    model: Option<super::types::NativeModelRef>,
    binding_token: String,
}

/// 派发期的当前投影（任务 7 的复核依据）。
///
/// 一次只读重建的结果：绑定令牌（换代际/换会话/换目录即变）、逐操作能力、
/// pending（含当前 context token）、inbox、以及带原生 id 的消息记录。
pub(crate) struct DispatchSnapshot {
    pub(super) retract: RetractRead,
    #[cfg(target_os = "macos")]
    pub(crate) creation: super::lifecycle::location::CreationObservation,
    #[cfg(target_os = "macos")]
    pub(crate) initial_mode: Option<String>,
    /// 仅从已发布成员证据派生，用于收紧模式、附件与会话串行范围。
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) shared_session: bool,
    #[cfg(target_os = "macos")]
    pub(crate) window_scope_revision: Option<String>,
    pub native_directory: Option<String>,
    pub native_project_id: Option<String>,
    pub(crate) source_client: Arc<NativeClient>,
    /// **读取产物的监听代际**：由读路径在发起/完成读取时捕获，随证据一起交回。
    /// 调用方不得在 await 返回后重读当前 epoch 给旧结果贴新标签。
    pub(crate) read_epoch: u64,
    /// 已绑定的原生目标（会话 + 已归一目录 + 服务代际）。
    pub target: NativeTarget,
    /// 逐操作能力表（缺键 = 未判定 = 不放行）。
    pub capabilities: Capabilities,
    /// OpenAPI 契约是否声明附件上传子能力（独立于文字 Send）。
    pub contract_attachments: bool,
    /// OpenAPI 契约是否声明 `steer` 投递子能力（独立于普通 `queue` Send）。
    pub contract_steer: bool,
    /// 本代际已核验 OpenAPI 契约的规范化 SHA-256 摘要（空串 = 缺失）。
    pub contract_sha256: String,
    /// 当前 binding token：命令携带的令牌必须与它逐字相等。
    pub binding_token: String,
    /// 原始消息记录（带原生 `id`）。
    pub(crate) ambiguous_first_ids: HashSet<String>,
    pub records: Vec<Value>,
    /// 分页是否读到游标耗尽：只有 true 时「列表里没有」才可作否定证据。
    pub complete: bool,
    /// 待答表单与审批（含当前 context token）。
    pub pending: Vec<PendingView>,
    /// 审批列表的负面证据是否可信：任一审批条目归属不可证 ⇒ false。
    /// `false` 时「pending 里没有该 requestId」不得用于 Confirmed/Settled。
    pub permissions_trusted: bool,
    pub forms_unavailable: Option<String>,
    pub permissions_unavailable: Option<String>,
    #[allow(dead_code)]
    pub messages_unavailable: Option<String>,
    #[allow(dead_code)]
    pub inbox_unavailable: Option<String>,
    #[allow(dead_code)]
    pub agents_unavailable: Option<String>,
    /// 原生 inbox 项。
    pub inbox: Vec<InboxView>,
}

/// 单代际连接 + 该代际的逐操作能力表（能力只随契约变化，不随视图重建重算）。
pub(crate) struct Source {
    pub(crate) descriptor: ServiceDescriptor,
    pub(crate) client: Arc<NativeClient>,
    pub(crate) capabilities: Capabilities,
    pub(crate) forms_readable: bool,
    pub(crate) permissions_readable: bool,
    pub(crate) contract_attachments: bool,
    pub(crate) contract_steer: bool,
    pub(crate) contract_sha256: String,
}

#[cfg(any(windows, target_os = "macos"))]
impl Source {
    // 只替换本次读所需的契约事实，沿用原连接和原描述符，不改共享槽或其它窗口的准入。
    fn with_contract(
        &self,
        contract: &super::contract::operation::OperationContract,
        digest: String,
    ) -> Arc<Self> {
        Arc::new(Self {
            descriptor: self.descriptor.clone(),
            client: Arc::clone(&self.client),
            capabilities: contract.operations.clone(),
            forms_readable: contract.forms_readable,
            permissions_readable: contract.permissions_readable,
            contract_attachments: contract.attachments,
            contract_steer: contract.steer,
            contract_sha256: digest,
        })
    }
}

/// 一条下游订阅所依赖的固定来源与上游实例。
#[cfg(not(windows))]
pub(crate) struct NativeSubscriptionPin {
    target: NativeTarget,
    require_active: bool,
    client: Arc<NativeClient>,
    pump: Arc<watch::Sender<bool>>,
}

struct Entry {
    tx: watch::Sender<u64>,
    revision: u64,
    snapshot: Option<Arc<Snapshot>>,
    /// 空闲回收可释放正文，但保留轻量目标以核验现有只读绑定。
    selected_target: Option<NativeTarget>,
    selected_session: Option<Session>,
}

impl Entry {
    fn new() -> Self {
        let (tx, _) = watch::channel(0);
        Self {
            tx,
            revision: 0,
            snapshot: None,
            selected_target: None,
            selected_session: None,
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct WindowsWindowKey {
    session_id: String,
    pid: u32,
    started_at_ms: i64,
    boot: String,
}

/// 一个代际的一条 SSE 上游。
struct Pump {
    generation: RuntimeKey,
    /// 与上游任务共享的取消信号，同时也是「在册身份」：回填 handle、摘除时都用它确认是自己的。
    cancel: Arc<watch::Sender<bool>>,
    /// spawn 前是 `None`（占位）：并发调用者看到占位就不会再 spawn 第二条流。
    handle: Option<JoinHandle<()>>,
}

/// 候选预览凭据（内存、短 TTL）：把「用户在预览里看到的目标」固定为确认时的唯一可登记对象。
/// 只签发给同一设备、同一会话、同一监听代际；pause/shutdown 后一律失效。
struct CandidatePin {
    session_id: String,
    device_id: String,
    target: NativeTarget,
    descriptor: ServiceDescriptor,
    window: Option<super::binding_gate::LockedWindow>,
    epoch: u64,
    expires_at: std::time::Instant,
}

/// 预览结果：脱敏摘要 + 稳定候选绑定令牌（供回执核对）+ 一次性随机预览令牌
/// （确认凭据，与稳定 token 分离：多设备/多次预览互不覆盖、过期不可续期）。
pub struct CandidatePreview {
    pub target: NativeTarget,
    pub binding_token: String,
    pub preview_token: String,
    pub expires_at_ms: i64,
}

/// 预览凭据有效期（毫秒）：只覆盖「看完就确认」的短窗口，过期必须重新预览。
const CANDIDATE_PREVIEW_TTL_MS: i64 = 60_000;

#[cfg(target_os = "macos")]
#[path = "initial_mode.rs"]
pub(super) mod initial_mode;
#[cfg(any(windows, target_os = "macos"))]
#[path = "windows_projection.rs"]
mod windows_projection;
/// 仅测试：跨文件共享的「内存假服务」串行锁（看板冷启动集成用例与投影单测互斥）。
#[cfg(all(test, any(windows, target_os = "macos")))]
pub(crate) use windows_projection::windows_projection_test_serial_for_tests;
#[cfg(target_os = "macos")]
pub(crate) use windows_projection::ArchiveScan;
#[cfg(any(windows, target_os = "macos"))]
pub(super) use windows_projection::VerifiedWindowRoute;
#[cfg(any(windows, target_os = "macos"))]
pub(crate) use windows_projection::WindowsBoundDisplayMetadata;
#[cfg(any(windows, target_os = "macos"))]
pub(super) use windows_projection::WindowsDispatchReady;
#[cfg(any(windows, target_os = "macos"))]
pub(crate) use windows_projection::WindowsReadSubscription;
#[cfg(any(windows, target_os = "macos"))]
pub use windows_projection::WindowsSubscriptionState;

#[derive(Default)]
pub(crate) struct State {
    #[cfg(any(windows, target_os = "macos"))]
    windows_sources: HashMap<RuntimeKey, windows_projection::WindowsSourceState>,
    #[cfg(any(windows, target_os = "macos"))]
    windows_source_revision: u64,
    source: Option<Arc<Source>>,
    /// source 安装或失效时递增，防迟到的固定读取覆盖更新的来源。
    source_revision: u64,
    sessions: HashMap<String, Entry>,
    pump: Option<Pump>,
}

/// 在飞投影计数守卫：即使 `view` 中途 panic，也必须归还计数，否则释放逻辑永远看不到「空闲」。
struct ViewGuard<'a>(&'a AtomicUsize);

impl<'a> ViewGuard<'a> {
    fn new(counter: &'a AtomicUsize) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self(counter)
    }
}

impl Drop for ViewGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Hub 身份只用于 Windows 命名管道的端点所有权归属；Unix socket 桥没有
/// (owner, listener) 归属模型，macOS 仅在测试中使用此字段隔离展示假服务。
#[cfg(any(windows, all(test, target_os = "macos")))]
static NEXT_HUB_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[cfg(any(windows, all(test, target_os = "macos")))]
fn next_hub_id() -> u64 {
    NEXT_HUB_ID.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
}

/// 仅供诊断。票据在等待动作许可前取得，只有新尝试在返回时才能发布。
#[cfg(any(windows, target_os = "macos"))]
#[derive(Clone, Copy)]
pub(crate) struct S8Ticket {
    action: Option<[u8; 32]>,
    window: [u8; 32],
    binding: [u8; 32],
    pub(super) generation: (u64, u64, u64),
    order: u64,
}

#[cfg(any(windows, target_os = "macos"))]
#[derive(Default)]
struct S8Cache {
    // 只在账本锁忙后暂存查询主键和摘要。按原窗（首次）或动作（核对）合并。
    reads: std::collections::VecDeque<S8Read>,
    pending: HashSet<[u8; 32]>,
    entries: HashMap<[u8; 32], (S8Ticket, super::connectivity::ConnectivityStage)>,
    next: u64,
    floor: u64,
}

#[cfg(any(windows, target_os = "macos"))]
pub(super) struct S8Read {
    pub(super) generation: (u64, u64, u64),
    pub(super) action: String,
    pub(super) owner_action: [u8; 32],
    pub(super) receipt: Option<(S8Ticket, bool)>,
}

#[cfg(any(windows, target_os = "macos"))]
impl S8Read {
    pub(super) fn new(
        generation: (u64, u64, u64),
        device: &str,
        action: &str,
        receipt: Option<(S8Ticket, bool)>,
    ) -> Self {
        Self {
            generation,
            action: action.to_owned(),
            owner_action: s8_window(device, action),
            receipt,
        }
    }

    pub(super) fn owned_by(&self, device: &str) -> bool {
        self.owner_action == s8_window(device, &self.action)
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn s8_window(sid: &str, identity: &str) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash_text(&mut hash, sid);
    hash_text(&mut hash, identity);
    hash.finalize().into()
}

#[cfg(any(windows, target_os = "macos"))]
impl S8Ticket {
    pub(super) fn new(
        generation: (u64, u64, u64),
        order: u64,
        sid: &str,
        identity: &str,
        token: &str,
    ) -> Self {
        Self {
            action: None,
            window: s8_window(sid, identity),
            binding: Sha256::digest(token).into(),
            generation,
            order,
        }
    }
    pub(super) fn for_action(mut self, device: &str, action: &str) -> Self {
        self.action = Some(s8_window(device, action));
        self
    }
}

struct HubInner {
    /// 进程内唯一的 Hub 身份：只用于桥端点所有权归属（跨 Hub 同数值监听 token
    /// 不能互相回收），不参与任何写权凭证。
    #[cfg(any(windows, all(test, target_os = "macos")))]
    hub_id: u64,
    // 仅底层协调器测试可绕过产品归属门；不代表真实实例证明。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    coordinator_test_only: bool,
    #[cfg(all(
        any(windows, target_os = "macos"),
        feature = "opencode-coordinator-tests"
    ))]
    windows_send_test_evidence: Mutex<Option<(u32, u32, bool, HashSet<NativeOperationId>)>>,
    /// 安装级绑定密钥缓存；只在生产构建从系统凭据库装载。
    #[cfg(all(
        any(windows, target_os = "macos"),
        not(test),
        not(feature = "opencode-coordinator-tests"),
        not(debug_assertions)
    ))]
    windows_binding_key: Mutex<Option<Arc<zeroize::Zeroizing<[u8; 32]>>>>,
    /// 单个合成创建测试 Hub 的真实服务接收者。只在 Mac 单测中装配；
    /// 不存在正式构建/集成功能开关，也不使用进程全局可变状态。
    #[cfg(all(test, target_os = "macos"))]
    scope_fixture_lifecycle_peer: OnceLock<super::lifecycle::ScopeFixtureClientPin>,
    /// 仅单元测试注入归属事实；服务身份与代际核验仍执行。
    #[cfg(test)]
    ownership_test_evidence: bool,
    #[cfg(test)]
    before_claim_test_hold: Mutex<Option<Arc<tests::Hold>>>,
    #[cfg(test)]
    after_claim_test_hold: Mutex<Option<Arc<tests::ThreadHold>>>,
    #[cfg(test)]
    pump_retire_test_hold: Mutex<Option<Arc<tests::PumpRetireHold>>>,
    #[cfg(test)]
    pump_after_route_test_hold: Mutex<Option<Arc<tests::Hold>>>,
    #[cfg(test)]
    verify_before_store_test_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// Task 3 集成夹具同步点：Windows 动作 GET/verify 已判定结论、尚未落账前的一次
    /// 回调。夹具用它把「结算前来源失效/撤权」插进真实的落账边界；生产恒 None。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    windows_action_before_settle_test_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// G1 确定性并发回归闸：派发链「写权链通过后、最终 claim/入队前」的单次闸。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    dispatch_preclaim_test_hold: Mutex<Option<Arc<DispatchPreclaimHold>>>,
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    dispatch_final_pending_test_hold: Mutex<Option<Arc<DispatchPreclaimHold>>>,
    /// I2 仅测试：计时落账闸（证明「回执不等待计时写库」；见
    /// [`NativeHub::arm_timing_persist_hold_for_tests`]）。生产恒 None。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    timing_persist_test_hold: Mutex<Option<Arc<super::budget::TimingPersistHold>>>,
    /// I2 仅测试：claim 事务内「写权后、提交前」的持锁缝（见
    /// [`NativeHub::arm_claim_post_write_hold_for_tests`]）。生产恒 None。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    claim_post_write_test_hold: Mutex<Option<Arc<ClaimPostWriteHold>>>,
    /// 桥启动期间的确定性闸：证明「旧停机/卸载晚于新启动」与失败回收交错。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    bridge_start_test_hold: Mutex<Option<Arc<BridgeStartHold>>>,
    /// HTTP bind 前的一次性测试闸，只给 production `serve` 的真实 bind 使用。
    #[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
    http_bind_test_hold: Mutex<Option<Arc<HttpBindHold>>>,
    /// I2 fix1 仅测试：claim 提交完成后、原生请求开始前的持锁缝（见
    /// [`NativeHub::arm_claim_post_commit_hold_for_tests`]）。生产恒 None。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    claim_post_commit_test_hold: Mutex<Option<Arc<ClaimPostCommitHold>>>,
    /// H5 统一端到端预算的测试注入缝（毫秒；0 = 用生产预算）。生产构建零此字段
    /// （预算恒 [`budget::ACTION_E2E_BUDGET_MS`]），测试可中途调小做确定性截断
    /// （如「停在派发闸内 → 缩预算 → 放行 ⇒ claim 拒绝授权写出」）。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    action_budget_override_ms: std::sync::atomic::AtomicI64,
    /// 动作账本共用同一存储（任务 5/7）；投影本身不读写它。
    store: DeviceStore,
    /// 动作账本实例：**每进程一个**（首次使用时构造，构造即崩溃恢复点）。
    actions: OnceLock<Arc<NativeActionStore>>,
    input: DiscoveryInput,
    process_fact: Arc<dyn Fn(u32) -> Option<i64> + Send + Sync>,
    /// G3/C6 三形态代际事实（`classify_original_generation` 与 patch5 死亡代际豁免
    /// 消费）：生产 = [`production_generation_fact`]（macOS 双源交叉的正向死亡
    /// 证据，H2）；注入构造默认从两态缝保守桥接（None ⇒ ReadFailure），显式形态经
    /// [`NativeHub::with_coordinator_facts`] 注入。
    generation_fact: GenerationFact,
    /// 同目录多 service 保守闸：true = 无法证明固定执行者，原生写拒绝。
    service_conflict: Arc<dyn Fn(&Path) -> bool + Send + Sync>,
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    launch_fixture: OnceLock<std::path::PathBuf>,
    #[cfg(all(target_os = "macos", feature = "opencode-coordinator-tests"))]
    delivery_facts: OnceLock<Arc<dyn super::lifecycle::delivery::DeliveryFacts>>,
    #[cfg(all(test, target_os = "macos"))]
    launch_pids: OnceLock<Vec<sysinfo::Pid>>,
    /// 显式连接形态（argv `--server`+`--session`，无登记文件）的 argv 扫描与环境读取。
    /// 登记存在时从不使用；判定规则与普通形态相同（pid/urls 互证，版本无锚跳过）。
    explicit_scan: ExplicitScan,
    explicit_env: ExplicitEnv,
    /// 显式形态的服务信息读取（生产 = 带凭据的 `/api/info` HTTP 读）。
    explicit_info: ExplicitInfoFetch,
    /// token 的随机锚：不落盘、不进 DTO，只在进程内参与派生。
    secret: [u8; 16],
    stopped: AtomicBool,
    /// 监听代际：每次 `pause`/`shutdown` 前进一格。在途 view/pump 只把开始时的
    /// 代际带进 `commit`；代际不再相等就丢弃结果，绝不写进新监听的投影。
    epoch: AtomicU64,
    views: AtomicUsize,
    state: Mutex<State>,
    /// 任务 8 旧路径写屏障的每会话许可：read = 旧写入口/ flush 在飞；write = 切路由中。
    /// 只按 session_id 分锁；其他工具与路径不取本锁。表项随会话 id 首次出现而建、
    /// 不回收——单条目是 `Arc<RwLock<()>>`，量级 = 历史会话数，可接受。
    legacy_permits: Mutex<HashMap<String, Arc<tokio::sync::RwLock<()>>>>,
    #[cfg(any(windows, target_os = "macos"))]
    windows_read_permits: Mutex<HashMap<WindowsWindowKey, std::sync::Weak<tokio::sync::Mutex<()>>>>,
    /// 候选预览凭据（candidate binding token → pin）：确认时把登记对象固定为预览目标。
    candidate_pins: Mutex<HashMap<String, CandidatePin>>,
    /// 预览 TTL（毫秒）：仅协调器测试可缩短，生产恒为 [`CANDIDATE_PREVIEW_TTL_MS`]。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    candidate_preview_ttl_ms: std::sync::atomic::AtomicI64,
    outbox: super::outbox::OutboxRuntime,
    /// 本进程**真实在飞**的动作（action_id → 引用计数）。
    ///
    /// 这是「活跃 future」事实，不是账本里的可改写展示状态：`verify` 可以把
    /// `dispatching` 改成 `unconfirmed`，但原写仍可能执行；force 必须据此拒绝作废。
    /// **必须计数**：同一 actionId 的并发派发（`reserve` 的 Existing 自愈路径）可同时
    /// 登记；若用集合+无条件 remove，claim 失败者的 Drop 会删掉胜者仍在飞的登记。
    in_flight: Mutex<HashMap<String, usize>>,
    /// **本次共同认领**的插队对：`目标队列行 → 控制动作 id`。只在两行同一事务
    /// 认领成功后登记、在派发收敛（含取消/失败）后释放；verify 只认这里的记录，
    /// 绝不从账本历史 `request_key` 反推——那会把旧动作的残留关系当成当前在飞对。
    /// 共享 `verify` 在**所有平台的生产编译**里都调用本判据，因此定义、字段与
    /// 登记一律走共用生产路径，不能只存在于 Windows/测试 cfg 下。
    prioritize_pairs: Mutex<HashMap<String, String>>,
    /// 已发布桥的所属代际。桥只发布到创建它的生命周期代际，读取/停机均先核对此值。
    ownership: std::sync::Mutex<OwnershipState>,
    observed_revisions: Mutex<ObservedRevisionCache>,
    observation_order: AtomicU64,
    #[cfg(any(windows, target_os = "macos"))]
    last_s8_stages: Mutex<S8Cache>,
    /// R2-WP4：按 `(session_id, window_identity_or_empty)` 记忆最近一次已输出诊断摘要，用于视图轮询去重。
    last_connectivity_sigs: Mutex<HashMap<(String, String), String>>,
    /// R2-WP4：按 `(session_id, window_identity_or_empty)` 记忆最近一次 TCP 对端匹配是否豁免了本机代理。
    #[cfg(any(windows, target_os = "macos"))]
    last_proxy_exempted: Mutex<HashMap<(String, String), bool>>,
    /// 每个 hub 的同代启动闸：BridgeRuntime::start 在闸内串行，后到者复用已发布 runtime。
    bridge_start: tokio::sync::Mutex<()>,
    /// Windows / macOS 的真实 HTTP 已绑定代际（0 = 未绑定）。它挂在 hub 上，避免另建全局真相。
    #[cfg(any(windows, target_os = "macos"))]
    bridge_listener: std::sync::atomic::AtomicU64,
    /// 当前在线令牌所属的桥启停代际；仅所有权提交使用。
    #[cfg(any(windows, target_os = "macos"))]
    http_bound_active: std::sync::atomic::AtomicU64,
    /// 当前在线监听令牌（0 = 未发布）。与 `bridge_listener` 的代际分开：一个代际
    /// 可以跨 reload 保持不变，而令牌标识“哪一次 bind 的任务”。
    #[cfg(any(windows, target_os = "macos"))]
    http_bound_token: std::sync::atomic::AtomicU64,
    /// 停止方撤销到的最新监听令牌：令牌 ≤ 该水位的任务一律不得发布。用单调水位
    /// 而不是集合，既覆盖「停止方看到令牌尚为 0、绑定任务随后返回」，也不会让
    /// 旧水位的迟到清理误伤后来更大的新令牌。
    #[cfg(any(windows, target_os = "macos"))]
    http_bound_stopped: std::sync::atomic::AtomicU64,
    /// 每次 bind 先取得的唯一监听令牌；0 是“从未 bind”的保留值。已停止但尚未
    /// activate 的任务也保留非零身份，从而能与后来新监听的清理交错明确区分。
    #[cfg(any(windows, target_os = "macos"))]
    http_bound_tokens: std::sync::atomic::AtomicU64,
    /// bind 回执共享状态：同一 token 的成功/失败/取消结果可被多个启动调用者
    /// 同时等待；结果首次写入后不再改变。
    /// 桥的期望运行状态：远控生命周期是唯一所有者。远控关闭/卸载后置 false，
    /// 安装或重载只更新配置、不启动管道。
    bridge_desired: std::sync::atomic::AtomicBool,
    /// 桥的启停代际：每次期望态变化或 stop 递增；在途启动据此放弃安装结果，
    /// 迟到的启动任务不能在卸载/停止后复活管道。
    bridge_generation: std::sync::atomic::AtomicU64,
    /// 仅测试/隔离夹具：已 bind 的 HTTP listener 暂存（让 server.rs 原样返回 listener+代际）。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    bridge_listener_slot: std::sync::Mutex<Option<tokio::net::TcpListener>>,
    /// 曾以原生窗口代际发布过正文的 (session_id, pid)。
    ///
    /// 看板快照据此只替换「有窗口证据」的旧扫描行：失效窗口不得退回裸 SID，
    /// 而从未有窗口证据的 B2 终端会话（未装观察器/原生关闭/新开终端）照常保留。
    #[cfg(any(windows, target_os = "macos"))]
    windows_seen_windows:
        Mutex<std::collections::HashMap<(String, u32), windows_projection::SeenGenerations>>,
    /// 按**完整窗键**（session_id / pid / 进程创建时刻 / boot）索引的轻量展示元数据。
    ///
    /// 与逐窗 SSE 条目（`windows_sources.*.entries`）解耦：详情页断连后条目按 30 秒
    /// 回收，但标题/摘要/运行态仍留在这里，看板不必等用户点详情或发消息才出标题。
    /// 只保存「已发布并复核」或预拉成功的数据；有界容量 + LRU 逐出，窗口消失或
    /// 服务真实换代（预拉/已发布证据给出新代际）时才失效。
    #[cfg(any(windows, target_os = "macos"))]
    windows_display_metadata: Mutex<windows_projection::WindowsDisplayMetadataCache>,
    /// **echo-challenge 归属写门**（H03）运行态。`None` = 门未装配（**仅注入构造
    /// `with_sources` / `with_coordinator_sources` 的既有用例**；生产构造 `new`
    /// 恒装配）——这是可测缝，不是产品开关：装配与否在构造时定型，无运行时旁路。
    binding_gate: Option<Arc<super::binding_gate::GateRuntime>>,
    /// 锁定窗口查询（目标会话 → 新鲜 `Opened` TUI 身份）。生产 = 观察注册表。
    gate_locked_window: super::binding_gate::LockedWindowLookup,
    /// TUI 进程事实（pid → 启动毫秒）。生产 = sysinfo。
    gate_tui_fact: super::binding_gate::TuiProcessFact,
    observation: Arc<crate::monitor::opencode_observation::ObservationStore>,
    /// 私有登记与进程后端未核验时，不得从观察读路径回落到系统。
    #[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
    isolated_observation: bool,
    #[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
    fixture_observation_backend: Option<super::windows_target::FixtureObservationBackend>,
    /// N1 固定窗口绑定（session_id → 选择时刻绑定的窗口身份 + 当时目标）。
    /// 只在**选择事件**（首次认领 / 显式重进 / 换代际重绑）时写入；活跃卡与展示仍走
    /// 当前 `Opened`（观察注册表），本表只服务已固定目标的写权链。
    pinned_windows: Mutex<HashMap<String, PinnedWindowBinding>>,
    /// N2 语义证据准入：锚定 TUI 构建解析缝（pid → 二进制 SHA-256 小写 hex；
    /// `None` = 取不到，按不适用处理）。生产 = [`super::attribution_evidence::
    /// production_tui_binary_sha`]；装门测试注入桩（与 [`Self::gate_tui_fact`] 同级缝）。
    tui_binary_sha: super::attribution_evidence::TuiBinarySha,
    /// M2 语义证据准入：**服务**构建解析缝（服务进程 pid → 二进制 SHA-256 小写
    /// hex；`None` = 取不到，按不适用处理）。生产 = `production_tui_binary_sha`
    /// （pid 泛用）；装门测试注入桩。归属语义由 TUI 与服务共同表现（复审 M2-1），
    /// 登记组合必须核对两个构建。
    service_binary_sha: super::attribution_evidence::ServiceBinarySha,
    /// 每个 hub 单独读取内核创建代际，避免夹具中的合成 PID 访问宿主机。
    #[cfg(target_os = "macos")]
    binary_creation: Arc<dyn Fn(u32) -> Option<u64> + Send + Sync>,
    /// N2 SHA 每代际缓存：(锚定进程 pid, 启动毫秒, 内核创建代际) → SHA 小写 hex。键 = 进程代际
    /// 身份（PID 复用换启动时刻即新键）——同代际成功摘要命中后仍须复核进程代际；
    /// **只缓存成功值**：失败形态可能瞬态（读失败/超时），下一轮重算，绝不把一次
    /// 失败钉死整个代际（可用性与 fail-closed 的平衡，见模块文档）。
    semantic_sha_cache: Mutex<HashMap<(u32, i64, u64), String>>,
    /// M2 服务构建 SHA 每代际缓存（键 = 服务进程 (pid, started_at_ms)；惯例与
    /// `semantic_sha_cache` 逐字同源：只缓存成功值，失败下一轮重算）。
    service_sha_cache: Mutex<HashMap<(u32, i64, u64), String>>,
}

/// 已固定目标在**选择时刻**绑定的窗口身份（N1：固定手机目标与窗口导航解耦）。
///
/// 缺口背景：手机固定 A 后，同一 TUI 窗口在同一服务内浏览到 B（`Opened(B)`）时，
/// 写门若按「当前新鲜 `Opened`」找锁定窗口会找不到 A → 写被拒。固定目标不应被
/// 窗口当前导航劫持：初次选择 A 时从新鲜观察取得候选窗口身份（pid/启动时刻/插件
/// boot），与会话/目录/服务代际一起保存；原生写用该身份核对存活、插件代际
///（控制文件 expectBoot）和实际连接（challenge 经服务 S 回声 + ack pid 比对），
/// 沿用回声门与 ACK 后终验。**绑定身份本身无写权**：逐次 echo 门判定不变。
#[derive(Debug, Clone)]
struct PinnedWindowBinding {
    /// 选择时核验通过的完整目标（会话/目录/服务代际）；写授权核对时必须与当前
    /// 目标全等、且路由行仍 `active` 同代际同目录才适用。
    target: NativeTarget,
    /// 选择时新鲜观察给出的窗口身份（pid + 启动时刻 + 插件 boot）。
    window: super::binding_gate::LockedWindow,
}

/// 所有权叶锁保护的纯内存状态。
pub(crate) struct OwnershipState {
    slot: Option<OwnedBridge>,
    #[cfg(any(windows, target_os = "macos"))]
    receipts: HashMap<u64, Arc<HttpBindReceipt>>,
}

/// 已发布桥的私有所有权包装；对外 bridge_runtime 签名保持不变。
#[derive(Clone)]
struct OwnedBridge {
    /// 本次桥启动所属的 HTTP 监听代际；监听退出据此回收自己的桥。
    #[cfg(any(windows, target_os = "macos"))]
    listener_epoch: u64,
    /// 桥发布时的启停代际；仅用于拒绝被更旧的启动顶替。
    epoch: u64,
    runtime: Arc<BridgeRuntime>,
}

/// T4（A04）：按 `(device_id, session_id, binding_token)` 缓存的最近一次已发布修订快照。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct CachedRevisionSnapshot {
    pub previous_dispatch_revision: Option<String>,
    pub capability_revision: String,
    pub turn_object_revision: Option<String>,
    pub inbox_revisions: BTreeMap<String, (String, usize)>,
    #[cfg(target_os = "macos")]
    pub(crate) legacy: Option<Arc<MacClick>>,
    publication: u64,
}

/// 仅留在内存。原页冻结的目标和两进程创建代际必须一直有效至实际写入。
#[cfg(target_os = "macos")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MacClick {
    target: NativeTarget,
    window: super::binding_gate::LockedWindow,
    processes: [(u32, u64); 2],
    route_version: i64,
}

#[cfg(target_os = "macos")]
impl MacClick {
    /// 与 physical_v2 隔离，不将单槽的服务级 binding 单独当作窗身份。
    pub(crate) fn s8_identity(&self) -> String {
        let mut hash = Sha256::new();
        hash_text(&mut hash, "h02");
        hash_text(
            &mut hash,
            &crate::monitor::opencode_observation::windows_window_key(
                &self.window,
                self.processes[0].1,
            ),
        );
        hash.update(self.processes[1].1.to_be_bytes());
        hash.update(self.route_version.to_be_bytes());
        format!("h02:{}", short_hex(hash))
    }
}

/// 只用于旧 macOS 路由的单次读取，在准入前冻结，发布前再核对。
#[cfg(target_os = "macos")]
pub(crate) struct MacRevisionAnchor {
    snapshot: Arc<Snapshot>,
    window: super::binding_gate::LockedWindow,
    processes: [(u32, u64); 2],
    route_version: i64,
}

const MAX_OBSERVED_REVISIONS: usize = 256;

#[derive(Default)]
struct ObservedRevisionCache {
    order: std::collections::VecDeque<(String, String, String)>,
    entries: HashMap<(String, String, String), CachedRevisionSnapshot>,
}

impl ObservedRevisionCache {
    fn insert(&mut self, key: (String, String, String), snapshot: CachedRevisionSnapshot) {
        if let Some(pos) = self.order.iter().position(|existing| existing == &key) {
            self.order.remove(pos);
        }
        while self.entries.len() >= MAX_OBSERVED_REVISIONS {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            } else {
                self.entries.clear();
                break;
            }
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, snapshot);
    }

    fn get(&self, key: &(String, String, String)) -> Option<&CachedRevisionSnapshot> {
        self.entries.get(key)
    }

    fn clear(&mut self) {
        self.order.clear();
        self.entries.clear();
    }
}

pub(crate) type ProbeAuthorization<'a> = dyn Fn(&ServiceDescriptor, &super::binding_gate::LockedWindow) -> Result<(), NativeError>
    + Send
    + Sync
    + 'a;

/// 原生只读投影中枢。
///
/// `new` 只建立一个惰性容器：不发现服务、不建连接、不起任务；第一次 `view`/`watch`
/// 才按需工作。测试与集成用 `with_sources` 注入临时登记文件与进程事实。
pub struct NativeHub {
    inner: Arc<HubInner>,
}

/// 在飞动作的 RAII 标记：dispatch 无论成功/失败/被丢弃，Drop 都会摘除。
pub(crate) struct InFlightGuard {
    inner: Arc<HubInner>,
    action_id: String,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut in_flight = self.inner.in_flight.lock().unwrap();
        let Some(count) = in_flight.get_mut(&self.action_id) else {
            return;
        };
        *count -= 1;
        if *count == 0 {
            in_flight.remove(&self.action_id);
        }
    }
}

/// 同进程可有多个独立 Hub 连接同一账本。仅共享当前守卫的存活事实，
/// 不缓存结论、写权限或已结束的请求关系。内存库只匹配同一连接。
#[derive(PartialEq, Eq, Hash)]
enum RecoveryLedger {
    File(String),
    Private(usize),
}
impl RecoveryLedger {
    fn of(conn: &rusqlite::Connection) -> Self {
        match conn.path() {
            Some(path) if !path.is_empty() => Self::File(path.to_owned()),
            _ => Self::Private(std::ptr::from_ref(conn).addr()),
        }
    }
}
// 第一条创建请求写入 Opening 后，收据仍可能处于预备阶段。这里只跟踪在途
// 生命周期，不授予写权；同一账本的不同 Hub 也不能替原处理器改写这一行。
#[cfg(target_os = "macos")]
type OpeningKey = (RecoveryLedger, String);
#[cfg(target_os = "macos")]
static OPENING_REQUESTS: std::sync::LazyLock<Mutex<HashSet<Arc<OpeningKey>>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashSet::new()));

#[cfg(target_os = "macos")]
pub(crate) struct OpeningGuard(Arc<OpeningKey>);

#[cfg(target_os = "macos")]
impl OpeningGuard {
    pub(crate) fn acquire(conn: &rusqlite::Connection, first_action: &str) -> Option<Self> {
        let key = Arc::new((RecoveryLedger::of(conn), first_action.to_owned()));
        let inserted = OPENING_REQUESTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone());
        // 未取得资格时不能构造临时守卫，否则 Drop 会释放竞争方的标记。
        if inserted {
            Some(Self(key))
        } else {
            None
        }
    }
    pub(crate) fn active(conn: &rusqlite::Connection, first_action: &str) -> bool {
        let key = (RecoveryLedger::of(conn), first_action.to_owned());
        OPENING_REQUESTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&key)
    }
}
#[cfg(target_os = "macos")]
impl Drop for OpeningGuard {
    fn drop(&mut self) {
        OPENING_REQUESTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

struct ActiveLedgerPair {
    ledger: RecoveryLedger,
    target: String,
    control: String,
}
static ACTIVE_LEDGER_PAIRS: Mutex<Vec<Arc<ActiveLedgerPair>>> = Mutex::new(Vec::new());

pub(crate) fn ledger_pair_in_flight(
    conn: &rusqlite::Connection,
    target: &str,
    control: &str,
) -> bool {
    let ledger = RecoveryLedger::of(conn);
    ACTIVE_LEDGER_PAIRS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|pair| pair.ledger == ledger && pair.target == target && pair.control == control)
}

/// 插队共同认领对的 RAII 标记：派发收敛（成功/失败/取消/被丢弃）时 Drop 释放。
/// 只有 `register_prioritize_pair` 会建立它——这保证 verify 看到的是**本次**认领，
/// 而不是账本里历史 `request_key` 残留的旧关系。
pub(crate) struct PrioritizePairGuard {
    inner: Arc<HubInner>,
    pair: Arc<ActiveLedgerPair>,
}

impl Drop for PrioritizePairGuard {
    fn drop(&mut self) {
        let mut pairs = self
            .inner
            .prioritize_pairs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // 只摘除仍属于本次认领的那一条：后起的同目标认领不得被旧守卫误删。
        if pairs
            .get(&self.pair.target)
            .is_some_and(|control| control == &self.pair.control)
        {
            pairs.remove(&self.pair.target);
        }
        drop(pairs);
        ACTIVE_LEDGER_PAIRS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|pair| !Arc::ptr_eq(pair, &self.pair));
    }
}

/// 进程事实来源：pid → 进程启动毫秒（`None` = 拿不到，fail-closed）。
pub(crate) type ProcessFact = Arc<dyn Fn(u32) -> Option<i64> + Send + Sync>;
/// 多 service 冲突探针：目标目录存在 ≥2 个可执行 service ⇒ true（证据不明）。
pub(crate) type ServiceConflictProbe = Arc<dyn Fn(&Path) -> bool + Send + Sync>;
/// 显式形态 argv 扫描：目标会话 → [(客户端 pid, 完整 argv)]（生产 = 进程表 + ESTABLISHED 复核）。
pub type ExplicitScan = Arc<dyn Fn(&str) -> Vec<(u32, Vec<String>)> + Send + Sync>;
/// 显式形态凭据读取：**客户端**进程环境取 `OPENCODE_PASSWORD`（生产 = sysinfo environ）。
pub type ExplicitEnv = Arc<dyn Fn(u32, &str) -> Option<String> + Send + Sync>;
/// 显式形态服务信息读取缝：向 argv 指认端点取 `/api/info`（带凭据）。
/// 生产 = reqwest blocking（spawn_blocking 内执行）；测试注入即时桩。
pub type ExplicitInfoFetch =
    Arc<dyn Fn(reqwest::Url, String) -> Result<Value, NativeError> + Send + Sync>;

/// 显式连接形态的证据源（可测缝；判定分支始终走 [`HubInner::verify_service_identity`]）。
pub struct ExplicitEvidenceSources {
    pub scan: ExplicitScan,
    pub env: ExplicitEnv,
    /// 服务自身 `/api/info` 读取（生产 = 带凭据 HTTP；测试注入桩）。
    pub info: ExplicitInfoFetch,
}

/// 候选路由认领结论（[`NativeHub::view_and_claim`] 的第二个返回值；任务 8 路由层
/// 据此给手机下发 `route` 与可选原因词）。
pub struct RouteClaim {
    /// 当前是否已归 Native（本次认领成功 ∨ 既有 `active` 归属）。
    pub owned: bool,
    /// 路由/写入不可用的受控原因词。当前有两类来源：
    /// 1. 「确实尝试过认领但未进入」（如旧 pending 未决 / 显式退回态）；
    /// 2. **同实例归属未证**（B1）：即使 `owned=true`（升级前已有 active 归属）也会下发，
    ///    因为此时原生写被安全门禁用。消费方不能把「有原因词」等同于「未归原生」。
    pub declined_reason: Option<&'static str>,
    pub route_version: Option<i64>,
}

/// 认领被拒的原因词：旧 `inject_queue` 该会话仍有未决行（不迁移、不重复提交，
/// 由用户先处理旧项）。换绑代际且有未决 native 动作时不成立——那种情况下旧路由
/// 仍是 `active`（`owned=true`），不产生原因词。
pub const ROUTE_DECLINED_LEGACY_PENDING: &str = "legacy_pending";

/// 认领被拒的原因词（评审 R-2）：该会话已被**显式退回**旧路径（路由 `draining`）。
/// 它不会因为「又打开了一次视图」自动复活——重新进入必须显式调用
/// `POST /opencode/route/native`。
pub const ROUTE_DECLINED_RETURNED: &str = "returned_to_legacy";

/// 单个监听 token 的真实 bind 结果。多个启动调用者共享同一实例；结果首次写入后
/// 不可覆盖（取消 guard 晚到也不能把成功改写成失败）。
#[cfg(any(windows, target_os = "macos"))]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) struct HttpBindReceipt {
    result: Mutex<Option<Result<(), String>>>,
    /// 本代受检释放确认（**与停止水位分离**）。
    ///
    /// `http_bound_stopped` 在撤销入口就前进，早于 HTTP/worker/桥的真实退出；
    /// 本标记只在完成本代受检释放的事实之后置位——DrainWork 的 release 闭包
    /// 返回 Ok，或失败登记确认本代从未发布且无资源可释放。receipt 裁剪只认
    /// 本标记：水位前进不等于资源已释放。
    release_confirmed: AtomicBool,
    completed: AtomicBool,
    ready: tokio::sync::Notify,
}

#[cfg(any(windows, target_os = "macos"))]
#[cfg_attr(not(windows), allow(dead_code))]
impl HttpBindReceipt {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            result: Mutex::new(None),
            release_confirmed: AtomicBool::new(false),
            completed: AtomicBool::new(false),
            ready: tokio::sync::Notify::new(),
        })
    }

    /// 等真实 bind 结果。每轮先注册唤醒兴趣、再检查结果：多等待者场景下不会出现
    /// “读到 None 后结果已写入、但自己尚未挂上 waiter”的丢唤醒。
    pub(crate) async fn wait(&self) -> Result<(), String> {
        loop {
            let notified = self.ready.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(result) = self
                .result
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
            {
                return result;
            }
            notified.await;
        }
    }

    fn complete(&self, result: Result<(), String>) {
        let mut state = self
            .result
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.is_some() {
            return;
        }
        *state = Some(result);
        self.completed.store(true, Ordering::SeqCst);
        drop(state);
        self.ready.notify_waiters();
        self.ready.notify_one();
    }

    /// 是否已写入最终结果。裁剪只删除已完成的回执：未完成的回执可能仍有等待者，
    /// 删除会让 `wait_bound` 永远等不到答案。
    fn is_completed(&self) -> bool {
        self.completed.load(Ordering::SeqCst)
    }

    /// 本代是否已完成受检释放（或已确认无资源可释放）。只影响回执裁剪；
    /// 不参与发布/在线/停止水位判定。
    fn is_release_confirmed(&self) -> bool {
        self.release_confirmed.load(Ordering::SeqCst)
    }

    /// 受检释放成功后的单调置位；幂等。
    fn confirm_release(&self) {
        self.release_confirmed.store(true, Ordering::SeqCst);
    }
}

/// `fail_http_bind_launch` 的原子失败结果。
///
/// `epoch` 是失败推进后的桥启停代际，释放闭包按它认领「本代及更旧」的桥；
/// `has_bridge` 表示桥槽里确实存在 `epoch <= failed_epoch` 的实例——为假时没有
/// 可释放资源，调用方不得登记空释放项（那会凭空拦住重绑）。
#[cfg(windows)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FailedLaunch {
    pub epoch: u64,
    pub has_bridge: bool,
}

/// 兼容既有桥层断言：失败结果按「推进后的代际」与裸 `u64` 比较。
#[cfg(windows)]
impl PartialEq<u64> for FailedLaunch {
    fn eq(&self, other: &u64) -> bool {
        self.epoch == *other
    }
}

#[cfg(windows)]
impl PartialEq<FailedLaunch> for u64 {
    fn eq(&self, other: &FailedLaunch) -> bool {
        *self == other.epoch
    }
}

/// 仅测试：HTTP bind 前的一次性确定性闸。成功轮可停在真实 bind 之前，测试先观察
/// 「旧桥已停、新桥未起、绑定代际仍为 0」，再放行生产 `serve` 的 bind/publish/axum。
#[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
pub(crate) struct HttpBindHold {
    reached: tokio::sync::Notify,
    release: tokio::sync::Notify,
    armed: std::sync::atomic::AtomicBool,
    reached_flag: std::sync::atomic::AtomicBool,
}

#[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
impl HttpBindHold {
    pub(crate) fn new() -> Self {
        Self {
            reached: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
            armed: std::sync::atomic::AtomicBool::new(true),
            reached_flag: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub(crate) async fn wait_for_reached(&self) {
        // `notify_waiters` 只唤醒「已在等待」的订阅者；闸可能在测试侧订阅之前
        // 就已经到达。用原子位记录到达事实，配合 notify_one 做「先发后订」也不丢。
        if self.reached_flag.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let _ = tokio::time::timeout(Duration::from_secs(5), self.reached.notified()).await;
    }

    pub(crate) fn release(self: Arc<Self>) {
        self.release.notify_one();
    }

    async fn pass(&self) {
        if self.armed.swap(false, std::sync::atomic::Ordering::SeqCst) {
            // 先登记「已到达」通知（Notify 允许先发后订，不会丢），再只等放行。
            // 注意不能在这里 join 自己的 `reached`——那会自等待，永远不返回。
            let release = self.release.notified();
            self.reached_flag
                .store(true, std::sync::atomic::Ordering::SeqCst);
            self.reached.notify_one();
            release.await;
        }
    }
}

/// 仅测试：桥启动「已监听、代际复核前」的单次确定性闸（跨模块可见）。
#[cfg(any(test, feature = "opencode-coordinator-tests"))]
pub struct BridgeStartHold {
    armed: std::sync::atomic::AtomicBool,
    pub started: tokio::sync::Notify,
    pub release: tokio::sync::Notify,
}

#[cfg(any(test, feature = "opencode-coordinator-tests"))]
impl BridgeStartHold {
    pub fn new() -> Self {
        Self {
            armed: std::sync::atomic::AtomicBool::new(true),
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        }
    }

    async fn pass(&self) {
        if self.armed.swap(false, std::sync::atomic::Ordering::SeqCst) {
            self.started.notify_one();
            self.release.notified().await;
        }
    }
}

#[cfg(any(test, feature = "opencode-coordinator-tests"))]
impl Default for BridgeStartHold {
    fn default() -> Self {
        Self::new()
    }
}

/// 仅测试：派发链「写权链（回声验证）通过后、最终 claim/入队前」的单次确定性闸
///（G1 换窗并发回归的注入点：闸内做同服务显式重选/伴表破坏，放行后派发才进入
/// 最终事务）。生产路径零分支——未装配即直通。语义与 `tests::Hold` 同形，独立
/// 定义以便 actions 模块的派发链与测试装配（跨模块可见面）。
#[cfg(any(test, feature = "opencode-coordinator-tests"))]
pub struct DispatchPreclaimHold {
    armed: std::sync::atomic::AtomicBool,
    /// 闸已到达（派发任务停在闸内）。
    pub started: tokio::sync::Notify,
    /// 放行。
    pub release: tokio::sync::Notify,
}

#[cfg(any(test, feature = "opencode-coordinator-tests"))]
impl DispatchPreclaimHold {
    fn new() -> Self {
        Self {
            armed: std::sync::atomic::AtomicBool::new(true),
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        }
    }

    async fn pass(&self) {
        use std::sync::atomic::Ordering;
        if self.armed.swap(false, Ordering::SeqCst) {
            self.started.notify_one();
            self.release.notified().await;
        }
    }
}

/// 仅测试：claim 事务内「写权（claim UPDATE）取得后、提交前」的**同步**等待闸
///（I2 写权后复核的确定性注入点）。消费是**同步自旋**（闸在 `store().with` 的
/// sync 闭包内，不能 await）：到达即通知 `started`（Notify 允许先发后订），轮询
/// `release` 原子位放行。单次有效。复现形态 = GFix 口径的「预算内进事务、写权
/// 在握后等待跨截止」（外部锁在 SQLite 3.54 读事务内写升级上立即 BUSY 不等待，
/// 见 ib_write_lock_wait_crossing_budget… 测试注释；真实跨截止等待由本闸以同
/// 位置、同语义确定性复现）。
#[cfg(any(test, feature = "opencode-coordinator-tests"))]
pub struct ClaimPostWriteHold {
    armed: std::sync::atomic::AtomicBool,
    /// 闸已到达（写权已在握，链停在本闸）。
    pub started: tokio::sync::Notify,
    /// 放行位。
    pub release: std::sync::atomic::AtomicBool,
}

#[cfg(any(test, feature = "opencode-coordinator-tests"))]
impl ClaimPostWriteHold {
    fn new() -> Self {
        Self {
            armed: std::sync::atomic::AtomicBool::new(true),
            started: tokio::sync::Notify::new(),
            release: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// 同步消费：单次有效；到达即通知，然后自旋等放行（闭包内不可 await——
    /// 测试侧放行用 `release` 原子位）。
    pub(crate) fn pass_sync(&self) {
        use std::sync::atomic::Ordering;
        if !self.armed.swap(false, Ordering::SeqCst) {
            return;
        }
        self.started.notify_one();
        while !self.release.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
}

/// 仅测试：claim **提交完成后**、原生请求开始前的**同步**等待闸（I2 fix1 发包前
/// 复核 ⑥ 的确定性注入点）。与 [`ClaimPostWriteHold`] 同形（同步自旋消费，单次
/// 有效）：闸在 dispatch 的 async 体里、`store().with` 之外，但保持同一消费形态
/// 以复用同一套测试钟纪律（OS 线程真实时钟 + 纯 waker 等待）。
#[cfg(any(test, feature = "opencode-coordinator-tests"))]
pub struct ClaimPostCommitHold {
    armed: std::sync::atomic::AtomicBool,
    /// 闸已到达（claim 已提交、链停在本闸）。
    pub started: tokio::sync::Notify,
    /// 放行位。
    pub release: std::sync::atomic::AtomicBool,
}

#[cfg(any(test, feature = "opencode-coordinator-tests"))]
impl ClaimPostCommitHold {
    fn new() -> Self {
        Self {
            armed: std::sync::atomic::AtomicBool::new(true),
            started: tokio::sync::Notify::new(),
            release: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// 同步消费：单次有效；到达即通知，然后自旋等放行。
    pub(crate) fn pass_sync(&self) {
        use std::sync::atomic::Ordering;
        if !self.armed.swap(false, Ordering::SeqCst) {
            return;
        }
        self.started.notify_one();
        while !self.release.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
}

impl NativeHub {
    /// T4（A04）：记录某设备在某会话/绑定令牌上最近一次已发布的修订快照。
    pub(crate) fn record_observed_revisions(&self, device_id: &str, view: &PublicNativeView) {
        self.cache_observed_revisions(
            device_id,
            view,
            self.begin_view_observation(),
            #[cfg(target_os = "macos")]
            None,
        );
    }

    pub(crate) fn begin_view_observation(&self) -> u64 {
        self.inner.observation_order.fetch_add(1, Ordering::Relaxed)
    }

    fn cache_observed_revisions(
        &self,
        device_id: &str,
        view: &PublicNativeView,
        publication: u64,
        #[cfg(target_os = "macos")] legacy: Option<Arc<MacClick>>,
    ) -> bool {
        let key = (
            device_id.to_owned(),
            view.session_id.clone(),
            view.binding_token.clone(),
        );
        let mut snapshot = CachedRevisionSnapshot {
            publication,
            ..Default::default()
        };
        if let Some(revision) = &view.capability_revision {
            snapshot.capability_revision = revision.clone();
            snapshot.previous_dispatch_revision = view.previous_dispatch_revision.clone();
            snapshot.turn_object_revision = view.object_revision.clone();
            snapshot.inbox_revisions = view
                .inbox
                .iter()
                .filter_map(|item| {
                    item.object_revision
                        .as_ref()
                        .map(|rev| (item.id.clone(), (rev.clone(), item.attachment_count)))
                })
                .collect();
            #[cfg(target_os = "macos")]
            {
                snapshot.legacy = legacy;
            }
        }
        let mut cache = self
            .inner
            .observed_revisions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // 失效也留有界的顺序标记，迟到的成功和失败都不能覆盖后发 GET 已发布的结果。
        if cache
            .get(&key)
            .is_some_and(|newer| newer.publication > publication)
        {
            return false;
        }
        cache.insert(key, snapshot);
        true
    }

    /// R8（P1-5）：读取当前 macOS/非 Windows 共享投影中的绑定三元组 `(binding_token, service_id, service_pid)`，
    /// 供 `bridge_status().await` 之后做跨异步代次重验。
    #[cfg(not(windows))]
    pub(crate) fn current_mac_view_binding(
        &self,
        session_id: &str,
    ) -> Option<(String, Option<String>, Option<u32>)> {
        let state = self.inner.state.lock().ok()?;
        let entry = state.sessions.get(session_id)?;
        let snapshot = entry.snapshot.as_ref()?;
        Some((
            snapshot.binding_token.clone(),
            Some(snapshot.target.runtime.service_id.clone()),
            Some(snapshot.target.runtime.pid),
        ))
    }

    /// 只读取得原绑定。沿用选择时的锁序（store → state），回调内不得访问内核或再取 store。
    #[cfg(target_os = "macos")]
    fn with_mac_revision_pin<T>(
        &self,
        view: &PublicNativeView,
        version: i64,
        use_pin: impl FnOnce(&Arc<Snapshot>, super::binding_gate::LockedWindow) -> Option<T>,
    ) -> Option<T> {
        use crate::database::dao::{opencode_actions as routes, opencode_pinned_windows as pins};
        let sid = &view.session_id;
        self.inner.store.with(|conn| {
            let tx = conn.unchecked_transaction().ok()?;
            let route = routes::route_conn(&tx, sid).ok()??;
            if route.route_state != routes::ROUTE_ACTIVE || route.route_version != version {
                return None;
            }
            let row = pins::pinned_window_conn(&tx, sid).ok()??;
            let window = super::binding_gate::LockedWindow {
                pid: u32::try_from(row.window_pid).ok()?,
                started_at_ms: row.window_started_at_ms,
                boot: row.window_boot.clone(),
            };
            let state = self.inner.state_lock();
            let entry = state.sessions.get(sid)?;
            let snapshot = entry.snapshot.as_ref()?;
            let source = state.source.as_ref()?;
            let target = &snapshot.target;
            if entry.revision != view.revision
                || view.binding_token != snapshot.binding_token
                || target.session_id != *sid
                || source.descriptor.runtime != target.runtime
                || !Arc::ptr_eq(&source.client, &snapshot.source_client)
                || source.client.is_invalidated()
                || !route.same_runtime(target)
                || window.boot.as_deref().is_none_or(str::is_empty)
                || row != HubInner::pinned_row_for(target, &window)
            {
                return None;
            }
            use_pin(snapshot, window)
        })
    }

    /// 原绑定可从持久层恢复，不补写内存 pin、不选择其它窗口。
    #[cfg(target_os = "macos")]
    pub(crate) fn mac_revision_anchor(
        &self,
        view: &PublicNativeView,
        version: Option<i64>,
    ) -> Option<MacRevisionAnchor> {
        let route_version = version?;
        let (snapshot, window) =
            self.with_mac_revision_pin(view, route_version, |snapshot, window| {
                Some((Arc::clone(snapshot), window))
            })?;
        let target = &snapshot.target;
        if self
            .inner
            .pinned_windows
            .lock()
            .ok()?
            .get(&view.session_id)
            .is_some_and(|pin| pin.target != *target || pin.window != window)
        {
            return None;
        }
        self.inner
            .verify_legacy_window_scope(target, &window)
            .ok()?;
        let processes = self
            .inner
            .mac_binary_processes(window.pid, target.runtime.pid)?;
        Some(MacRevisionAnchor {
            snapshot,
            window,
            processes,
            route_version,
        })
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn publish_mac_revision(
        &self,
        device_id: &str,
        view: &mut PublicNativeView,
        anchor: Option<MacRevisionAnchor>,
        publication: u64,
    ) -> Option<Arc<MacClick>> {
        let published = anchor.and_then(|before| {
            let value = self.compute_mac_capability_revision(
                device_id,
                view,
                Some(before.route_version),
                &before,
            )?;
            let target = &before.snapshot.target;
            self.inner
                .verify_legacy_window_scope(target, &before.window)
                .ok()?;
            if self
                .inner
                .mac_binary_processes(before.window.pid, target.runtime.pid)?
                != before.processes
            {
                return None;
            }
            view.capability_revision = Some(value);
            // 耗时的进程核验完成后，末次检查与发布共用 store、state 锁，防止 detach 之后复活旧观察。
            self.with_mac_revision_pin(view, before.route_version, |snapshot, window| {
                if !Arc::ptr_eq(&before.snapshot, snapshot) || before.window != window {
                    return None;
                }
                let click = MacClick {
                    target: target.clone(),
                    window,
                    processes: before.processes,
                    route_version: before.route_version,
                };
                let click = Arc::new(click);
                self.cache_observed_revisions(
                    device_id,
                    view,
                    publication,
                    Some(Arc::clone(&click)),
                )
                .then_some(click)
            })
        });
        if published.is_none() {
            view.capability_revision = None;
            self.cache_observed_revisions(device_id, view, publication, None);
        }
        published
    }

    /// T4/F4（A04）：基于 macOS/非 Windows 当前 `HubInner` 真实源、已锁窗口身份、双构建摘要
    /// 与完整操作契约（含规范化 OpenAPI 契约摘要）计算 `capabilityRevision`。
    /// 任一关键锚点（TUI 构建摘要、服务构建摘要、规范化 OpenAPI 摘要）缺失时 fail closed 返回 `None`。
    #[cfg(not(windows))]
    pub(crate) fn compute_mac_capability_revision(
        &self,
        device_id: &str,
        view: &PublicNativeView,
        route_version: Option<i64>,
        #[cfg(target_os = "macos")] anchor: &MacRevisionAnchor,
    ) -> Option<String> {
        let (
            listener_generation,
            service_started_at_ms,
            explicit,
            service_version,
            project_id,
            contract_attachments,
            contract_steer,
            openapi_contract_sha256,
        ) = {
            let state = self.inner.state_lock();
            let source = state.source.as_ref();
            let started = source
                .map(|s| s.descriptor.runtime.started_at_ms)
                .unwrap_or(0);
            let explicit = source.is_some_and(|s| s.descriptor.explicit);
            let version = source
                .map(|s| s.descriptor.version.clone())
                .unwrap_or_default();
            let contract_attachments = source.is_some_and(|s| s.contract_attachments);
            let contract_steer = source.is_some_and(|s| s.contract_steer);
            let openapi_contract_sha256 = source
                .map(|s| s.contract_sha256.clone())
                .unwrap_or_default();
            let project_id = state
                .sessions
                .get(&view.session_id)
                .and_then(|entry| entry.snapshot.as_ref())
                .map(|snap| snap.target.directory.to_string_lossy().into_owned())
                .unwrap_or_default();
            (
                state.source_revision,
                started,
                explicit,
                version,
                project_id,
                contract_attachments,
                contract_steer,
                openapi_contract_sha256,
            )
        };
        if openapi_contract_sha256.is_empty() {
            return None;
        }
        // F4：纳入实际已锁窗口的 pid / started_at_ms / boot，禁止退化为静态桌面标志。
        #[cfg(target_os = "macos")]
        let window = &anchor.window;
        #[cfg(not(target_os = "macos"))]
        let window = &self
            .inner
            .pinned_windows
            .lock()
            .ok()?
            .get(&view.session_id)?
            .window
            .clone();
        let window_pid = window.pid;
        let window_started_at_ms = window.started_at_ms;
        let window_boot = window.boot.as_deref().unwrap_or_default();
        let window_pid_str = window_pid.to_string();
        let window_started_str = window_started_at_ms.to_string();
        let window_binding = super::types::revision_digest(
            "oc-mac-window-binding-v1",
            &[
                if view.desktop_bound {
                    "desktop_bound"
                } else {
                    "desktop_unbound"
                },
                if explicit { "explicit" } else { "managed" },
                &window_pid_str,
                &window_started_str,
                window_boot,
                #[cfg(target_os = "macos")]
                &anchor.processes[0].1.to_string(),
            ],
        );
        // F4：双构建摘要分别从真实 TUI 进程与服务进程取样；任一不可证时 fail closed 返回 None，
        // 绝不静默用空串冒充可写 capability_revision。
        let tui_sha256 = self
            .inner
            .tui_binary_sha_cached(window_pid, window_started_at_ms)?;
        let service_sha256 = self
            .inner
            .service_binary_sha_cached(view.service_pid?, service_started_at_ms)?;
        // F4：契约摘要包含规范化 OpenAPI 摘要、操作表、逐操作裁决、子能力（附件/改投）及服务版本。
        let capabilities_json = serde_json::to_string(&view.capabilities).unwrap_or_default();
        let decisions_json = serde_json::to_string(&view.operation_decisions).unwrap_or_default();
        let attachments_flag = if contract_attachments { "1" } else { "0" };
        let steer_flag = if contract_steer { "1" } else { "0" };
        let contract_digest = super::types::revision_digest(
            "oc-mac-contract-v2",
            &[
                &openapi_contract_sha256,
                &service_version,
                &capabilities_json,
                &decisions_json,
                attachments_flag,
                steer_flag,
            ],
        );
        let input = super::types::CapabilityRevisionInput {
            platform: "macos",
            window_binding: &window_binding,
            device_id,
            listener_generation,
            service_id: view.service_id.as_deref().unwrap_or_default(),
            service_pid: view.service_pid.unwrap_or_default(),
            service_started_at_ms,
            #[cfg(target_os = "macos")]
            service_creation: anchor.processes[1].1,
            #[cfg(not(target_os = "macos"))]
            service_creation: service_started_at_ms.max(0) as u64,
            project_id: &project_id,
            directory: view.directory.as_deref().unwrap_or_default(),
            route_version,
            tui_sha256: &tui_sha256,
            service_sha256: &service_sha256,
            contract_sha256: &contract_digest,
            rule_revision: super::types::ADMISSION_RULE_REVISION,
        };
        Some(super::types::compute_capability_revision(&input))
    }

    /// 旧显式组合仍需原窗同代，同 SID 新窗的出现不能由原窗 ACK 排除。
    /// 不持有账本锁以外的状态锁，不重新发现或选择接收服务。
    #[cfg(target_os = "macos")]
    pub(in crate::services::opencode_native) fn verify_legacy_window_scope(
        &self,
        target: &NativeTarget,
        locked: &super::binding_gate::LockedWindow,
    ) -> Result<(), NativeError> {
        self.inner.verify_legacy_window_scope(target, locked)
    }

    /// 返回真实观察窗口对应的 7B 归属轨道（无观察/歧义返回 `None`）。
    #[cfg(not(windows))]
    pub(in crate::services::opencode_native) fn macos_track_for_session(
        &self,
        session_id: &str,
    ) -> Option<&'static str> {
        #[cfg(target_os = "macos")]
        {
            let hint_pid = (self.inner.gate_locked_window)(session_id).map(|w| w.pid);
            match super::macos_send::resolve_macos_window_track(
                &self.inner.input,
                &|path| self.inner.read_service_registration(path),
                &*self.inner.process_fact,
                session_id,
                hint_pid,
            ) {
                super::macos_send::MacosTrackResolution::PhysicalV2 { .. } => {
                    Some(crate::database::dao::opencode_actions::ATTRIBUTION_TRACK_PHYSICAL_V2)
                }
                super::macos_send::MacosTrackResolution::H02Legacy => {
                    Some(crate::database::dao::opencode_actions::ATTRIBUTION_TRACK_H02_LEGACY)
                }
                super::macos_send::MacosTrackResolution::ReadOnly(_)
                | super::macos_send::MacosTrackResolution::NoObservation => None,
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = session_id;
            None
        }
    }

    /// 供 macOS 非逐窗 `opencode_native` 附件上传签发 `opencode_upload_objects` 行使用。
    /// 若存在已验证 `PhysicalV2` 观察窗口，写入真实窗口与服务代际元数据；
    /// 否则写入诚实的非空占位标识，避免伪造窗口身份同时满足 `issue_object` 非空约束。
    #[cfg(target_os = "macos")]
    pub(crate) async fn capture_macos_upload_scope(
        &self,
        target: &NativeTarget,
        route_version: i64,
        click: Option<Arc<MacClick>>,
    ) -> Result<MacosUploadScope, NativeError> {
        let stale = || {
            NativeError::new(
                codes::OC_BINDING_STALE,
                "the observed upload target changed",
            )
        };
        let click = click.ok_or_else(stale)?;
        self.store()
            .with(|conn| self.verify_mac_click(conn, &click, target))?;
        let window = self.verify_target_identity_capturing(target).await?;
        if window.as_ref() != Some(&click.window) || route_version != click.route_version {
            return Err(stale());
        }
        let source = self
            .inner
            .source_for_session_pinned(&target.session_id, Some(target))
            .await?;
        if source.descriptor.runtime != target.runtime {
            return Err(NativeError::new(
                codes::OC_BINDING_STALE,
                "the original upload service changed",
            ));
        }
        self.store()
            .with(|conn| self.verify_mac_click(conn, &click, target))?;
        // 旧显式路径同样要求原契约、文件能力和两路待办，不把归属回声当作附件授权。
        let openapi = source.client.read_json(OPENAPI_PATH, &[]).await?;
        if super::client::contract_sha256(&openapi) != source.contract_sha256 {
            return Err(stale());
        }
        if !source.contract_attachments
            || !capability_allowed(&source.capabilities, NativeOperationId::Send)
        {
            return Err(contract_missing("attachment contract is unavailable"));
        }
        let session =
            super::actions::session_card(&target.session_id, &target.directory.to_string_lossy());
        let raw = self
            .inner
            .refresh_raw_from_source(&session, Some(target), Arc::clone(&source), None)
            .await?;
        if raw.pending_unavailable.is_some() || !raw.pending.is_empty() {
            return Err(NativeError::new(
                super::actions::action_codes::STATE,
                "pending state blocks upload",
            ));
        }
        self.store()
            .with(|conn| self.verify_mac_click(conn, &click, target))?;
        Ok(MacosUploadScope {
            target: target.clone(),
            metadata: self.macos_upload_target_metadata(target),
            click,
            route_version,
            source,
            window,
        })
    }

    /// 在调用者已有的设备库连接上读同一份路由及 pin，不重入 DeviceStore、不发探针。
    #[cfg(target_os = "macos")]
    pub(crate) fn verify_macos_upload_scope(
        &self,
        conn: &rusqlite::Connection,
        scope: &MacosUploadScope,
    ) -> Result<(), NativeError> {
        use crate::database::dao::{opencode_actions as actions, opencode_pinned_windows};
        let target = &scope.target;
        let stale = || {
            NativeError::new(
                codes::OC_BINDING_STALE,
                "the original upload target changed",
            )
        };
        let unavailable = |_| NativeError::new(codes::OC_READ_BUSY, "upload scope unavailable");
        self.inner.ensure_live()?;
        if !actions::route_conn(conn, &target.session_id)
            .map_err(unavailable)?
            .is_some_and(|row| {
                row.route_state == actions::ROUTE_ACTIVE
                    && row.route_version == scope.route_version
                    && row.same_runtime(target)
            })
            || !self
                .inner
                .state_lock()
                .source
                .as_ref()
                .is_some_and(|source| {
                    Arc::ptr_eq(source, &scope.source) && !source.client.is_invalidated()
                })
            || target.directory.canonicalize().ok().as_ref() != Some(&target.directory)
            || self.macos_upload_target_metadata(target) != scope.metadata
        {
            return Err(stale());
        }
        if !scope.source.descriptor.explicit {
            let registered = discover(
                &self.inner.input,
                &|path| self.inner.read_service_registration(path),
                &*self.inner.process_fact,
            )?;
            if !same_service_descriptor(&registered, &scope.source.descriptor) {
                return Err(stale());
            }
        }
        if let Some(locked) = &scope.window {
            let pinned = opencode_pinned_windows::pinned_window_conn(conn, &target.session_id)
                .map_err(unavailable)?;
            if pinned.as_ref() != Some(&HubInner::pinned_row_for(target, locked)) {
                return Err(stale());
            }
            self.verify_legacy_window_scope(target, locked)?;
        }
        self.verify_mac_click(conn, &scope.click, target)
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn macos_upload_target_metadata(
        &self,
        target: &NativeTarget,
    ) -> MacosUploadTargetMeta {
        let hint_pid = (self.inner.gate_locked_window)(&target.session_id).map(|w| w.pid);
        match super::macos_send::resolve_macos_window_track(
            &self.inner.input,
            &|path| self.inner.read_service_registration(path),
            &*self.inner.process_fact,
            &target.session_id,
            hint_pid,
        ) {
            super::macos_send::MacosTrackResolution::PhysicalV2 {
                tui_pid,
                tui_creation_us,
                tui_boot,
                peer,
                descriptor,
                ..
            } => MacosUploadTargetMeta {
                window_identity: format!("{tui_pid}:{tui_creation_us}:{tui_boot}"),
                window_pid: i64::from(tui_pid),
                window_creation: i64::try_from(tui_creation_us).unwrap_or(0),
                window_boot: tui_boot,
                address: descriptor.endpoint.to_string(),
                service_creation: i64::try_from(peer.creation).unwrap_or(0),
            },
            _ => MacosUploadTargetMeta {
                window_identity: "macos-non-windowed".to_owned(),
                window_pid: 0,
                window_creation: 0,
                window_boot: "unknown".to_owned(),
                address: format!("runtime://{}", target.runtime.service_id),
                service_creation: self
                    .inner
                    .binary_process_creation(target.runtime.pid)
                    .and_then(|c| i64::try_from(c).ok())
                    .unwrap_or(0),
            },
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn s8_generation(&self, listener: Option<u64>) -> (u64, u64, u64) {
        (
            listener.unwrap_or_else(|| self.http_bound_token()),
            self.inner.epoch(),
            self.outbox_runtime().epoch.load(Ordering::SeqCst),
        )
    }

    /// 显式身份已经通过原设备的队列凭据核对。缺省身份只能由已发布的唯一绑定补齐。
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn s8_ticket(
        &self,
        generation: (u64, u64, u64),
        sid: &str,
        identity: Option<&str>,
        token: &str,
    ) -> Option<S8Ticket> {
        if generation.0 == 0 || token.is_empty() {
            return None;
        }
        let derived;
        let identity = match identity {
            Some(id) if !id.is_empty() => id,
            Some(_) => return None,
            None => {
                derived = self.s8_bound_window(sid, token)?;
                &derived
            }
        };
        Some(S8Ticket::new(
            generation,
            self.s8_order()?,
            sid,
            identity,
            token,
        ))
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(super) fn s8_order(&self) -> Option<u64> {
        let mut cache = self
            .inner
            .last_s8_stages
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        cache.next = cache.next.checked_add(1)?;
        Some(cache.next)
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn record_s8_stage(
        &self,
        ticket: S8Ticket,
        stage: super::connectivity::ConnectivityStage,
    ) {
        if self.update_s8(ticket, stage, false) {
            self.notify_s8(ticket, stage);
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(super) fn current_s8_action(&self, device: &str, action: &str) -> Option<S8Ticket> {
        let digest = s8_window(device, action);
        let cache = self
            .inner
            .last_s8_stages
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        cache.entries.values().find_map(|(ticket, _)| {
            (ticket.action == Some(digest) && ticket.generation == self.s8_generation(None))
                .then_some(*ticket)
        })
    }

    // 仅在 S8 锁内读取原子代际。停用先撤销消费证明，再在所有权、账本及任务锁外清理；
    // 旧 stop 迟到时按此刻仍有效的代际保留新消费者的补读。
    #[cfg(any(windows, target_os = "macos"))]
    fn s8_read_generation(&self) -> Option<(u64, u64, u64)> {
        let generation = self.s8_generation(None);
        let runtime = self.outbox_runtime();
        (generation.0 != 0
            && runtime.enabled.load(Ordering::SeqCst)
            && runtime.ready_token.load(Ordering::SeqCst) == generation.0)
            .then_some(generation)
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(super) fn retire_stale_s8_reads(&self) {
        let mut cache = self
            .inner
            .last_s8_stages
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let current = self.s8_read_generation();
        cache.reads.retain(|read| Some(read.generation) == current);
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(super) fn defer_s8_read(&self, read: S8Read) {
        let mut cache = self
            .inner
            .last_s8_stages
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let current = self.s8_read_generation();
        if current != Some(read.generation) {
            return;
        }
        cache.reads.retain(|old| Some(old.generation) == current);
        if let Some((ticket, _)) = read.receipt {
            if ticket.order
                <= cache
                    .entries
                    .get(&ticket.window)
                    .map_or(cache.floor, |(last, _)| last.order)
            {
                return;
            }
        }
        for old in &mut cache.reads {
            match (old.receipt, read.receipt) {
                (Some((a, _)), Some((b, _))) if a.window == b.window => {
                    if a.order < b.order {
                        *old = read;
                    }
                    return;
                }
                (None, None) if old.owner_action == read.owner_action => return,
                _ => {}
            }
        }
        if cache.reads.len() < 512 {
            cache.reads.push_back(read);
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(super) fn take_s8_reads(&self) -> Vec<S8Read> {
        let mut cache = self
            .inner
            .last_s8_stages
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if cache.reads.is_empty() {
            return Vec::new();
        }
        let current = self.s8_read_generation();
        cache.reads.retain(|read| Some(read.generation) == current);
        let count = cache.reads.len().min(8);
        cache.reads.drain(..count).collect()
    }

    // 已有票只能在原票仍占据当前窗口时结算。调用方在账本锁内读取真实行并更新，解锁后再通知。
    #[cfg(any(windows, target_os = "macos"))]
    pub(super) fn update_s8(
        &self,
        ticket: S8Ticket,
        stage: super::connectivity::ConnectivityStage,
        settle: bool,
    ) -> bool {
        let mut cache = self
            .inner
            .last_s8_stages
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if ticket.generation != self.s8_generation(None) {
            return false;
        }
        let prior = cache.entries.get(&ticket.window);
        if settle {
            if !prior.is_some_and(|(last, _)| {
                last.order == ticket.order
                    && last.action == ticket.action
                    && ticket.action.is_some()
            }) {
                return false;
            }
        } else if ticket.order <= prior.map_or(cache.floor, |(last, _)| last.order) {
            return false;
        }
        let changed = !prior.is_some_and(|(last, old)| {
            last.generation == ticket.generation && last.binding == ticket.binding && old == &stage
        });
        if cache.entries.len() >= 512 && prior.is_none() {
            cache.floor = cache.next;
            cache.entries.clear();
            cache.pending.clear();
            cache.reads.clear();
        }
        if changed {
            cache.pending.insert(ticket.window);
        }
        cache.entries.insert(ticket.window, (ticket, stage));
        cache.pending.contains(&ticket.window)
    }

    /// 正常视图要求绑定一致。失去服务证据的 GET 只保留同窗拒绝，不借用成功或未知结果。
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn last_s8_stage(
        &self,
        sid: &str,
        identity: Option<&str>,
        binding: Option<&str>,
    ) -> super::connectivity::ConnectivityStage {
        let idle = super::connectivity::ConnectivityStage::s8_idle();
        let derived;
        let identity = match identity {
            Some(id) if !id.is_empty() => id,
            Some(_) => return idle,
            None => {
                let Some(id) = binding.and_then(|token| self.s8_bound_window(sid, token)) else {
                    return idle;
                };
                derived = id;
                &derived
            }
        };
        let cache = self
            .inner
            .last_s8_stages
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some((ticket, stage)) = cache.entries.get(&s8_window(sid, identity)) else {
            return idle;
        };
        if ticket.generation != self.s8_generation(None) {
            return idle;
        }
        match binding {
            Some(token)
                if !token.is_empty()
                    && ticket.binding == <[u8; 32]>::from(Sha256::digest(token)) =>
            {
                *stage
            }
            None if stage.reason_code == Some("preflight_blocked") => *stage,
            _ => idle,
        }
    }

    /// R2-WP4：输出 `/opencode/view` 连接诊断日志（存在 `fail` 必打 `warn!`，全绿且未变化时仅打 `debug!` 防刷屏）。
    pub(crate) fn log_view_connectivity(
        &self,
        session_id: &str,
        window_identity: Option<&str>,
        track: &str,
        stages: &[super::connectivity::ConnectivityStage],
    ) {
        let summary = super::connectivity::format_connectivity_summary(stages);
        let has_fail = stages.iter().any(|s| s.status == "fail");
        let key = (
            session_id.to_owned(),
            window_identity.unwrap_or_default().to_owned(),
        );
        let changed = {
            let mut map = self
                .inner
                .last_connectivity_sigs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let prev = map.get(&key).map(String::as_str);
            let is_changed = prev != Some(summary.as_str());
            if is_changed {
                if map.len() >= 512 && !map.contains_key(&key) {
                    map.clear();
                }
                map.insert(key, summary);
            }
            is_changed
        };
        if has_fail || changed {
            super::connectivity::log_connectivity_stages("view", track, stages);
        }
    }

    /// R2-WP4：记录指定 `(session_id, window_identity)` 最近一次 TCP 对端是否通过本机代理豁免匹配。
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn record_proxy_exempted(
        &self,
        session_id: &str,
        window_identity: Option<&str>,
        exempted: bool,
    ) {
        let key = (
            session_id.to_owned(),
            window_identity.unwrap_or_default().to_owned(),
        );
        let mut map = self
            .inner
            .last_proxy_exempted
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if map.len() >= 512 && !map.contains_key(&key) {
            map.clear();
        }
        map.insert(key, exempted);
    }

    /// R2-WP4：读取指定 `(session_id, window_identity)` 最近一次 TCP 对端本机代理豁免事实。
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn last_proxy_exempted(
        &self,
        session_id: &str,
        window_identity: Option<&str>,
    ) -> bool {
        let key = (
            session_id.to_owned(),
            window_identity.unwrap_or_default().to_owned(),
        );
        self.inner
            .last_proxy_exempted
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .copied()
            .unwrap_or(false)
    }

    /// macOS 7B 双轨分流后的视图准入产物。
    ///
    /// 返回 `(attribution_track, admission_evidence, macos_admission_evidence, route_reason_override)`。
    #[cfg(not(windows))]
    pub(crate) fn apply_mac_view_admission(
        &self,
        view: &mut PublicNativeView,
        declined_reason: Option<&str>,
        bridge_status: Option<&BridgeStatus>,
    ) -> (
        Option<&'static str>,
        Option<super::managed_admission::AdmissionEvidence>,
        Option<super::types::MacosAdmissionEvidence>,
        Option<&'static str>,
    ) {
        #[cfg(target_os = "macos")]
        {
            let hint_pid = (self.inner.gate_locked_window)(&view.session_id).map(|w| w.pid);
            let resolution = super::macos_send::resolve_macos_window_track(
                &self.inner.input,
                &|path| self.inner.read_service_registration(path),
                &*self.inner.process_fact,
                &view.session_id,
                hint_pid,
            );
            match resolution {
                super::macos_send::MacosTrackResolution::PhysicalV2 {
                    tui_pid,
                    tui_creation_us,
                    peer,
                    descriptor,
                    ..
                } => {
                    let key_err =
                        match super::binding_key_macos::check_published_macos_binding_key_state(
                            &self.inner.store,
                        ) {
                            Ok(()) => None,
                            Err(_) => Some(codes::OC_BINDING_KEY_UNAVAILABLE),
                        };
                    let (contract_sha256, raw_caps, raw_attachments) = self
                        .inner
                        .state_lock()
                        .source
                        .as_ref()
                        .map(|s| {
                            (
                                s.contract_sha256.clone(),
                                Some(s.capabilities.clone()),
                                Some(s.contract_attachments),
                            )
                        })
                        .unwrap_or_default();
                    let tui_sha = super::macos_process::process_executable_sha256(tui_pid);
                    let srv_sha = super::macos_process::process_executable_sha256(peer.pid);
                    let (rev_snapshot, rev_error): (
                        Option<crate::database::dao::opencode_actions::RevocationSnapshot>,
                        Option<&'static str>,
                    ) = match (tui_sha.as_deref(), srv_sha.as_deref()) {
                        (Some(t), Some(s)) if !contract_sha256.is_empty() => {
                            match self.action_store().try_lookup_revocations_batch(
                                "macos",
                                super::peer_target::LAUNCH_MANAGED,
                                t,
                                s,
                                &contract_sha256,
                            ) {
                                Ok(Some(snap)) => (Some(snap), None),
                                Ok(None) => (None, Some(codes::OC_READ_BUSY)),
                                Err(_) => (None, Some(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED)),
                            }
                        }
                        _ => (None, Some(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED)),
                    };
                    let facts = super::managed_admission::ManagedHubFacts {
                        window_pid: tui_pid,
                        window_creation: tui_creation_us,
                        selected_window_unique:
                            super::macos_send::is_observed_window_unique_with_fact(
                                tui_pid,
                                &view.session_id,
                                &*self.inner.process_fact,
                            ),
                        service_pid: peer.pid,
                        service_creation: peer.creation,
                        service_creation_matches: super::macos_process::process_creation(peer.pid)
                            == Some(peer.creation)
                            && super::macos_process::process_creation(tui_pid)
                                == Some(tui_creation_us),
                        launch_form: Some(super::peer_target::LAUNCH_MANAGED),
                        service_topology: "registered",
                        tui_sha256: tui_sha.as_deref(),
                        service_sha256: srv_sha.as_deref(),
                        contract_sha256: (!contract_sha256.is_empty())
                            .then_some(contract_sha256.as_str()),
                        generation_ready: self.windows_bound_ready().is_some(),
                    };
                    let effective_declined = key_err.or(declined_reason).or(rev_error);
                    let evidence = super::macos_send::build_macos_physical_admission_evidence(
                        view,
                        &facts,
                        bridge_status,
                        Some(&descriptor.runtime),
                        rev_snapshot.as_ref(),
                        effective_declined,
                        None,
                        raw_caps.as_ref(),
                        raw_attachments,
                    );
                    return (
                        Some(crate::database::dao::opencode_actions::ATTRIBUTION_TRACK_PHYSICAL_V2),
                        Some(evidence),
                        None,
                        key_err,
                    );
                }
                super::macos_send::MacosTrackResolution::ReadOnly(err) => {
                    let key_err =
                        match super::binding_key_macos::check_published_macos_binding_key_state(
                            &self.inner.store,
                        ) {
                            Ok(()) => None,
                            Err(_) => Some(codes::OC_BINDING_KEY_UNAVAILABLE),
                        };
                    let (contract_sha256, raw_caps, raw_attachments) = self
                        .inner
                        .state_lock()
                        .source
                        .as_ref()
                        .map(|s| {
                            (
                                s.contract_sha256.clone(),
                                Some(s.capabilities.clone()),
                                Some(s.contract_attachments),
                            )
                        })
                        .unwrap_or_default();
                    let facts = super::managed_admission::ManagedHubFacts {
                        window_pid: 0,
                        window_creation: 0,
                        selected_window_unique: false,
                        service_pid: 0,
                        service_creation: 0,
                        service_creation_matches: false,
                        launch_form: None,
                        service_topology: "registered",
                        tui_sha256: None,
                        service_sha256: None,
                        contract_sha256: (!contract_sha256.is_empty())
                            .then_some(contract_sha256.as_str()),
                        generation_ready: self.windows_bound_ready().is_some(),
                    };
                    let evidence = super::macos_send::build_macos_physical_admission_evidence(
                        view,
                        &facts,
                        bridge_status,
                        None,
                        None,
                        Some(key_err.unwrap_or(&err.code)),
                        None,
                        raw_caps.as_ref(),
                        raw_attachments,
                    );
                    return (
                        Some(crate::database::dao::opencode_actions::ATTRIBUTION_TRACK_PHYSICAL_V2),
                        Some(evidence),
                        None,
                        key_err,
                    );
                }
                super::macos_send::MacosTrackResolution::H02Legacy => {
                    let evidence =
                        self.apply_mac_admission_and_evidence(view, declined_reason, bridge_status);
                    return (
                        Some(crate::database::dao::opencode_actions::ATTRIBUTION_TRACK_H02_LEGACY),
                        None,
                        Some(evidence),
                        None,
                    );
                }
                super::macos_send::MacosTrackResolution::NoObservation => {}
            }
        }
        let evidence = self.apply_mac_admission_and_evidence(view, declined_reason, bridge_status);
        (None, None, Some(evidence), None)
    }

    /// macOS 7B 动作执行前守卫（单一核心路线：全部允许操作统一回到 `actions.rs`）：
    /// - 查询冻结轨道失败或取值损坏时 fail-closed 拒写（绝不吞错）；
    /// - 已冻结 `physical_v2` 的动作若当前观察不再是 `PhysicalV2`，直接拒写（绝不跨轨回退 H02）；
    /// - `PhysicalV2` 下的 D24 禁止操作与不可读/歧义窗口在进入 `actions.rs` 前直接拒写；
    /// - 其余全部 `physical_v2` 操作（含忙时排队、`PrioritizeOutbox(Idle)`、`RebindOutbox`、
    ///   `PermissionAlways`、`AnswerGroup`、`StopSession`、`SetAgent`、`Retract`）返回 `None`，
    ///   由共享 `execute_pinned_with_revisions` 单一业务核心完成完整前置校验、冻结、回读与落账。
    #[cfg(not(windows))]
    pub(crate) async fn guard_macos_physical_execute(
        &self,
        session: &Session,
        command: &super::types::NativeCommand,
    ) -> Option<Result<super::types::ActionView, NativeError>> {
        let is_pure_local = matches!(
            &command.operation,
            super::types::NativeOperation::RetractOutbox(_)
        ) || matches!(&command.operation, super::types::NativeOperation::SetOutboxPaused(p) if p.paused);
        // 1. 先核对已落库动作的冻结轨道；DB 读失败或取值损坏一律 fail-closed。
        let (frozen, raw_track) = match self
            .action_store()
            .effective_attribution_track_raw(&command.action_id)
        {
            Ok(pair) => pair,
            Err(err) => return Some(Err(err)),
        };
        if raw_track.is_some() && frozen.is_none() {
            return Some(Err(NativeError::new(
                codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                "corrupted attribution_track value; refusing cross-track execution",
            )));
        }
        if frozen == Some(crate::database::dao::opencode_actions::ATTRIBUTION_TRACK_H02_LEGACY) {
            return None;
        }
        #[cfg(target_os = "macos")]
        {
            let hint_pid = (self.inner.gate_locked_window)(&session.id).map(|w| w.pid);
            let resolution = super::macos_send::resolve_macos_window_track(
                &self.inner.input,
                &|path| self.inner.read_service_registration(path),
                &*self.inner.process_fact,
                &session.id,
                hint_pid,
            );
            // C8：纯本地队列控制（暂停/撤回本地未发项）绝不因原窗关闭或钥匙串锁定而拦截。
            if is_pure_local {
                return None;
            }
            // 已冻结为 physical_v2 的动作，严禁跨轨落回 H02。
            if frozen == Some(crate::database::dao::opencode_actions::ATTRIBUTION_TRACK_PHYSICAL_V2)
            {
                return match resolution {
                    super::macos_send::MacosTrackResolution::PhysicalV2 { .. } => {
                        if super::actions::is_running_steer_or_promote(&command.operation) {
                            Some(Err(NativeError::d24_blocked()))
                        } else if !is_pure_local
                            && super::binding_key_macos::check_published_macos_binding_key_state(
                                &self.inner.store,
                            )
                            .is_err()
                        {
                            Some(Err(NativeError::new(
                                codes::OC_BINDING_KEY_UNAVAILABLE,
                                "binding key unavailable",
                            )))
                        } else {
                            None
                        }
                    }
                    super::macos_send::MacosTrackResolution::ReadOnly(err) => Some(Err(err)),
                    super::macos_send::MacosTrackResolution::H02Legacy
                    | super::macos_send::MacosTrackResolution::NoObservation => {
                        Some(Err(NativeError::new(
                            codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                            "physical_v2 frozen action cannot fall back to h02_legacy",
                        )))
                    }
                };
            }
            match resolution {
                super::macos_send::MacosTrackResolution::PhysicalV2 { .. } => {
                    if super::actions::is_running_steer_or_promote(&command.operation) {
                        return Some(Err(NativeError::d24_blocked()));
                    }
                    if !is_pure_local
                        && super::binding_key_macos::check_published_macos_binding_key_state(
                            &self.inner.store,
                        )
                        .is_err()
                    {
                        return Some(Err(NativeError::new(
                            codes::OC_BINDING_KEY_UNAVAILABLE,
                            "binding key unavailable",
                        )));
                    }
                    // 进入共享核心 actions.rs 执行。
                    None
                }
                super::macos_send::MacosTrackResolution::ReadOnly(err) => {
                    if is_pure_local {
                        None
                    } else {
                        Some(Err(err))
                    }
                }
                super::macos_send::MacosTrackResolution::H02Legacy
                | super::macos_send::MacosTrackResolution::NoObservation => None,
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (session, is_pure_local);
            None
        }
    }

    /// F7（A15–A17）：在只读路径（零探针写、零标题更新）基于已选窗口、插件 boot、
    /// 原生作用域、服务代次、双构建摘要与 Unix 桥旁证状态计算 `MacosAdmissionEvidence`，
    /// 并同步收紧 `view.capabilities` / `view.operation_decisions` / `view.pending` 上的远端写项。
    ///
    /// * `h02_applicable` 仅在已选窗口、未重载、双构建摘要可取且命中 `attribution_evidence`
    ///   同一条登记条目时为 `true`；未登记或缺失任一前置依据时必为 `false`；
    /// * `verification_state` 严格保持 `"unexecuted"`（只读视图不执行实时 echo-challenge）；
    /// * Unix 桥只作旁证：缺席/断开不额外封禁、单独连接不开放写入、身份明确冲突（`attested`
    ///   且 `runtime != target.runtime`）时 `bridge_state = "conflict"` 并停写。
    #[cfg(not(windows))]
    pub(crate) fn apply_mac_admission_and_evidence(
        &self,
        view: &mut PublicNativeView,
        declined_reason: Option<&str>,
        bridge_status: Option<&BridgeStatus>,
    ) -> super::types::MacosAdmissionEvidence {
        let (descriptor, target, contract_sha256) = {
            let state = self.inner.state_lock();
            let descriptor = state.source.as_ref().map(|s| s.descriptor.clone());
            let contract_sha256 = state
                .source
                .as_ref()
                .map(|s| s.contract_sha256.clone())
                .unwrap_or_default();
            let target = state
                .sessions
                .get(&view.session_id)
                .and_then(|entry| entry.snapshot.as_ref())
                .map(|snap| snap.target.clone());
            (descriptor, target, contract_sha256)
        };

        // 1. 解析 Unix 桥旁证状态（仅观察，不单独放行、缺席不封禁；身份冲突停写）。
        let bridge_state = match bridge_status {
            None => "absent",
            Some(status) if !status.attested => {
                if status.last_error.is_some() {
                    "error"
                } else {
                    "disconnected"
                }
            }
            Some(status) => match (&status.runtime, &target) {
                (Some(bridge_rt), Some(tgt)) if bridge_rt != &tgt.runtime => "conflict",
                (Some(bridge_rt), Some(tgt)) if bridge_rt == &tgt.runtime => "connected",
                _ => "unverified",
            },
        };
        let bridge_conflict = bridge_state == "conflict";

        // 2. 基于真实已选窗口、插件 boot、服务代次与双构建 SHA 计算 H02 语义准入。
        let mut admitted_key: Option<(&'static str, String, String)> = None;
        let (observer_state, h02_applicable, admission_reason) =
            if self.inner.binding_gate.is_none() {
                // 未装门（仅旧单测构造函数）：不伪造 H02 适用，也不改变既有单测能力表。
                let obs = if (self.inner.gate_locked_window)(&view.session_id).is_some() {
                    "observed"
                } else {
                    "unobserved"
                };
                (obs, false, None)
            } else {
                let (Some(descriptor), Some(target)) = (&descriptor, &target) else {
                    let obs = if (self.inner.gate_locked_window)(&view.session_id).is_some() {
                        "observed"
                    } else {
                        "unobserved"
                    };
                    let block_reason = if bridge_conflict {
                        codes::OC_BINDING_STALE
                    } else {
                        codes::OC_GATE_SEMANTICS_UNPROVEN
                    };
                    Self::block_mac_view_writes(view, block_reason);
                    return super::types::MacosAdmissionEvidence {
                        observer_state: obs.to_owned(),
                        h02_applicable: false,
                        verification_state: "unexecuted".to_owned(),
                        bridge_state: bridge_state.to_owned(),
                        reason_code: declined_reason
                            .map(str::to_owned)
                            .or_else(|| Some(block_reason.to_owned())),
                    };
                };
                if descriptor.runtime != target.runtime {
                    let obs = if (self.inner.gate_locked_window)(&view.session_id).is_some() {
                        "observed"
                    } else {
                        "unobserved"
                    };
                    Self::block_mac_view_writes(view, codes::OC_BINDING_STALE);
                    return super::types::MacosAdmissionEvidence {
                        observer_state: obs.to_owned(),
                        h02_applicable: false,
                        verification_state: "unexecuted".to_owned(),
                        bridge_state: bridge_state.to_owned(),
                        reason_code: Some(codes::OC_BINDING_STALE.to_owned()),
                    };
                }
                let lookup = self.inner.locked_window_for_write(target);
                let window = lookup(&target.session_id);
                match window {
                    None => ("unobserved", false, Some(codes::OC_GATE_SEMANTICS_UNPROVEN)),
                    Some(window) => {
                        if let Err(error) = self.inner.verify_legacy_window_scope(target, &window) {
                            if error.code == codes::OC_WINDOW_SCOPE_SHARED {
                                ("observed", false, Some(codes::OC_WINDOW_SCOPE_SHARED))
                            } else {
                                ("unobserved", false, Some(codes::OC_BINDING_STALE))
                            }
                        } else {
                            let obs = if window.boot.is_some() {
                                "observed"
                            } else {
                                "observed_no_boot"
                            };
                            match self
                                .inner
                                .admit_semantic_evidence_for_window(descriptor, Some(&window))
                            {
                                Ok(()) => {
                                    let launch_form = if descriptor.explicit {
                                        super::attribution_evidence::LAUNCH_EXPLICIT
                                    } else {
                                        super::attribution_evidence::LAUNCH_MANAGED
                                    };
                                    if let (Some(tui_sha), Some(service_sha)) = (
                                        self.inner
                                            .tui_binary_sha_cached(window.pid, window.started_at_ms)
                                            .filter(|s| !s.is_empty()),
                                        self.inner
                                            .service_binary_sha_cached(
                                                descriptor.runtime.pid,
                                                descriptor.runtime.started_at_ms,
                                            )
                                            .filter(|s| !s.is_empty()),
                                    ) {
                                        admitted_key = Some((launch_form, tui_sha, service_sha));
                                    }
                                    (obs, true, None)
                                }
                                Err(_) => (obs, false, Some(codes::OC_GATE_SEMANTICS_UNPROVEN)),
                            }
                        }
                    }
                }
            };

        // 3. 当已装门且 H02 不适用，或 Unix 桥身份明确冲突时，收紧视图内全部远端写项
        //   （只读项原样保留），与真实写门 `admit_semantic_evidence_for_window` 同口径。
        let mut revocation_reason: Option<String> = None;
        let block_reason = if bridge_conflict {
            Some(codes::OC_BINDING_STALE)
        } else if self.inner.binding_gate.is_some() && !h02_applicable {
            admission_reason.or(Some(codes::OC_GATE_SEMANTICS_UNPROVEN))
        } else {
            None
        };
        if let Some(code) = block_reason {
            Self::block_mac_view_writes(view, code);
        } else if self.inner.binding_gate.is_some() && h02_applicable {
            // 4. H02 适用且无桥冲突时，读取与 `record_verified_macos_revocation` 同键的
            //    持久反例撤销表；缺摘要/锁忙/读失败一律 fail-closed。
            match admitted_key {
                Some((launch_form, tui_sha, service_sha)) if !contract_sha256.is_empty() => {
                    match self.action_store().try_lookup_revocations_batch(
                        super::attribution_evidence::platform_word(),
                        launch_form,
                        &tui_sha,
                        &service_sha,
                        &contract_sha256,
                    ) {
                        Ok(Some(snapshot)) => {
                            if let Some(hit) = snapshot.identity.as_ref() {
                                Self::block_mac_view_writes(view, &hit.reason_code);
                                revocation_reason = Some(hit.reason_code.clone());
                            } else if !snapshot.operations.is_empty() {
                                Self::block_mac_revoked_operations(view, &snapshot);
                                if let Some(first) = snapshot.operations.values().next() {
                                    revocation_reason = Some(first.reason_code.clone());
                                }
                            }
                        }
                        Ok(None) => {
                            Self::block_mac_view_writes(view, codes::OC_READ_BUSY);
                            revocation_reason = Some(codes::OC_READ_BUSY.to_owned());
                        }
                        Err(_) => {
                            Self::block_mac_view_writes(
                                view,
                                codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                            );
                            revocation_reason =
                                Some(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED.to_owned());
                        }
                    }
                }
                _ => {
                    Self::block_mac_view_writes(view, codes::OC_GATE_SEMANTICS_UNPROVEN);
                    revocation_reason = Some(codes::OC_GATE_SEMANTICS_UNPROVEN.to_owned());
                }
            }
        }

        let reason_code = if bridge_conflict {
            Some(codes::OC_BINDING_STALE.to_owned())
        } else {
            declined_reason
                .map(str::to_owned)
                .or(revocation_reason)
                .or_else(|| admission_reason.map(str::to_owned))
        };

        super::types::MacosAdmissionEvidence {
            observer_state: observer_state.to_owned(),
            h02_applicable,
            verification_state: "unexecuted".to_owned(),
            bridge_state: bridge_state.to_owned(),
            reason_code,
        }
    }

    /// 按操作级持久撤销快照收紧 macOS 视图中匹配的操作及其依赖项（保留其它未撤销项与全部只读项）。
    #[cfg(not(windows))]
    fn block_mac_revoked_operations(
        view: &mut PublicNativeView,
        revocations: &crate::database::dao::opencode_actions::RevocationSnapshot,
    ) {
        let mut send_revoked: Option<&str> = None;
        for operation in [
            NativeOperationId::Send,
            NativeOperationId::Retract,
            NativeOperationId::PromoteInbox,
            NativeOperationId::PermissionOnce,
            NativeOperationId::PermissionReject,
            NativeOperationId::PermissionAlways,
            NativeOperationId::AnswerGroup,
            NativeOperationId::StopSession,
            NativeOperationId::SetAgent,
        ] {
            if let Some(hit) = revocations.hit_for(operation.as_str()) {
                if operation == NativeOperationId::Send {
                    send_revoked = Some(hit.reason_code.as_str());
                }
                if let Some(capability) = view.capabilities.get_mut(&operation) {
                    if capability.allowed {
                        capability.allowed = false;
                        capability.reason_code = Some(hit.reason_code.clone());
                    }
                }
                if let Some(decision) = view.operation_decisions.get_mut(operation.as_str()) {
                    if decision.allowed {
                        decision.allowed = false;
                        decision.reason_code = Some(hit.reason_code.clone());
                    }
                }
            }
        }
        if let Some(reason_code) = send_revoked {
            for key in ["attachments", "steer", "prioritize_outbox", "rebind_outbox"] {
                if let Some(decision) = view.operation_decisions.get_mut(key) {
                    if decision.allowed {
                        decision.allowed = false;
                        decision.reason_code = Some(reason_code.to_owned());
                    }
                }
            }
        }
        view.pending = pending_with_effective_decisions(&view.pending, &view.capabilities);
    }

    /// F7（A15–A17）：macOS 最终派发前的持久反例撤销复核（与 `record_verified_macos_revocation`
    /// 逐字同键；锁忙/读失败/缺摘要一律 fail-closed）。
    #[cfg(not(windows))]
    pub(in crate::services::opencode_native) fn check_macos_snapshot_revocation(
        &self,
        source: &Source,
        snapshot: &DispatchSnapshot,
        operation: NativeOperationId,
    ) -> Result<(), NativeError> {
        if self.inner.binding_gate.is_none() {
            return Ok(());
        }
        let lookup = self.inner.locked_window_for_write(&snapshot.target);
        let Some(window) = lookup(&snapshot.target.session_id) else {
            return Err(super::attribution_evidence::unproven_error());
        };
        #[cfg(target_os = "macos")]
        let (tui_sha, service_sha, launch_form) = {
            if self.macos_track_for_session(&snapshot.target.session_id)
                == Some(crate::database::dao::opencode_actions::ATTRIBUTION_TRACK_PHYSICAL_V2)
            {
                let t = super::macos_process::process_executable_sha256(window.pid)
                    .or_else(|| {
                        self.inner
                            .tui_binary_sha_cached(window.pid, window.started_at_ms)
                    })
                    .filter(|s| !s.is_empty());
                let s =
                    super::macos_process::process_executable_sha256(source.descriptor.runtime.pid)
                        .or_else(|| {
                            self.inner.service_binary_sha_cached(
                                source.descriptor.runtime.pid,
                                source.descriptor.runtime.started_at_ms,
                            )
                        })
                        .filter(|s| !s.is_empty());
                (t, s, super::peer_target::LAUNCH_MANAGED)
            } else {
                let lf = if source.descriptor.explicit {
                    super::attribution_evidence::LAUNCH_EXPLICIT
                } else {
                    super::attribution_evidence::LAUNCH_MANAGED
                };
                (
                    self.inner
                        .tui_binary_sha_cached(window.pid, window.started_at_ms)
                        .filter(|s| !s.is_empty()),
                    self.inner
                        .service_binary_sha_cached(
                            source.descriptor.runtime.pid,
                            source.descriptor.runtime.started_at_ms,
                        )
                        .filter(|s| !s.is_empty()),
                    lf,
                )
            }
        };
        #[cfg(not(target_os = "macos"))]
        let (tui_sha, service_sha, launch_form) = {
            let lf = if source.descriptor.explicit {
                super::attribution_evidence::LAUNCH_EXPLICIT
            } else {
                super::attribution_evidence::LAUNCH_MANAGED
            };
            (
                self.inner
                    .tui_binary_sha_cached(window.pid, window.started_at_ms)
                    .filter(|s| !s.is_empty()),
                self.inner
                    .service_binary_sha_cached(
                        source.descriptor.runtime.pid,
                        source.descriptor.runtime.started_at_ms,
                    )
                    .filter(|s| !s.is_empty()),
                lf,
            )
        };
        let Some(tui_sha) = tui_sha else {
            return Err(super::attribution_evidence::unproven_error());
        };
        let Some(service_sha) = service_sha else {
            return Err(super::attribution_evidence::unproven_error());
        };
        let contract_sha = if !snapshot.contract_sha256.is_empty() {
            snapshot.contract_sha256.as_str()
        } else {
            source.contract_sha256.as_str()
        };
        if contract_sha.is_empty() {
            return Err(super::attribution_evidence::unproven_error());
        }
        match self.action_store().try_lookup_revocations_batch(
            super::attribution_evidence::platform_word(),
            launch_form,
            &tui_sha,
            &service_sha,
            contract_sha,
        ) {
            Ok(Some(batch)) => {
                if let Some(hit) = batch.hit_for(operation.as_str()) {
                    return Err(NativeError::new(
                        &hit.reason_code,
                        "native operation or identity revoked",
                    ));
                }
                Ok(())
            }
            Ok(None) => Err(NativeError::new(
                codes::OC_READ_BUSY,
                "revocation store is busy",
            )),
            Err(_) => Err(NativeError::new(
                codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                "revocation store unavailable",
            )),
        }
    }

    /// F7（A15–A17）：macOS 真实写路径上的 Unix 桥检查——
    /// - `physical_v2`：桥为**硬门禁**（必须 v2 握手、`!v1_upgrade_required` 且 `runtime == target.runtime`）；
    /// - `h02_legacy` / 无观察夹具：保留既有旁证语义（缺席不封禁，身份冲突停写）。
    #[cfg(not(windows))]
    pub(in crate::services::opencode_native) async fn check_macos_bridge_conflict(
        &self,
        target: &NativeTarget,
    ) -> Result<(), NativeError> {
        let is_physical_v2 = self.macos_track_for_session(&target.session_id)
            == Some(crate::database::dao::opencode_actions::ATTRIBUTION_TRACK_PHYSICAL_V2);
        let Some(status) = self.bridge_status().await else {
            if is_physical_v2 {
                return Err(NativeError::new(
                    codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                    "unix bridge v2 is required for physical_v2 writes",
                ));
            }
            return Ok(());
        };
        if is_physical_v2 && (status.v1_upgrade_required || !status.attested) {
            return Err(NativeError::new(
                codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                "unix bridge v2 attestation is required for physical_v2 writes",
            ));
        }
        if status.attested
            && status
                .runtime
                .as_ref()
                .is_some_and(|bridge_rt| bridge_rt != &target.runtime)
        {
            return Err(NativeError::new(
                codes::OC_BINDING_STALE,
                "the native bridge identity conflicts with the bound service runtime",
            ));
        }
        if is_physical_v2 && status.runtime.as_ref() != Some(&target.runtime) {
            return Err(NativeError::new(
                codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                "unix bridge runtime does not match bound service runtime",
            ));
        }
        Ok(())
    }

    /// 收紧 macOS 视图中的全部远端写操作能力与决策（保留所有只读项）。
    #[cfg(not(windows))]
    fn block_mac_view_writes(view: &mut PublicNativeView, reason_code: &str) {
        for operation in [
            NativeOperationId::Send,
            NativeOperationId::Retract,
            NativeOperationId::PromoteInbox,
            NativeOperationId::PermissionOnce,
            NativeOperationId::PermissionReject,
            NativeOperationId::PermissionAlways,
            NativeOperationId::AnswerGroup,
            NativeOperationId::StopSession,
            NativeOperationId::SetAgent,
        ] {
            if let Some(capability) = view.capabilities.get_mut(&operation) {
                if capability.allowed {
                    capability.allowed = false;
                    capability.reason_code = Some(reason_code.to_owned());
                }
            }
            if let Some(decision) = view.operation_decisions.get_mut(operation.as_str()) {
                if decision.allowed {
                    decision.allowed = false;
                    decision.reason_code = Some(reason_code.to_owned());
                }
            }
        }
        for key in ["attachments", "steer", "prioritize_outbox", "rebind_outbox"] {
            if let Some(decision) = view.operation_decisions.get_mut(key) {
                if decision.allowed {
                    decision.allowed = false;
                    decision.reason_code = Some(reason_code.to_owned());
                }
            }
        }
        view.pending = pending_with_effective_decisions(&view.pending, &view.capabilities);
    }

    /// F7：macOS 侧在 2xx 正式应答出现已证反例时写入持久撤销（fail-closed：缺任一
    /// 必填身份/构建/契约摘要或应答后契约已漂移时放弃写入）。
    #[cfg(not(windows))]
    pub(in crate::services::opencode_native) async fn record_verified_macos_revocation(
        &self,
        source: &Source,
        snapshot: &DispatchSnapshot,
        dispatched_contract_sha256: Option<&str>,
        revocation_scope: crate::database::dao::opencode_actions::RevocationScope,
        operation: &str,
        reason_code: &str,
    ) -> Result<bool, NativeError> {
        let contract_sha = match revocation_scope {
            crate::database::dao::opencode_actions::RevocationScope::Identity => "",
            crate::database::dao::opencode_actions::RevocationScope::Operation => {
                let Some(dispatched) = dispatched_contract_sha256.filter(|s| !s.is_empty()) else {
                    return Ok(false);
                };
                let openapi = source.client.read_json(OPENAPI_PATH, &[]).await?;
                let live_contract_sha = super::client::contract_sha256(&openapi);
                // 应答后若服务契约已漂移，不得对新契约写入操作级永久撤销。
                if live_contract_sha != dispatched {
                    return Ok(false);
                }
                dispatched
            }
        };
        let lookup = self.inner.locked_window_for_write(&snapshot.target);
        let Some(window) = lookup(&snapshot.target.session_id) else {
            return Ok(false);
        };
        let Some(tui_sha) = self
            .inner
            .tui_binary_sha_cached(window.pid, window.started_at_ms)
            .filter(|s| !s.is_empty())
        else {
            return Ok(false);
        };
        let Some(service_sha) = self
            .inner
            .service_binary_sha_cached(
                source.descriptor.runtime.pid,
                source.descriptor.runtime.started_at_ms,
            )
            .filter(|s| !s.is_empty())
        else {
            return Ok(false);
        };
        let launch_form = if source.descriptor.explicit {
            super::attribution_evidence::LAUNCH_EXPLICIT
        } else {
            super::attribution_evidence::LAUNCH_MANAGED
        };
        self.action_store().record_revocation(
            revocation_scope,
            super::attribution_evidence::platform_word(),
            launch_form,
            &tui_sha,
            &service_sha,
            contract_sha,
            operation,
            reason_code,
        )
    }

    /// T4（A04）：读取某设备/会话/绑定令牌最近一次已发布的修订快照。
    pub(crate) fn observed_revisions_for(
        &self,
        device_id: &str,
        session_id: &str,
        binding_token: &str,
    ) -> Option<CachedRevisionSnapshot> {
        let key = (
            device_id.to_owned(),
            session_id.to_owned(),
            binding_token.to_owned(),
        );
        let current = || {
            self.inner
                .observed_revisions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&key)
                .cloned()
        };
        let snapshot = current().filter(|s| !s.capability_revision.is_empty())?;
        #[cfg(target_os = "macos")]
        if let Some(click) = &snapshot.legacy {
            // 不持缓存锁取库锁或访问内核，返回前再次确认观察未被更新。
            self.store()
                .with(|conn| self.verify_mac_click(conn, click, &click.target))
                .ok()?;
            if current()? != snapshot {
                return None;
            }
        }
        Some(snapshot)
    }

    /// 调用方传入已有连接，既能核验提交事务内的状态，也能在发包前独立复核。
    #[cfg(target_os = "macos")]
    pub(super) fn verify_mac_click(
        &self,
        conn: &rusqlite::Connection,
        click: &MacClick,
        target: &NativeTarget,
    ) -> Result<(), NativeError> {
        use crate::database::dao::{opencode_actions as routes, opencode_pinned_windows as pins};
        let stale =
            || NativeError::new(codes::OC_BINDING_STALE, "the original click target changed");
        if target != &click.target
            || !routes::route_conn(conn, &target.session_id)
                .map_err(|_| stale())?
                .is_some_and(|r| {
                    r.route_state == routes::ROUTE_ACTIVE
                        && r.same_runtime(target)
                        && r.route_version == click.route_version
                })
            || pins::pinned_window_conn(conn, &target.session_id).map_err(|_| stale())?
                != Some(HubInner::pinned_row_for(target, &click.window))
            || self
                .inner
                .mac_binary_processes(click.window.pid, target.runtime.pid)
                != Some(click.processes)
        {
            return Err(stale());
        }
        Ok(())
    }

    /// 测试仅注入定位器的显式输入；文件校验、版本探测与生产使用相同代码。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub fn set_launch_fixture(&self, path: std::path::PathBuf) {
        self.inner
            .launch_fixture
            .set(path)
            .expect("one launch fixture per hub");
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(super) fn restrict_launch_pids(&self, pids: Vec<u32>) {
        self.inner
            .launch_pids
            .set(pids.into_iter().map(sysinfo::Pid::from_u32).collect())
            .unwrap();
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn launch_service_is_unique(&self, expected_pid: u32) -> bool {
        #[cfg(test)]
        if let Some(selection) = self.inner.launch_pids.get() {
            let (pids, unreadable) = service_roster(sysinfo::ProcessesToUpdate::Some(selection));
            return sole_service_is(&pids, unreadable, expected_pid);
        }
        production_sole_service_is(expected_pid)
    }

    pub(super) fn launch_program(&self) -> Result<std::path::PathBuf, NativeError> {
        use crate::linker::program_locator;
        let locate = || {
            #[cfg(any(test, feature = "opencode-coordinator-tests"))]
            if let Some(path) = self.inner.launch_fixture.get() {
                return program_locator::resolve_program(
                    "opencode",
                    &program_locator::LocatorInput {
                        home: None,
                        path_env: "",
                        explicit: Some(path),
                        opencode_binary_env: None,
                        npm_bin_dir: None,
                    },
                );
            }
            program_locator::resolve_tool_program("opencode")
        };
        locate()
            .map(|p| p.launch_entry)
            .map_err(|e| NativeError::new(e.code, "OpenCode launch program is unavailable"))
    }

    /// 新会话尚无 TUI 关联证据，只能使用唯一且已登记的后台服务。
    pub(crate) fn discover_create_service(
        &self,
        directory: &Path,
    ) -> Result<ServiceDescriptor, NativeError> {
        self.require_unambiguous_create_service(directory)?;
        discover(
            &self.inner.input,
            &|path| self.inner.read_service_registration(path),
            &*self.inner.process_fact,
        )
    }

    /// 起窗前读取服务自身身份，不能只凭登记文件认定服务存活。
    #[cfg(any(windows, target_os = "macos"))]
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) async fn verify_create_service_info(
        &self,
        directory: &Path,
        descriptor: &ServiceDescriptor,
    ) -> Result<(), NativeError> {
        use super::platform_target::{process_creation, VerifiedPeer};
        self.verify_create_generation(directory, descriptor)?;
        let ip = descriptor
            .endpoint
            .host_str()
            .and_then(|host| host.parse().ok())
            .unwrap_or(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
        let address =
            windows_socket_addr(&descriptor.endpoint, ip).ok_or_else(windows_target_unverified)?;
        let peer = VerifiedPeer {
            address,
            pid: descriptor.runtime.pid,
            creation: process_creation(descriptor.runtime.pid)
                .ok_or_else(windows_target_unverified)?,
        };
        let client = NativeClient::new_windows_at(descriptor.clone(), peer)?;
        let info = client.read_json(INFO_PATH, &[]).await?;
        super::discovery::verify_service_info(&info, descriptor)?;
        self.verify_create_generation(directory, descriptor)?;
        Ok(())
    }

    /// 新建首页尚无 SID，以进程和已登记服务的真实连接核对归属。
    #[cfg(any(windows, target_os = "macos"))]
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn verify_create_window_peer(
        &self,
        directory: &Path,
        original: &ServiceDescriptor,
        pid: u32,
        creation_raw: u64,
    ) -> Result<(), NativeError> {
        use super::platform_target::{
            established_service_peer_detailed, process_creation, process_creation_to_unix_ms,
            PeerSelectionOutcome,
        };
        self.verify_create_generation(directory, original)?;
        let creation_ms =
            process_creation_to_unix_ms(creation_raw).ok_or_else(windows_target_unverified)?;
        if original.explicit
            || windows_explicit_endpoint(pid)?.is_some()
            || (creation_raw == 0 || process_creation(pid) != Some(creation_raw))
            || !crate::monitor::opencode_observation::windows_creation_observer_ready(
                pid,
                creation_ms,
            )
        {
            return Err(windows_target_unverified());
        }
        let registered_hint = windows_socket_addr(
            &original.endpoint,
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        )
        .filter(|addr| addr.port() != 0)
        .map(|addr| (addr, original.runtime.pid));
        let PeerSelectionOutcome::Unique { peer: selected, .. } =
            established_service_peer_detailed(pid, registered_hint, None)
        else {
            return Err(windows_target_unverified());
        };
        let (address, service_pid) = (selected.endpoint, selected.pid);
        let expected = windows_socket_addr(&original.endpoint, address.ip())
            .ok_or_else(windows_target_unverified)?;
        if address != expected
            || service_pid != original.runtime.pid
            || (self.inner.process_fact)(service_pid) != Some(original.runtime.started_at_ms)
            || (creation_raw == 0 || process_creation(pid) != Some(creation_raw))
        {
            return Err(windows_target_unverified());
        }
        self.verify_create_generation(directory, original)?;
        Ok(())
    }

    fn require_unambiguous_create_service(&self, directory: &Path) -> Result<(), NativeError> {
        if (self.inner.service_conflict)(directory) {
            return Err(NativeError::new(
                codes::OC_INSTANCE_AMBIGUOUS,
                "multiple OpenCode services are running; refusing to choose an execution owner",
            ));
        }
        Ok(())
    }

    pub(crate) fn verify_create_generation(
        &self,
        directory: &Path,
        original: &ServiceDescriptor,
    ) -> Result<String, NativeError> {
        self.require_unambiguous_create_service(directory)?;
        let bytes = self
            .inner
            .read_service_registration(self.registration_file())?;
        let current = discover(
            &self.inner.input,
            &|_| Ok(bytes.clone()),
            &*self.inner.process_fact,
        )?;
        if current.runtime != original.runtime
            || current.endpoint != original.endpoint
            || current.version != original.version
            || current.password != original.password
        {
            return Err(NativeError::new(
                codes::OC_GENERATION_MISMATCH,
                "the registered OpenCode service changed during creation",
            ));
        }
        Ok(Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect())
    }

    #[cfg(all(target_os = "macos", feature = "opencode-coordinator-tests"))]
    pub fn set_delivery_facts_for_tests(
        &self,
        facts: Arc<dyn super::lifecycle::delivery::DeliveryFacts>,
    ) {
        assert!(self.inner.delivery_facts.set(facts).is_ok());
    }

    #[cfg(target_os = "macos")]
    pub(super) fn delivery_facts(&self) -> Arc<dyn super::lifecycle::delivery::DeliveryFacts> {
        #[cfg(feature = "opencode-coordinator-tests")]
        if let Some(facts) = self.inner.delivery_facts.get() {
            return facts.clone();
        }
        Arc::new(super::lifecycle::delivery::SystemFacts)
    }

    #[cfg(target_os = "macos")]
    pub(super) fn delivery_membership(&self, sid: &str) -> u128 {
        self.inner.observation.membership_revision(sid)
    }

    #[cfg(target_os = "macos")]
    pub(super) fn delivery_windows(
        &self,
        sid: &str,
    ) -> Option<Vec<crate::monitor::opencode_observation::WindowsOpened>> {
        let (opened, unresolved) = self
            .inner
            .observation
            .windows_write_set_checked(&self.inner.input.home, sid)?;
        (!unresolved).then_some(opened)
    }

    #[cfg(target_os = "macos")]
    pub(super) fn delivery_window(
        &self,
        sid: &str,
        pid: u32,
        key: &str,
    ) -> Option<(super::binding_gate::LockedWindow, u64)> {
        self.inner
            .observation
            .windows_opened_window(sid, pid, Some(key))
    }

    pub(crate) fn registration_file(&self) -> &Path {
        &self.inner.input.state_file
    }

    /// 生产构造（惰性）：登记文件与进程事实都走真实环境，但**现在不做任何 IO**。
    ///
    /// 与注入构造的唯一差别：**装配 echo-challenge 归属写门**（H03）——每一次原生写
    /// 在预留前与取得派发权前都必须通过探针回声挑战核验（fail-closed）。
    pub fn new(store: DeviceStore) -> Self {
        let mut hub = Self::build(
            store,
            super::discovery::production_input(),
            Arc::new(production_process_fact),
            None,
            None,
            crate::monitor::opencode_observation::production_store(),
        );
        let inner = Arc::get_mut(&mut hub.inner).expect("fresh hub must not be shared");
        inner.binding_gate = Some(Arc::new(super::binding_gate::GateRuntime::production()));
        let observation = Arc::clone(&inner.observation);
        inner.gate_locked_window =
            Arc::new(move |session_id| observation.find_opened_window(session_id, None, false));
        inner.gate_tui_fact = Arc::new(|pid| {
            #[cfg(target_os = "macos")]
            {
                use super::platform_target::{
                    process_creation, terminal_presence, TerminalPresence,
                };
                if terminal_presence(pid, process_creation(pid)?) != TerminalPresence::Live {
                    return None;
                }
            }
            crate::monitor::opencode_observation::production_process_fact(pid)
        });
        // G3 建形、H2 深化：生产三形态代际事实（macOS = sysinfo + libproc 双源
        // 交叉，四证据齐备才构成正向死亡证明；单源缺席/读取失败一律 fail-closed）。
        inner.generation_fact = Arc::new(production_generation_fact);
        hub
    }

    /// 注入构造：与 [`NativeHub::new`] 共用同一实现，供测试/集成 crate 指定登记文件、
    /// 进程启动时间与多 service 冲突探针（禁止靠改进程 HOME 换发现位置）。
    ///
    /// 探针只是**环境读取**的可测缝（与 `process_fact` 同级），判定分支始终走
    /// [`HubInner::verify_service_identity`] 的生产路径——构造不绕过任何门。
    /// 传 `None` 使用生产探针（进程表扫描）。
    ///
    /// 与 [`NativeHub::new`] 的唯一差别：**不装配 echo-challenge 归属写门**（H03）。
    /// 既有用例测的是门之前的各道防线（目标确认 / 候选 / 身份 / 绑定）；写门行为由
    /// 装配后的 hub（[`NativeHub::arm_binding_gate_for_tests`]）专项覆盖。这不是
    /// 产品开关：生产构造 [`NativeHub::new`] 恒装配，本构造仅测试/夹具可达。
    pub fn with_sources(
        store: DeviceStore,
        input: DiscoveryInput,
        process_fact: ProcessFact,
        service_conflict: Option<ServiceConflictProbe>,
        explicit: Option<ExplicitEvidenceSources>,
    ) -> Self {
        Self::build(
            store,
            input,
            process_fact,
            service_conflict,
            explicit,
            crate::monitor::opencode_observation::production_store(),
        )
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn pin_scope_fixture_lifecycle_peer_for_tests(
        &self,
        pin: super::lifecycle::ScopeFixtureClientPin,
    ) {
        assert!(matches!(&self.inner.store, DeviceStore::Owned(_)));
        assert!(self.inner.scope_fixture_lifecycle_peer.set(pin).is_ok());
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn scope_fixture_lifecycle_peer_for_tests(
        &self,
    ) -> Option<&super::lifecycle::ScopeFixtureClientPin> {
        self.inner.scope_fixture_lifecycle_peer.get()
    }

    /// 第一阶段隔离夹具，独占观察缓存和 DB。保留旧参数形状以便夹具交接，
    /// 但路径和裸 PID 回调在安全后端接入前不参与取证，也不获得真实 I/O 权限。
    #[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
    pub fn with_isolated_sources_for_tests(
        store: DeviceStore,
        _input: DiscoveryInput,
        _process_fact: ProcessFact,
        _service_conflict: Option<ServiceConflictProbe>,
        _explicit: Option<ExplicitEvidenceSources>,
    ) -> Self {
        assert!(
            matches!(&store, DeviceStore::Owned(_)),
            "isolated hub requires its own store"
        );
        let observation =
            Arc::new(crate::monitor::opencode_observation::ObservationStore::default());
        let mut hub = Self::build(
            store,
            DiscoveryInput {
                home: Default::default(),
                state_file: Default::default(),
            },
            Arc::new(|_| None),
            Some(Arc::new(|_| true)),
            Some(ExplicitEvidenceSources {
                scan: Arc::new(|_| Vec::new()),
                env: Arc::new(|_, _| None),
                info: Arc::new(|_, _| Err(windows_target_unverified())),
            }),
            observation,
        );
        let inner = Arc::get_mut(&mut hub.inner).expect("fresh hub must not be shared");
        inner.isolated_observation = true;
        inner.tui_binary_sha = Arc::new(|_| None);
        inner.service_binary_sha = Arc::new(|_| None);
        hub
    }

    /// 仅测试：注入 explicit 证据源，但保留生产 ObservationStore 与真实 temp home，
    /// 让夹具子进程写入的生产观察注册文件可被读取；不设置 isolated 封印。
    /// 生产构建不可见；不改变任何生产判定。
    #[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
    pub fn with_explicit_sources_and_production_observation_for_tests(
        store: DeviceStore,
        input: DiscoveryInput,
        process_fact: ProcessFact,
        explicit: Option<ExplicitEvidenceSources>,
    ) -> Self {
        Self::build(
            store,
            input,
            process_fact,
            None,
            explicit,
            crate::monitor::opencode_observation::production_store(),
        )
    }

    /// 仅装配隔离只读取证，不启用 Router 派发、桥、采集或 HTTP 客户端。
    #[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
    pub fn attach_fixture_observation_backend_for_tests(
        &mut self,
        backend: super::windows_target::FixtureObservationBackend,
    ) -> Result<(), NativeError> {
        let inner = Arc::get_mut(&mut self.inner).ok_or_else(windows_target_unverified)?;
        if !inner.isolated_observation || inner.fixture_observation_backend.is_some() {
            return Err(windows_target_unverified());
        }
        inner.fixture_observation_backend = Some(backend);
        Ok(())
    }

    #[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
    pub fn inspect_fixture_registration_for_tests(
        &self,
        observer_pid: u32,
        observer_generation: std::num::NonZeroU64,
    ) -> Result<crate::monitor::opencode_observation::Registration, NativeError> {
        self.inner
            .fixture_observation_backend
            .as_ref()
            .and_then(|backend| backend.registration(observer_pid, observer_generation))
            .ok_or_else(windows_target_unverified)
    }

    /// 旧夹具签名仅保留拒绝语义。PID、地址与预期形态不证明子进程持有该 socket，
    /// 也不证明其 argv。禁止为填补这些证据而读取系统 TCP 表或进程表。
    #[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
    pub fn verify_fixture_connection_for_tests(
        &self,
        _observer_pid: u32,
        _observer_generation: std::num::NonZeroU64,
        _service_pid: u32,
        _service_generation: std::num::NonZeroU64,
        _observer_local: std::net::SocketAddr,
        _expect_explicit: bool,
    ) -> Result<(), NativeError> {
        Err(NativeError::new(
            codes::OC_RUNTIME_UNVERIFIED,
            "isolated connection requires authenticated child socket and argv evidence",
        ))
    }

    /// 单元测试注入桌面归属事实，保留服务冲突和代际校验；不得用于生产证明。
    #[cfg(test)]
    pub(crate) fn with_test_ownership_evidence(mut self) -> Self {
        Arc::get_mut(&mut self.inner)
            .expect("test hub must not be shared")
            .ownership_test_evidence = true;
        self
    }

    /// 底层协调器夹具专用，不是可信绑定来源，发布构建不可包含此入口。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub fn with_coordinator_sources(
        store: DeviceStore,
        input: DiscoveryInput,
        process_fact: ProcessFact,
    ) -> Self {
        let mut hub = Self::build(
            store,
            input,
            process_fact,
            None,
            None,
            crate::monitor::opencode_observation::production_store(),
        );
        Arc::get_mut(&mut hub.inner).unwrap().coordinator_test_only = true;
        hub
    }

    /// 底层协调器夹具专用（G3）：与 [`Self::with_coordinator_sources`] 同一构造，
    /// 另注入**三形态代际事实**——「明确无此 pid」等显式死亡证明形态只能经三形态缝
    /// 表达（两态缝的 None 一律保守桥接为 ReadFailure）。仅供测试表达显式形态，
    /// 不改变任何生产判定分支。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub fn with_coordinator_facts(
        store: DeviceStore,
        input: DiscoveryInput,
        process_fact: ProcessFact,
        generation_fact: GenerationFact,
    ) -> Self {
        let mut hub = Self::build(
            store,
            input,
            process_fact,
            None,
            None,
            crate::monitor::opencode_observation::production_store(),
        );
        {
            let inner = Arc::get_mut(&mut hub.inner).unwrap();
            inner.coordinator_test_only = true;
            inner.generation_fact = generation_fact;
        }
        hub
    }

    /// 仅测试：在 hub 尚未 Arc 包装前替换三形态代际事实，保留既有来源/观察装配。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub fn set_generation_fact_for_tests(
        &mut self,
        generation_fact: Arc<dyn Fn(u32) -> super::actions::ProcessFactProbe + Send + Sync>,
    ) {
        Arc::get_mut(&mut self.inner)
            .expect("generation fact must be set before the hub is shared")
            .generation_fact = generation_fact;
    }

    #[cfg(all(target_os = "macos", any(test, feature = "opencode-coordinator-tests")))]
    pub fn set_binary_creation_for_tests(
        &mut self,
        creation: Arc<dyn Fn(u32) -> Option<u64> + Send + Sync>,
    ) {
        Arc::get_mut(&mut self.inner)
            .expect("test hub must not be shared")
            .binary_creation = creation;
    }

    /// 清空本夹具中指定进程的成功缓存，让已经冻结的合法点击实际经过冷态解析。
    #[cfg(all(target_os = "macos", any(test, feature = "opencode-coordinator-tests")))]
    pub fn evict_binary_sha_for_tests(&self, pid: u32) {
        for cache in [
            &self.inner.semantic_sha_cache,
            &self.inner.service_sha_cache,
        ] {
            cache.lock().unwrap().retain(|key, _| key.0 != pid);
        }
    }

    /// 仅测试：装配 echo-challenge 归属写门并注入全部环境缝（锁定窗口查询、TUI 进程
    /// 事实、窗口/轮询/控制文件根/时钟）。生产装配见 [`NativeHub::new`]；本入口不改变
    /// 判定分支——三件套评估与 fail-closed 编排走的都是 `binding_gate` 生产路径。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    #[allow(clippy::too_many_arguments)] // 测试装配入口：8 个注入缝一一显式（见函数注释）
    pub fn arm_binding_gate_for_tests(
        &mut self,
        locked_window: super::binding_gate::LockedWindowLookup,
        tui_fact: super::binding_gate::TuiProcessFact,
        tui_binary_sha: super::attribution_evidence::TuiBinarySha,
        service_binary_sha: super::attribution_evidence::ServiceBinarySha,
        window_ms: i64,
        poll_interval_ms: u64,
        home: std::path::PathBuf,
    ) {
        let inner = Arc::get_mut(&mut self.inner).expect("test hub must not be shared");
        assert!(
            !inner.isolated_observation_unavailable(),
            "isolated hub requires a verified binding-gate backend"
        );
        inner.gate_locked_window = locked_window;
        inner.gate_tui_fact = tui_fact;
        #[cfg(target_os = "macos")]
        {
            // 默认是隔离夹具中的稳定合成代际。真实进程夹具显式装回内核事实。
            inner.binary_creation = Arc::new(|pid| Some(1_700_000_000_000_000 + u64::from(pid)));
        }
        inner.tui_binary_sha = tui_binary_sha;
        inner.service_binary_sha = service_binary_sha;
        inner.binding_gate = Some(Arc::new(super::binding_gate::GateRuntime::with(
            window_ms,
            poll_interval_ms,
            home,
            Arc::new(|| chrono::Utc::now().timestamp_millis()),
        )));
    }

    /// 安装或重载只认命令开始时已绑定的监听；关闭后等待期间不能借用新代。
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn begin_bridge_command(&self, desired: bool) -> Option<(u64, u64)> {
        use std::sync::atomic::Ordering::SeqCst;
        let ownership = self.ownership_gate();
        let token = self.http_bound_token();
        if token == 0 {
            return None;
        }
        let epoch = self.inner.bridge_generation.fetch_add(1, SeqCst) + 1;
        self.inner.bridge_desired.store(desired, SeqCst);
        Self::revoke_proof_locked(&ownership);
        Some((token, epoch))
    }

    pub(crate) async fn start_production_bridge_for_listener(
        &self,
        listener_token: u64,
        generation: u64,
    ) -> Result<(), String> {
        #[cfg(any(windows, target_os = "macos"))]
        if listener_token == 0 {
            return Err("HTTP listener is not bound".into());
        }
        if self.inner.isolated_observation_unavailable() {
            return Err("isolated hub cannot use production bridge paths or sources".into());
        }
        let input = super::discovery::production_input();
        let paths = BridgePaths::production(&input.home);
        self.start_bridge_with_token(
            paths,
            input,
            Arc::new(production_process_fact),
            listener_token,
            generation,
        )
        .await
    }

    /// 注入路径的桥启动（测试/隔离环境）。
    pub async fn start_bridge_with(
        &self,
        paths: BridgePaths,
        input: super::types::DiscoveryInput,
        process_fact: ProcessFact,
    ) -> Result<(), String> {
        if self.inner.isolated_observation_unavailable() {
            return Err("isolated hub requires a verified bridge backend".into());
        }
        if !self.bridge_desired() {
            return Ok(());
        }
        let listener_token = {
            #[cfg(any(windows, target_os = "macos"))]
            {
                self.http_bound_token()
            }
            #[cfg(not(any(windows, target_os = "macos")))]
            {
                0
            }
        };
        self.start_bridge_with_token(
            paths,
            input,
            process_fact,
            listener_token,
            self.bridge_epoch(),
        )
        .await
    }

    pub(crate) async fn start_bridge_with_token(
        &self,
        paths: BridgePaths,
        input: super::types::DiscoveryInput,
        process_fact: ProcessFact,
        listener_token: u64,
        generation: u64,
    ) -> Result<(), String> {
        if self.inner.isolated_observation_unavailable() {
            return Err("isolated hub requires a verified bridge backend".into());
        }
        if !self.bridge_desired() {
            return Err(BRIDGE_LIFECYCLE_SUPERSEDED.into());
        }
        // 远控在线时桥只能发布给持有当前监听令牌的任务；零令牌说明本次不是
        // 一次已 bind 的监听，不能先建管道。
        #[cfg(windows)]
        if listener_token == 0 {
            return Err("HTTP listener is not bound".into());
        }
        #[cfg(any(test, feature = "opencode-coordinator-tests"))]
        {
            // 同步点必须在同代启动闸外：让旧代启动/第二个并发调用都能按时到达。
            let hold = self
                .inner
                .bridge_start_test_hold
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            if let Some(hold) = hold {
                hold.pass().await;
            }
        }
        // 同代启动合并：真正的 start 与发布在同一把 hub 级闸内完成。后到者等待后
        // 直接复用 runtime，不 sleep、不重试，也不会争抢同一个命名管道。
        let _start_guard = self.inner.bridge_start.lock().await;
        let _lifecycle_guard = BRIDGE_LIFECYCLE.lock().await;
        if !self.bridge_desired() || self.bridge_epoch() != generation {
            return Err(BRIDGE_LIFECYCLE_SUPERSEDED.into());
        }
        #[cfg(any(windows, target_os = "macos"))]
        if self.http_bound_token() != listener_token {
            return Err(BRIDGE_LIFECYCLE_SUPERSEDED.into());
        }
        let existing = {
            // 叶锁内只克隆内存中的所有权。
            self.ownership_gate().slot.clone()
        };
        if let Some(existing) = existing {
            #[cfg(any(windows, target_os = "macos"))]
            let same_listener = existing.listener_epoch == listener_token;
            #[cfg(not(any(windows, target_os = "macos")))]
            let same_listener = true;
            if same_listener && existing.epoch == generation && !existing.runtime.is_stopped() {
                return Ok(());
            }
            // 旧端点必须确认释放后才能重新绑定；取消或失败时槽位仍保留原实例。
            #[cfg(windows)]
            existing.runtime.revoke();
            tokio::time::timeout(BRIDGE_SHUTDOWN_WAIT, existing.runtime.shutdown_checked())
                .await
                .map_err(|_| "OPENCODE_BRIDGE_SHUTDOWN_TIMEOUT".to_string())??;
            if !self.remove_bridge_if_same(&existing) {
                return Err(BRIDGE_LIFECYCLE_SUPERSEDED.into());
            }
        }
        if !self.bridge_desired() || self.bridge_epoch() != generation {
            return Err(BRIDGE_LIFECYCLE_SUPERSEDED.into());
        }
        #[cfg(any(windows, target_os = "macos"))]
        if self.http_bound_token() != listener_token {
            return Err(BRIDGE_LIFECYCLE_SUPERSEDED.into());
        }
        let retired_store =
            super::bridge_core::RetiredIncarnationStore::from_device_store(self.store().clone());
        #[cfg(windows)]
        let runtime = BridgeRuntime::start_for_listener_with_retired_store(
            paths,
            input,
            process_fact,
            self.inner.hub_id,
            listener_token,
            retired_store,
        )
        .await?;
        // 非 Windows 的 Unix socket 桥没有监听令牌回收语义，但共用同一套 SQLite 持久退役表。
        #[cfg(not(windows))]
        let runtime =
            BridgeRuntime::start_with_retired_store(paths, input, process_fact, retired_store)
                .await?;
        // 安装与代际复核是同一次生命周期状态提交：迟到的 runtime 只能回收自己，
        // 不能替换/摘除此前已发布的新代 runtime。
        // 临界区内只做内存交换，**不 await**：被顶掉的旧实例带出临界区后再回收。
        let (installed, displaced) = {
            // 叶锁内只核对原子值并交换内存槽。
            let mut ownership = self.ownership_gate();
            let slot = &mut ownership.slot;
            // 只允许「替换同监听中比自己更旧的实例」：更新代际或更新监听的 runtime
            // 都表明本次是迟到启动，必须放弃并回收自己，绝不能顶掉新桥。
            let listener_matches = {
                #[cfg(any(windows, target_os = "macos"))]
                {
                    slot.as_ref()
                        .is_none_or(|owned| owned.listener_epoch == listener_token)
                }
                #[cfg(not(any(windows, target_os = "macos")))]
                {
                    true
                }
            };
            let listener_current = {
                #[cfg(any(windows, target_os = "macos"))]
                {
                    self.http_bound_token() == listener_token
                }
                #[cfg(not(any(windows, target_os = "macos")))]
                {
                    let _ = listener_token;
                    true
                }
            };
            if !self.bridge_desired()
                || self.bridge_epoch() != generation
                || !listener_current
                || !listener_matches
                || slot.as_ref().is_some_and(|owned| owned.epoch > generation)
            {
                (false, None)
            } else {
                let displaced = slot.replace(OwnedBridge {
                    // 重载只推进启停代际，HTTP 监听令牌不变；桥的监听所有权必须
                    // 单独锚定，旧监听退出时才不会漏掉重载后新建的桥。
                    #[cfg(any(windows, target_os = "macos"))]
                    listener_epoch: listener_token,
                    epoch: generation,
                    runtime: Arc::clone(&runtime),
                });
                (true, displaced)
            }
        };
        // 被顶掉的更旧实例必须回收，不能任其泄漏（含旧 peer 句柄）。
        if let Some(previous) = displaced {
            previous.runtime.shutdown().await;
        }
        if !installed {
            runtime.shutdown().await;
            return Err(BRIDGE_LIFECYCLE_SUPERSEDED.into());
        }
        Ok(())
    }

    pub fn bridge_runtime(&self) -> Option<Arc<BridgeRuntime>> {
        self.ownership_gate()
            .slot
            .as_ref()
            .map(|owned| Arc::clone(&owned.runtime))
    }

    /// 设置页只读快照。等待握手快照期间，监听或桥可能已换代。
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) async fn bridge_diagnostics(&self) -> (Option<BridgeStatus>, bool) {
        let token = self.http_bound_token();
        if token == 0 {
            return (None, false);
        }
        let runtime = self.bridge_runtime();
        let status = match &runtime {
            Some(runtime) => Some(runtime.status().await),
            None => None,
        };
        let ownership = self.ownership_gate();
        let current = ownership.slot.as_ref().is_some_and(|owned| {
            owned.listener_epoch == token
                && self.http_bound_token() == token
                && !owned.runtime.is_stopped()
                && runtime
                    .as_ref()
                    .is_some_and(|r| Arc::ptr_eq(r, &owned.runtime))
        });
        (
            status.filter(|_| current),
            self.windows_bound_ready() == Some(token),
        )
    }

    pub async fn bridge_status(&self) -> Option<BridgeStatus> {
        match self.bridge_runtime() {
            Some(runtime) => Some(runtime.status().await),
            None => None,
        }
    }

    /// bind 成功后、发布在线前取得本任务独有的监听令牌。这里只发身份，不修改
    /// desired、启停代际或在线标记；真正的激活必须与停止方撤销在同一短临界区竞争。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub fn reserve_listener_token_for_tests(&self) -> u64 {
        #[cfg(windows)]
        {
            self.reserve_http_bound_token()
        }
        #[cfg(not(windows))]
        {
            0
        }
    }

    // 当前无调用方（桥代际断言现行走 bridge_listener_epoch）：保留供桥夹具接入，局部 allow。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    #[allow(dead_code)]
    pub(crate) fn bridge_epoch_for_tests(&self) -> u64 {
        self.bridge_epoch()
    }

    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub fn listener_token_for_tests(&self) -> u64 {
        #[cfg(windows)]
        {
            self.http_bound_token()
        }
        #[cfg(not(windows))]
        {
            0
        }
    }

    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub fn activate_listener_token_for_tests(&self, token: u64) -> u64 {
        #[cfg(windows)]
        {
            self.activate_http_bound_token(token)
        }
        #[cfg(not(windows))]
        {
            let _ = token;
            0
        }
    }

    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub fn revoke_listener_token_for_tests(&self, token: u64) {
        #[cfg(windows)]
        {
            self.revoke_http_bound_token(token)
        }
        #[cfg(not(windows))]
        let _ = token;
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn reserve_http_bound_token(&self) -> u64 {
        let mut ownership = self.ownership_gate();
        loop {
            let token = self
                .inner
                .http_bound_tokens
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                .wrapping_add(1);
            if token != 0 {
                // 回执只在**已证明不再需要**时裁剪，谓词 =「已完成 ∧ 已受检释放
                // 确认 ∧ 远低于当前保留水位」：
                // * 未完成（可能仍有等待者）一律保留；
                // * 未确认释放的回执一律保留——停止水位 `http_bound_stopped` 在
                //   撤销入口就前进，早于 HTTP 连接/worker/桥的真实退出，不能拿它
                //   冒充释放确认，否则刚被撤销、仍在排空中的回执会提前消失；
                // * 水位附近（幂等复用/诊断仍要读）保留最近 8 代。
                ownership.receipts.retain(|stored, receipt| {
                    !receipt.is_completed()
                        || !receipt.is_release_confirmed()
                        || stored.wrapping_add(8) >= token
                });
                return token;
            }
        }
    }

    /// 启动方在 spawn 前登记本令牌的真实 bind 等待通道；同令牌重复登记返回同一
    /// 共享状态，多个调用者等待同一结果。
    #[cfg(windows)]
    pub(crate) fn register_http_bind_receipt(&self, token: u64) -> Option<Arc<HttpBindReceipt>> {
        if token == 0 {
            return None;
        }
        // 叶锁内只操作回执表和 Arc。
        Some(
            self.ownership_gate()
                .receipts
                .entry(token)
                .or_insert_with(HttpBindReceipt::new)
                .clone(),
        )
    }

    /// 只读取得已登记的回执（幂等复用路径用；不存在则不创建）。
    #[cfg(windows)]
    pub(crate) fn http_bind_receipt(&self, token: u64) -> Option<Arc<HttpBindReceipt>> {
        if token == 0 {
            return None;
        }
        self.ownership_gate().receipts.get(&token).cloned()
    }

    /// bind 任务收尾时回执一次；首次结果获胜，重复调用为 no-op。
    ///
    /// 只完成等待结果，**不**代表本代资源已释放：release_confirmed 由受检释放
    /// （DrainWork release 闭包返回 Ok / 失败登记确认无资源）单独置位。
    #[cfg(windows)]
    pub(crate) fn finish_http_bind_receipt(&self, token: u64, result: Result<(), String>) {
        if token == 0 {
            return;
        }
        // 叶锁内只克隆 Arc，完成通知在锁外进行。
        let receipt = self.ownership_gate().receipts.get(&token).cloned();
        if let Some(receipt) = receipt {
            receipt.complete(result);
        }
    }

    /// 标记某代 bind 回执已完成**受检释放确认**（或确认本代无资源可释放）。
    ///
    /// 只影响回执裁剪，不改变监听发布/在线判定，也不推进/回退停止水位：
    /// `http_bound_stopped` 是「停止意图已撤销到哪一代」，本标记是「该代资源
    /// 确实已释放（或证明无资源）」。token 无回执（旧入口/已裁剪）时为 no-op。
    #[cfg(windows)]
    pub(crate) fn confirm_http_bind_release(&self, token: u64) {
        if token == 0 {
            return;
        }
        // 叶锁内只克隆 Arc，完成通知在锁外进行。
        let receipt = self.ownership_gate().receipts.get(&token).cloned();
        if let Some(receipt) = receipt {
            receipt.confirm_release();
        }
    }

    /// 发布本任务的 HTTP 监听令牌。停止水位已越过本令牌时拒绝发布；即使绑定任务
    /// 在停止之后才返回，也不能把旧监听或旧桥重新标成在线。
    #[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
    pub(crate) fn activate_http_bound_token(&self, token: u64) -> u64 {
        if token == 0 {
            return 0;
        }
        // 全部判定都在**同一把桥状态锁内**完成：监听令牌、启停代际、期望态与
        // runtime 归属必须一起对齐。锁外预读再进锁提交会留下 TOCTOU 窗口
        // （预读时 desired=true、提交时已被关闭方置 false），旧实现正是这样自锁/错配。
        let _state_guard = self.ownership_gate();
        self.publish_http_bound_locked(token)
    }

    /// 已持 ownership gate 时的发布实现（自然首启与同代重入共用）。
    ///
    /// 调用方必须已持锁：本函数只做内存读写，不取任何锁、不 await。
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn publish_http_bound_locked(&self, token: u64) -> u64 {
        if token == 0 {
            return 0;
        }
        if self
            .inner
            .http_bound_stopped
            .load(std::sync::atomic::Ordering::SeqCst)
            >= token
        {
            return 0;
        }
        if self
            .inner
            .http_bound_token
            .load(std::sync::atomic::Ordering::SeqCst)
            > token
        {
            return 0;
        }
        let previous_epoch = self.bridge_epoch();
        // 同一次 bind 的任务重入（含 bind 闸放行后再次 activate）复用同一令牌的
        // 已有代际；关闭后的新 bind 必须推进，旧桥才不会被新监听认作自己的。
        let same_listener = self
            .inner
            .http_bound_token
            .load(std::sync::atomic::Ordering::SeqCst)
            == token
            && previous_epoch != 0
            && self.bridge_desired();
        let epoch = if same_listener {
            previous_epoch
        } else if self.bridge_desired() && previous_epoch != 0 {
            // 期望态仍开着、但这是**新**令牌（换监听）：绑定必须落到新代际上，
            // 否则旧桥会被新监听继续认作自己的。
            self.inner
                .bridge_generation
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                + 1
        } else {
            // 自然首启（epoch=0 / desired=false）：推进代际并在同一次提交里打开期望态。
            let epoch = self
                .inner
                .bridge_generation
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                + 1;
            self.inner
                .bridge_desired
                .store(true, std::sync::atomic::Ordering::SeqCst);
            epoch
        };
        self.inner
            .bridge_listener
            .store(epoch, std::sync::atomic::Ordering::SeqCst);
        self.inner
            .http_bound_token
            .store(token, std::sync::atomic::Ordering::SeqCst);
        self.inner
            .http_bound_active
            .store(epoch, std::sync::atomic::Ordering::SeqCst);
        epoch
    }

    /// 停止方在 abort 前撤销到本令牌。水位只前进：后来更大的新监听令牌不受影响，
    /// 旧任务无论 bind 早晚都拿不到发布资格。
    ///
    /// 注意：本函数只记录**停止意图**。HTTP/worker/桥可能仍未退出，因此它
    /// **不是**释放确认；回执裁剪只认 `HttpBindReceipt::release_confirmed`
    /// （由受检释放闭包置位），不能用水位代签。
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn revoke_http_bound_token(&self, token: u64) {
        if token == 0 {
            return;
        }
        let ownership = self.ownership_gate();
        // 叶锁内仅按监听身份撤销原子证明。
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(owned) = ownership
            .slot
            .as_ref()
            .filter(|owned| owned.listener_epoch == token)
        {
            owned.runtime.revoke_proof();
        }

        self.inner
            .http_bound_stopped
            .fetch_max(token, std::sync::atomic::Ordering::SeqCst);
        let active = self
            .inner
            .http_bound_active
            .load(std::sync::atomic::Ordering::SeqCst);
        if active != 0
            && self
                .inner
                .http_bound_token
                .compare_exchange(
                    token,
                    0,
                    std::sync::atomic::Ordering::SeqCst,
                    std::sync::atomic::Ordering::SeqCst,
                )
                .is_ok()
        {
            let _ = self.inner.http_bound_active.compare_exchange(
                active,
                0,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            );
        }
        drop(ownership);
        self.retire_stale_s8_reads();
    }

    /// bind 成功后激活本次远控监听（自然首启 / 同代重入）。
    ///
    /// **令牌必须在 spawn 监听任务之前预留**（见 [`Self::reserve_http_bound_token`]），
    /// 由句柄与该任务共同持有；本函数只把这个已预留的令牌发布成在线监听。
    /// 这样停止方在 bind 尚未返回时也能撤销同一个身份。
    ///
    /// 自然首启从 `epoch == 0 / desired == false` 起步，必须由本函数完成
    /// 「推进代际 + 打开期望态 + 发布监听」这一次原子提交——不允许调用方
    /// 手工预置非零代际来绕过它。
    #[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
    pub(crate) fn activate_http_bound(&self, token: u64) -> u64 {
        self.activate_http_bound_token(token)
    }

    /// 受检释放失败时槽仍持有原令牌。只允许认领已经撤销且没有新监听接替的桥，
    /// 无句柄重试不得把仍在线的另一个监听当成遗留项。
    #[cfg(target_os = "macos")]
    fn pending_macos_release_locked(&self, ownership: &OwnershipState) -> Option<u64> {
        ownership
            .slot
            .as_ref()
            .filter(|owned| {
                owned.listener_epoch != 0
                    && self.http_bound_token() == 0
                    && owned.runtime.is_stopped()
            })
            .map(|owned| owned.listener_epoch)
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn pending_macos_release(&self) -> Option<u64> {
        self.pending_macos_release_locked(&self.ownership_gate())
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn publish_macos_listener(&self, token: u64) -> Result<u64, String> {
        use std::sync::atomic::Ordering::SeqCst;
        let ownership = self.ownership_gate();
        if self.pending_macos_release_locked(&ownership).is_some() {
            return Err("OPENCODE_LISTENER_RELEASE_UNCONFIRMED".into());
        }
        if self.inner.http_bound_tokens.load(SeqCst) != token || self.http_bound_token() == token {
            return Err(BRIDGE_LIFECYCLE_SUPERSEDED.into());
        }
        let epoch = self.publish_http_bound_locked(token);
        if epoch == 0 {
            return Err(BRIDGE_LIFECYCLE_SUPERSEDED.into());
        }
        Self::revoke_proof_locked(&ownership);
        drop(ownership);
        self.retire_stale_s8_reads();
        Ok(epoch)
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn publish_http_listener_once(&self, token: u64) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        let published = {
            let _state_guard = self.ownership_gate();
            self.inner.http_bound_token.load(SeqCst) != token
                && self.publish_http_bound_locked(token) != 0
        };
        if published {
            self.retire_stale_s8_reads();
        }
        published
    }

    /// 清空本代 HTTP 绑定事实；旧监听退出不能清掉新一代的已绑定标记。
    ///
    /// 同 `revoke_http_bound_token`：推进的水位只是「本代不再在线」，不代表
    /// HTTP/worker/桥已受检释放——`release_confirmed` 由 DrainWork 释放闭包
    /// 单独置位，二者不得混用。
    #[cfg(any(windows, target_os = "macos"))]
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn clear_http_bound(&self, token: u64) {
        let ownership = self.ownership_gate();
        // 叶锁内仅按监听身份撤销原子证明。
        #[cfg(windows)]
        if let Some(owned) = ownership
            .slot
            .as_ref()
            .filter(|owned| owned.listener_epoch == token)
        {
            owned.runtime.revoke_proof();
        }
        #[cfg(not(windows))]
        let _ = &ownership;
        use std::sync::atomic::Ordering::SeqCst;
        if token != 0
            && self
                .inner
                .http_bound_token
                .compare_exchange(token, 0, SeqCst, SeqCst)
                .is_ok()
        {
            self.inner.http_bound_stopped.fetch_max(token, SeqCst);
            self.inner.bridge_listener.store(0, SeqCst);
            self.inner.http_bound_active.store(0, SeqCst);
        }
        drop(ownership);
        self.retire_stale_s8_reads();
    }

    /// 当前在线监听的**代际**；0 表示 bind 尚未成功或监听已经退出。
    /// 桥所有权与 reload 判定用它；监听任务的令牌见 [`Self::http_bound_token`]。
    #[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
    pub(crate) fn http_bound_epoch(&self) -> u64 {
        if self.http_bound_token() == 0 {
            return 0;
        }
        self.inner
            .bridge_listener
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// 当前在线监听的**令牌**；0 表示没有仍有效的监听任务。
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn http_bound_token(&self) -> u64 {
        let token = self
            .inner
            .http_bound_token
            .load(std::sync::atomic::Ordering::SeqCst);
        if token == 0 || !self.http_listener_token_live(token) {
            return 0;
        }
        token
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn http_listener_token_live(&self, token: u64) -> bool {
        if token == 0
            || self
                .inner
                .http_bound_stopped
                .load(std::sync::atomic::Ordering::SeqCst)
                >= token
        {
            return false;
        }
        self.inner
            .http_bound_active
            .load(std::sync::atomic::Ordering::SeqCst)
            != 0
    }

    // 实际调用方仅 windows_bridge_tests（cfg(test) 且经 cfg(windows) 的 bridge_windows 编入），
    // 按实际引用收紧到 all(windows, test)：非 Windows / 非 test 的 lib 构建不再编译此死方法。
    #[cfg(all(windows, test))]
    pub(crate) fn bridge_listener_epoch(&self) -> u64 {
        #[cfg(windows)]
        {
            self.http_bound_epoch()
        }
        #[cfg(not(windows))]
        {
            0
        }
    }

    /// 仅供生产装配回归在真实 HTTP bind 前取得同步点；不改变绑定或桥状态。
    #[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
    pub(crate) fn arm_http_bind_hold_for_tests(&self, hold: Arc<HttpBindHold>) {
        *self
            .inner
            .http_bind_test_hold
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(hold);
    }

    #[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
    pub(crate) async fn http_bind_gate(&self) {
        let hold = self
            .inner
            .http_bind_test_hold
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(hold) = hold {
            hold.pass().await;
        }
    }

    /// 测试/隔离夹具的真实 HTTP bind：成功后才把当前 bridge epoch 发布为已绑定代际。
    /// listener 暂存在 hub 内，使 server.rs 的 bind 函数能原样返回「listener + 代际」。
    #[cfg(all(test, windows))]
    pub(crate) async fn bind_test_listener_and_outbox(&self) {
        let token = self.reserve_listener_token_for_tests();
        self.bind_http_listener_for_tests("127.0.0.1", 0, token)
            .await
            .expect("bind isolated test listener");
        self.outbox_runtime()
            .ready_token
            .store(token, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub async fn bind_http_listener_for_tests(
        &self,
        bind: &str,
        port: u16,
        listener_token: u64,
    ) -> Result<(), String> {
        let listener = tokio::net::TcpListener::bind((bind, port))
            .await
            .map_err(|e| format!("RSERVER_BIND_FAIL: 绑定 {bind}:{port} 失败: {e}"))?;
        #[cfg(windows)]
        let epoch = self.activate_http_bound_token(listener_token);
        #[cfg(not(windows))]
        {
            let _ = listener_token;
            let _epoch = 0;
        }
        #[cfg(windows)]
        if epoch == 0 {
            return Err("HTTP listener publication token is stale".into());
        }
        *self
            .inner
            .bridge_listener_slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(listener);
        Ok(())
    }

    // 实际调用方仅 windows_bridge_tests（cfg(test) 且经 cfg(windows) 的 bridge_windows 编入），按实际引用收紧。
    #[cfg(all(windows, test))]
    pub(crate) fn take_http_listener_for_tests(&self) -> tokio::net::TcpListener {
        self.inner
            .bridge_listener_slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            .expect("bind 成功后必须能取回 HTTP listener")
    }

    // 当前无调用方：保留供桥监听清理夹具接入，局部 allow（收紧 cfg 也消不了 test 构建死代码）。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    #[allow(dead_code)]
    pub(crate) fn clear_http_listener_for_tests(&self, epoch: u64) {
        #[cfg(windows)]
        self.clear_http_bound(epoch);
        #[cfg(not(windows))]
        let _ = epoch;
    }

    // 实际调用方仅 windows_bridge_tests（cfg(test) 且经 cfg(windows) 的 bridge_windows 编入），按实际引用收紧。
    #[cfg(all(windows, test))]
    pub(crate) fn bridge_runtime_is_epoch_for_tests(
        &self,
        runtime: &Arc<BridgeRuntime>,
        epoch: u64,
    ) -> bool {
        self.ownership_gate()
            .slot
            .as_ref()
            .is_some_and(|owned| owned.epoch == epoch && Arc::ptr_eq(&owned.runtime, runtime))
    }

    /// 设置桥的期望运行状态（远控启动/关闭、安装/卸载的唯一入口）。
    ///
    /// 每次调用推进启停代际：在途启动在落地前复核代际，迟到的启动任务因代际不等
    /// 自行丢弃；`false` 同时立刻撤销旧证明，不等磁盘配置或插件 reload。
    pub fn set_bridge_desired(&self, desired: bool) -> u64 {
        let ownership = self.ownership_gate();
        let epoch = self
            .inner
            .bridge_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        self.inner
            .bridge_desired
            .store(desired, std::sync::atomic::Ordering::SeqCst);
        if !desired {
            Self::revoke_proof_locked(&ownership);
        }
        epoch
    }

    /// 仅测试：在桥已监听、代际复核之前挂住启动，用于确定性复现「旧停机晚于新启动」
    /// 与「启动途中卸载」。生产恒 None。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub fn arm_bridge_start_hold_for_tests(&self, hold: Arc<BridgeStartHold>) {
        *self
            .inner
            .bridge_start_test_hold
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(hold);
    }

    /// 桥的启停代际：装卸、reload、关闭等命令取一次令牌，后续每步用它确认所有权。
    /// Windows 上它与 HTTP 监听令牌是两个概念：reload/装卸和关闭后的新 bind 会推进
    /// 启停代际，但只有换监听才会换掉 HTTP 令牌。
    pub fn bridge_epoch(&self) -> u64 {
        self.inner
            .bridge_generation
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// 仅当令牌仍是当前代际时才切换期望态（安装/重载/卸载交错时后者获胜）。
    ///
    /// Windows 的令牌是**启停代际**，不是 HTTP 监听令牌；reload 会推进启停代际，
    /// 监听退出时若拿 HTTP 令牌直接调用本方法会误判为已被超越。监听专属回收走
    /// [`NativeHub::stop_http_listener_bridge`]。
    pub fn set_bridge_desired_if(&self, epoch: u64, desired: bool) -> Result<u64, String> {
        let ownership = self.ownership_gate();
        if self.bridge_epoch() != epoch {
            return Err(BRIDGE_LIFECYCLE_SUPERSEDED.into());
        }
        let epoch = self
            .inner
            .bridge_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        self.inner
            .bridge_desired
            .store(desired, std::sync::atomic::Ordering::SeqCst);
        if !desired {
            Self::revoke_proof_locked(&ownership);
        }
        Ok(epoch)
    }

    /// 仅最新且未发布的监听启动失败可撤销期望态，不影响已发布监听。
    ///
    /// ownership gate 是严格叶子：临界区内只做原子判定与推进（desired=false、
    /// 代际+1），不 await、不触回调。写证明在 gate 内按桥代际以纯原子操作撤销；
    /// 物理关闭仍交给同代 DrainWork 的受检释放，本函数不猜「已释放」。
    ///
    /// 返回 `has_bridge` 供失败登记方决定是否登记释放项：桥槽没有本代/更旧实例时
    /// 没有可释放资源，登记空项只会凭空挡住后续重绑。
    #[cfg(windows)]
    pub(crate) fn fail_http_bind_launch(&self, token: u64) -> Option<FailedLaunch> {
        use std::sync::atomic::Ordering::SeqCst;
        if token == 0 {
            return None;
        }
        // 同一叶锁内原子提交失败代际并判断桥归属。
        let ownership = self.ownership_gate();
        if self.inner.http_bound_tokens.load(SeqCst) != token
            || self.http_bound_token() != 0
            || self.inner.http_bound_stopped.load(SeqCst) >= token
            || !self.bridge_desired()
        {
            return None;
        }
        let epoch = self.inner.bridge_generation.fetch_add(1, SeqCst) + 1;
        self.inner.bridge_desired.store(false, SeqCst);
        let stale = ownership.slot.as_ref().filter(|owned| owned.epoch <= epoch);
        if let Some(owned) = stale {
            owned.runtime.revoke_proof();
        }
        Some(FailedLaunch {
            epoch,
            has_bridge: stale.is_some(),
        })
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn reopen_bridge_for_listener(&self, epoch: u64, token: u64) -> Option<u64> {
        use std::sync::atomic::Ordering::SeqCst;
        let _state_guard = self.ownership_gate();
        if token == 0 || self.http_bound_token() != token || self.bridge_epoch() != epoch {
            return None;
        }
        let epoch = self.inner.bridge_generation.fetch_add(1, SeqCst) + 1;
        self.inner.bridge_desired.store(true, SeqCst);
        Some(epoch)
    }

    /// 单独卸载/重载不等待 HTTP 排空；桥自身释放仍须受检。
    pub async fn stop_bridge_at(&self, epoch: u64) {
        #[cfg(windows)]
        let _ = self.stop_bridge_at_checked(epoch).await;
        #[cfg(not(windows))]
        {
            let _guard = BRIDGE_LIFECYCLE.lock().await;
            let owned = {
                let mut ownership = self.ownership_gate();
                if ownership
                    .slot
                    .as_ref()
                    .is_some_and(|owned| owned.epoch <= epoch)
                {
                    ownership.slot.take()
                } else {
                    None
                }
            };
            if let Some(owned) = owned {
                owned.runtime.shutdown().await;
            }
        }
    }

    /// 失败、超时或取消时保留原槽和 owner，供同代重试。
    pub async fn stop_bridge_at_checked(&self, epoch: u64) -> Result<(), String> {
        let _guard = BRIDGE_LIFECYCLE.lock().await;
        let owned = self.take_bridge_if(|owned| owned.epoch <= epoch);
        if let Some(owned) = owned {
            #[cfg(windows)]
            owned.runtime.revoke();
            tokio::time::timeout(BRIDGE_SHUTDOWN_WAIT, owned.runtime.shutdown_checked())
                .await
                .map_err(|_| "OPENCODE_BRIDGE_SHUTDOWN_TIMEOUT".to_string())??;
            self.remove_bridge_if_same(&owned);
        }
        Ok(())
    }

    /// 监听代终止由调用方先完成 HTTP 排空，再按监听 owner 释放桥。
    #[cfg(windows)]
    pub async fn stop_http_listener_bridge(&self, listener_epoch: u64) {
        if listener_epoch == 0 {
            return;
        }
        let _guard = BRIDGE_LIFECYCLE.lock().await;
        let owned = self.take_bridge_if(|owned| {
            owned.listener_epoch == listener_epoch && owned.epoch <= self.bridge_epoch()
        });
        if let Some(owned) = owned {
            owned.runtime.revoke();
            if matches!(
                tokio::time::timeout(BRIDGE_SHUTDOWN_WAIT, owned.runtime.shutdown_checked()).await,
                Ok(Ok(()))
            ) {
                self.remove_bridge_if_same(&owned);
            }
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub async fn stop_http_listener_bridge_checked(
        &self,
        listener_epoch: u64,
        revoke_desired: bool,
    ) -> Result<(), String> {
        if listener_epoch == 0 {
            return Ok(());
        }
        self.revoke_http_bound_token(listener_epoch);
        if revoke_desired {
            // 叶锁内只提交原子状态并撤销匹配监听的证明。
            let ownership = self.ownership_gate();
            use std::sync::atomic::Ordering::SeqCst;
            if self.http_bound_token() == 0
                && self.inner.http_bound_tokens.load(SeqCst) == listener_epoch
                && self.bridge_desired()
            {
                self.inner.bridge_generation.fetch_add(1, SeqCst);
                self.inner.bridge_desired.store(false, SeqCst);
                if let Some(owned) = ownership
                    .slot
                    .as_ref()
                    .filter(|owned| owned.listener_epoch == listener_epoch)
                {
                    owned.runtime.revoke_proof();
                }
            }
        }
        let _guard = BRIDGE_LIFECYCLE.lock().await;
        let owned = self.take_bridge_if(|owned| {
            owned.listener_epoch == listener_epoch && owned.epoch <= self.bridge_epoch()
        });
        if let Some(owned) = owned {
            #[cfg(windows)]
            owned.runtime.revoke();
            tokio::time::timeout(BRIDGE_SHUTDOWN_WAIT, owned.runtime.shutdown_checked())
                .await
                .map_err(|_| "OPENCODE_BRIDGE_SHUTDOWN_TIMEOUT".to_string())??;
            self.remove_bridge_if_same(&owned);
        }
        #[cfg(windows)]
        super::bridge::release_retired_for_owner(self.inner.hub_id, listener_epoch).await?;
        Ok(())
    }

    pub fn bridge_desired(&self) -> bool {
        self.inner
            .bridge_desired
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// 叶锁内仅撤销原子证明，释放连接在闸外完成。
    fn revoke_proof_locked(ownership: &OwnershipState) {
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(owned) = ownership.slot.as_ref() {
            owned.runtime.revoke_proof();
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        let _ = ownership;
    }

    /// 只快照匹配实例；释放成功之前保留槽位。
    fn take_bridge_if(&self, predicate: impl FnOnce(&OwnedBridge) -> bool) -> Option<OwnedBridge> {
        self.ownership_gate()
            .slot
            .as_ref()
            .filter(|owned| predicate(owned))
            .cloned()
    }

    /// 只摘除已受检释放的同一实例。
    fn remove_bridge_if_same(&self, owned: &OwnedBridge) -> bool {
        let mut ownership = self.ownership_gate();
        if ownership
            .slot
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(&current.runtime, &owned.runtime))
        {
            ownership.slot.take();
            true
        } else {
            false
        }
    }

    /// 进程退出/测试清理专用。
    pub async fn stop_bridge(&self) {
        let _guard = BRIDGE_LIFECYCLE.lock().await;
        let owned = {
            let mut ownership = self.ownership_gate();
            self.inner
                .bridge_generation
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            ownership.slot.take()
        };
        if let Some(owned) = owned {
            owned.runtime.shutdown().await;
        }
    }

    /// **写权链**（H03 C1 接通后的公开核对入口）：服务三互证前置 + echo-challenge
    /// 归属证明 + ACK 后终验。判定细节见 [`HubInner::verify_write_authority`]。
    pub async fn verify_target_identity(
        &self,
        target: &super::types::NativeTarget,
    ) -> Result<(), NativeError> {
        self.inner.verify_write_authority(target, None).await
    }

    /// 写权链的**显式重选专用**形态（M1）：锁定窗口经 [`HubInner::reselect_window_
    /// lookup`] 覆盖（新鲜候选优先，既有绑定兜底），判据本体不放宽。仅
    /// `reenter_native_route_versioned` 的候选核验消费——一般写路径不经此入口。
    ///
    /// F12 项 1：成功时返回本轮回声验证通过的锁定窗口身份，供认领事务原样落绑定
    /// 行（提交的就是验证的那个窗口）。门未装配（测试逃逸）时为 `None`。
    async fn verify_target_identity_for_reselect(
        &self,
        target: &super::types::NativeTarget,
        candidate_client: &Arc<NativeClient>,
        previewed: Option<&super::binding_gate::LockedWindow>,
    ) -> Result<Option<super::binding_gate::LockedWindow>, NativeError> {
        let lookup = if let Some(window) = previewed {
            self.inner.recheck_previewed_window(target, window)?;
            let window = window.clone();
            Arc::new(move |_: &str| Some(window.clone())) as super::binding_gate::LockedWindowLookup
        } else {
            self.inner.reselect_window_lookup(target)
        };
        // 归属核验使用已固定的候选连接。探针不能提前安装候选来源，否则认领的来源 CAS 会拒绝本请求。
        self.inner
            .verify_write_authority_using(
                target,
                Some(candidate_client),
                Some(lookup),
                previewed.is_some(),
                None,
            )
            .await
    }

    /// 写权链的**捕获形态**（F12 项 1，view 认领路径）：与
    /// [`NativeHub::verify_target_identity`] 同一条判定链，成功时返回回声验证通过
    /// 的锁定窗口身份（门未装配时 `None`）。
    pub(crate) async fn verify_target_identity_capturing(
        &self,
        target: &super::types::NativeTarget,
    ) -> Result<Option<super::binding_gate::LockedWindow>, NativeError> {
        self.inner
            .verify_write_authority_using(target, None, None, false, None)
            .await
    }

    /// **写权链 · 实际写通道形态**：与 [`NativeHub::verify_target_identity`] 同一条
    /// 判定链，但 ACK 后终验与探针 IO 都绑定调用方给定的**实际写通道** client
    /// （派发路径在 `current_source_for` 之后传入 `source.client`）。
    ///
    /// G1 捕获形态：成功时返回本轮回声验证通过的锁定窗口身份（门未装配 = None），
    /// 供派发链把它连同路由版本带进最终派发事务做窗口 CAS（换窗后旧请求零写）。
    pub(crate) async fn verify_write_authority_with(
        &self,
        target: &super::types::NativeTarget,
        client: &Arc<NativeClient>,
        probe: Option<&ProbeAuthorization<'_>>,
    ) -> Result<Option<super::binding_gate::LockedWindow>, NativeError> {
        // G1 捕获形态：直通 `verify_write_authority_using`（不经 `verify_write_authority`
        // 的 `map(|_| ())` 丢弃臂），把本轮回声验证通过的锁定窗口身份交给派发链，
        // 供最终派发事务做窗口 CAS。门未装配（测试逃逸）时 None ⇒ 不加窗条件，
        // 与既有语义逐字一致。
        self.inner
            .verify_write_authority_using(target, Some(client), None, false, probe)
            .await
    }

    /// **写权前置**（轻量）：只跑登记/info/pid 三互证与代际核对，不做归属证明。
    /// 派发中期复核点消费（归属证明由同一次派发更靠后的写权链承担）。
    pub async fn verify_target_preconditions(
        &self,
        target: &super::types::NativeTarget,
    ) -> Result<(), NativeError> {
        self.inner.verify_service_preconditions(target).await?;
        Ok(())
    }

    /// 探针目标身份检查（I4）：该会话 id 是否是本进程创建的写门探针会话。
    pub(crate) fn is_probe_target(&self, session_id: &str) -> bool {
        self.inner
            .binding_gate
            .as_ref()
            .is_some_and(|gate| gate.is_probe_session(session_id))
    }

    /// H5 统一端到端预算（毫秒）：测试注入缝优先（>0），否则生产常量。
    pub(crate) fn action_budget_ms(&self) -> i64 {
        #[cfg(any(test, feature = "opencode-coordinator-tests"))]
        {
            let injected = self
                .inner
                .action_budget_override_ms
                .load(std::sync::atomic::Ordering::SeqCst);
            if injected > 0 {
                return injected;
            }
        }
        super::budget::ACTION_E2E_BUDGET_MS
    }

    /// 仅测试：中途调整统一预算（确定性截断注入点；见 [`Self::action_budget_ms`]）。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub fn set_action_budget_ms_for_tests(&self, budget_ms: i64) {
        self.inner
            .action_budget_override_ms
            .store(budget_ms, std::sync::atomic::Ordering::SeqCst);
    }

    /// H5 分段计时读数：echo 门单飞等待累计值（毫秒）。动作链在每次门入口前后取
    /// 差分计入「排队」段；门未装配（测试逃逸）= 恒 0。
    pub(crate) fn gate_flight_wait_total_ms(&self) -> i64 {
        self.inner
            .binding_gate
            .as_ref()
            .map(|gate| gate.flight_wait_total_ms())
            .unwrap_or(0)
    }

    /// 仅测试：在派发链「写权链（回声验证）通过后、最终 claim/入队前」装配单次闸，
    /// 返回句柄供测试等待/放行（G1 换窗并发回归的确定性注入点）。生产恒直通。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub fn arm_dispatch_preclaim_hold_for_tests(&self) -> Arc<DispatchPreclaimHold> {
        let hold = Arc::new(DispatchPreclaimHold::new());
        *self.inner.dispatch_preclaim_test_hold.lock().unwrap() = Some(Arc::clone(&hold));
        hold
    }

    /// 仅测试：派发任务侧消费闸（未装配 = 直通）。由 actions 的派发链在写权链
    /// 通过后调用。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub(crate) async fn pass_dispatch_preclaim_hold(&self) {
        let hold = self
            .inner
            .dispatch_preclaim_test_hold
            .lock()
            .unwrap()
            .clone();
        if let Some(hold) = hold {
            hold.pass().await;
        }
    }

    /// 仅测试：写连接已准备，最终 pending 尚未读取，也尚未认领或替换。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub fn arm_dispatch_final_pending_hold_for_tests(&self) -> Arc<DispatchPreclaimHold> {
        let hold = Arc::new(DispatchPreclaimHold::new());
        *self.inner.dispatch_final_pending_test_hold.lock().unwrap() = Some(Arc::clone(&hold));
        hold
    }

    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub(crate) async fn pass_dispatch_final_pending_hold(&self) {
        let hold = self
            .inner
            .dispatch_final_pending_test_hold
            .lock()
            .unwrap()
            .take();
        if let Some(hold) = hold {
            hold.pass().await;
        }
    }

    /// 仅测试：装配计时落账闸，返回句柄供测试等待/放行（I2「回执不等待计时写库」
    /// 的确定性注入点）。生产恒直通（字段恒 None）。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub fn arm_timing_persist_hold_for_tests(&mut self) -> Arc<super::budget::TimingPersistHold> {
        let hold = Arc::new(super::budget::TimingPersistHold::new());
        Arc::get_mut(&mut self.inner)
            .expect("test hub must not be shared")
            .timing_persist_test_hold = Mutex::new(Some(Arc::clone(&hold)));
        hold
    }

    /// 计时落账闸读取（未装配 = None ⇒ 落账直通）。仅测试装配可达。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub(crate) fn timing_persist_test_hold(&self) -> Option<Arc<super::budget::TimingPersistHold>> {
        self.inner.timing_persist_test_hold.lock().unwrap().clone()
    }

    /// 仅测试：装配「写权后持锁缝」——claim 事务内、写权（claim UPDATE）取得后、
    /// 提交前的单次同步等待闸（I2 写权后复核的确定性注入点）。生产恒直通。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub fn arm_claim_post_write_hold_for_tests(&mut self) -> Arc<ClaimPostWriteHold> {
        let hold = Arc::new(ClaimPostWriteHold::new());
        Arc::get_mut(&mut self.inner)
            .expect("test hub must not be shared")
            .claim_post_write_test_hold = Mutex::new(Some(Arc::clone(&hold)));
        hold
    }

    /// 写权后持锁缝读取（未装配 = None ⇒ 直通）。仅测试装配可达。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub(crate) fn claim_post_write_test_hold(&self) -> Option<Arc<ClaimPostWriteHold>> {
        self.inner
            .claim_post_write_test_hold
            .lock()
            .unwrap()
            .clone()
    }

    /// 仅测试：装配「提交后持锁缝」——claim **提交完成后**、原生请求（write_native
    /// / POST /interrupt）开始前的单次同步等待闸（I2 fix1 发包前复核 ⑥ 的确定性
    /// 注入点：在此闸内把链挂过统一预算截止，发包前复核必须在零包状态下拒绝）。
    /// 生产恒直通。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub fn arm_claim_post_commit_hold_for_tests(&mut self) -> Arc<ClaimPostCommitHold> {
        let hold = Arc::new(ClaimPostCommitHold::new());
        Arc::get_mut(&mut self.inner)
            .expect("test hub must not be shared")
            .claim_post_commit_test_hold = Mutex::new(Some(Arc::clone(&hold)));
        hold
    }

    /// 提交后持锁缝读取（未装配 = None ⇒ 直通）。仅测试装配可达。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub(crate) fn claim_post_commit_test_hold(&self) -> Option<Arc<ClaimPostCommitHold>> {
        self.inner
            .claim_post_commit_test_hold
            .lock()
            .unwrap()
            .clone()
    }

    fn build(
        store: DeviceStore,
        input: DiscoveryInput,
        process_fact: ProcessFact,
        service_conflict: Option<ServiceConflictProbe>,
        explicit: Option<ExplicitEvidenceSources>,
        observation: Arc<crate::monitor::opencode_observation::ObservationStore>,
    ) -> Self {
        let (explicit_scan, explicit_env, explicit_info) = match explicit {
            Some(sources) => (sources.scan, sources.env, sources.info),
            None => (
                Arc::new(production_explicit_scan) as ExplicitScan,
                Arc::new(production_process_env) as ExplicitEnv,
                Arc::new(production_explicit_info_fetch) as ExplicitInfoFetch,
            ),
        };
        let mut secret = [0u8; 16];
        rand::fill(&mut secret);
        // 默认从两态缝保守桥接（None ⇒ ReadFailure，fail-closed）；生产构造
        // `new` 覆写为三形态生产探针，显式形态测试经 `with_coordinator_facts`。
        let generation_fact = generation_fact_from_two_state(Arc::clone(&process_fact));
        Self {
            inner: Arc::new(HubInner {
                #[cfg(any(windows, all(test, target_os = "macos")))]
                hub_id: next_hub_id(),
                #[cfg(any(test, feature = "opencode-coordinator-tests"))]
                coordinator_test_only: false,
                #[cfg(all(
                    any(windows, target_os = "macos"),
                    feature = "opencode-coordinator-tests"
                ))]
                windows_send_test_evidence: Mutex::new(None),
                #[cfg(all(
                    any(windows, target_os = "macos"),
                    not(test),
                    not(feature = "opencode-coordinator-tests"),
                    not(debug_assertions)
                ))]
                windows_binding_key: Mutex::new(None),
                #[cfg(all(test, target_os = "macos"))]
                scope_fixture_lifecycle_peer: OnceLock::new(),
                #[cfg(test)]
                ownership_test_evidence: false,
                #[cfg(test)]
                before_claim_test_hold: Mutex::new(None),
                #[cfg(test)]
                after_claim_test_hold: Mutex::new(None),
                #[cfg(test)]
                pump_retire_test_hold: Mutex::new(None),
                #[cfg(test)]
                pump_after_route_test_hold: Mutex::new(None),
                #[cfg(test)]
                verify_before_store_test_hook: Mutex::new(None),
                #[cfg(any(test, feature = "opencode-coordinator-tests"))]
                windows_action_before_settle_test_hook: Mutex::new(None),
                #[cfg(any(test, feature = "opencode-coordinator-tests"))]
                dispatch_preclaim_test_hold: Mutex::new(None),
                #[cfg(any(test, feature = "opencode-coordinator-tests"))]
                dispatch_final_pending_test_hold: Mutex::new(None),
                #[cfg(any(test, feature = "opencode-coordinator-tests"))]
                timing_persist_test_hold: Mutex::new(None),
                #[cfg(any(test, feature = "opencode-coordinator-tests"))]
                claim_post_write_test_hold: Mutex::new(None),
                #[cfg(any(test, feature = "opencode-coordinator-tests"))]
                claim_post_commit_test_hold: Mutex::new(None),
                #[cfg(any(test, feature = "opencode-coordinator-tests"))]
                action_budget_override_ms: std::sync::atomic::AtomicI64::new(0),
                store,
                actions: OnceLock::new(),
                input,
                process_fact,
                generation_fact,
                #[cfg(any(test, feature = "opencode-coordinator-tests"))]
                launch_fixture: OnceLock::new(),
                #[cfg(all(target_os = "macos", feature = "opencode-coordinator-tests"))]
                delivery_facts: OnceLock::new(),
                #[cfg(all(test, target_os = "macos"))]
                launch_pids: OnceLock::new(),
                service_conflict: service_conflict
                    .unwrap_or_else(|| Arc::new(production_service_conflict)),
                explicit_scan,
                explicit_env,
                explicit_info,
                secret,
                stopped: AtomicBool::new(false),
                epoch: AtomicU64::new(0),
                views: AtomicUsize::new(0),
                state: Mutex::new(State::default()),
                legacy_permits: Mutex::new(HashMap::new()),
                #[cfg(any(windows, target_os = "macos"))]
                windows_read_permits: Mutex::new(HashMap::new()),
                candidate_pins: Mutex::new(HashMap::new()),
                #[cfg(any(test, feature = "opencode-coordinator-tests"))]
                candidate_preview_ttl_ms: std::sync::atomic::AtomicI64::new(
                    CANDIDATE_PREVIEW_TTL_MS,
                ),
                outbox: super::outbox::OutboxRuntime::default(),
                in_flight: Mutex::new(HashMap::new()),
                prioritize_pairs: Mutex::new(HashMap::new()),
                #[cfg(any(test, feature = "opencode-coordinator-tests"))]
                bridge_start_test_hold: Mutex::new(None),
                #[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
                http_bind_test_hold: Mutex::new(None),
                ownership: std::sync::Mutex::new(OwnershipState {
                    slot: None,
                    #[cfg(any(windows, target_os = "macos"))]
                    receipts: HashMap::new(),
                }),
                observed_revisions: Mutex::new(ObservedRevisionCache::default()),
                observation_order: AtomicU64::new(0),
                #[cfg(any(windows, target_os = "macos"))]
                last_s8_stages: Mutex::new(S8Cache::default()),
                last_connectivity_sigs: Mutex::new(HashMap::new()),
                #[cfg(any(windows, target_os = "macos"))]
                last_proxy_exempted: Mutex::new(HashMap::new()),
                bridge_start: tokio::sync::Mutex::new(()),
                #[cfg(any(windows, target_os = "macos"))]
                bridge_listener: std::sync::atomic::AtomicU64::new(0),
                #[cfg(any(windows, target_os = "macos"))]
                http_bound_active: std::sync::atomic::AtomicU64::new(0),
                #[cfg(any(windows, target_os = "macos"))]
                http_bound_token: std::sync::atomic::AtomicU64::new(0),
                #[cfg(any(windows, target_os = "macos"))]
                http_bound_stopped: std::sync::atomic::AtomicU64::new(0),
                #[cfg(any(windows, target_os = "macos"))]
                http_bound_tokens: std::sync::atomic::AtomicU64::new(0),
                #[cfg(any(test, feature = "opencode-coordinator-tests"))]
                bridge_listener_slot: std::sync::Mutex::new(None),
                bridge_desired: std::sync::atomic::AtomicBool::new(true),
                bridge_generation: std::sync::atomic::AtomicU64::new(0),
                #[cfg(any(windows, target_os = "macos"))]
                windows_seen_windows: Mutex::new(std::collections::HashMap::<
                    (String, u32),
                    windows_projection::SeenGenerations,
                >::new()),
                #[cfg(any(windows, target_os = "macos"))]
                windows_display_metadata: Mutex::new(Default::default()),
                // 写门默认未装配；`new`（生产）构造后立即装配，
                // `arm_binding_gate_for_tests` 是测试装配的唯一入口。
                binding_gate: None,
                gate_locked_window: Arc::new(|_session: &str| None),
                gate_tui_fact: Arc::new(|_pid: u32| None),
                observation,
                #[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
                isolated_observation: false,
                #[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
                fixture_observation_backend: None,
                pinned_windows: Mutex::new(HashMap::new()),
                tui_binary_sha: Arc::new(super::attribution_evidence::production_tui_binary_sha),
                service_binary_sha: Arc::new(
                    super::attribution_evidence::production_tui_binary_sha,
                ),
                #[cfg(target_os = "macos")]
                binary_creation: Arc::new(super::platform_target::process_creation),
                semantic_sha_cache: Mutex::new(HashMap::new()),
                service_sha_cache: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// 同一账本的独立 Hub 必须串行同一 ID。只在取得连接身份时持库锁，
    /// 不在锁内等待许可，弱引用随下一次获取回收。
    pub(crate) fn action_permit(&self, action_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.store()
            .with(|conn| Self::action_permit_conn(conn, action_id))
    }

    pub(crate) fn action_permit_conn(
        conn: &rusqlite::Connection,
        action_id: &str,
    ) -> Arc<tokio::sync::Mutex<()>> {
        type Permits = HashMap<(RecoveryLedger, String), std::sync::Weak<tokio::sync::Mutex<()>>>;
        static PERMITS: OnceLock<Mutex<Permits>> = OnceLock::new();
        let key = (RecoveryLedger::of(conn), action_id.to_owned());
        let mut permits = PERMITS
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        permits.retain(|_, permit| permit.strong_count() > 0);
        if let Some(permit) = permits.get(&key).and_then(std::sync::Weak::upgrade) {
            return permit;
        }
        let permit = Arc::new(tokio::sync::Mutex::new(()));
        permits.insert(key, Arc::downgrade(&permit));
        permit
    }

    /// 标记一次派发进入「真实在飞」（claim 成功后、收敛前），Drop 即摘除。
    ///
    /// `force` 只认这个集合，不认账本状态：状态可被 verify 改写，future 的存活不可。
    pub(crate) fn begin_in_flight(&self, action_id: &str) -> InFlightGuard {
        *self
            .inner
            .in_flight
            .lock()
            .unwrap()
            .entry(action_id.to_string())
            .or_insert(0) += 1;
        InFlightGuard {
            inner: Arc::clone(&self.inner),
            action_id: action_id.to_string(),
        }
    }

    /// 当前仍在飞的动作 id 快照（force 的排除集）。
    pub(crate) fn active_in_flight(&self) -> Vec<String> {
        self.inner
            .in_flight
            .lock()
            .unwrap()
            .keys()
            .cloned()
            .collect()
    }

    /// 登记**本次共同认领**的插队对（目标队列行 → 控制动作）。只有同一事务里
    /// 两行都认领成功的派发才调用；返回的守卫在派发收敛/取消/失败时释放。
    pub(crate) fn register_prioritize_pair(
        &self,
        conn: &rusqlite::Connection,
        target: &str,
        control: &str,
    ) -> PrioritizePairGuard {
        self.inner
            .prioritize_pairs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(target.to_string(), control.to_string());
        let pair = Arc::new(ActiveLedgerPair {
            ledger: RecoveryLedger::of(conn),
            target: target.to_owned(),
            control: control.to_owned(),
        });
        ACTIVE_LEDGER_PAIRS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(pair.clone());
        PrioritizePairGuard {
            inner: Arc::clone(&self.inner),
            pair,
        }
    }

    /// 本次共同认领的插队对是否仍然在飞：只查显式登记，不回查账本历史。
    pub(crate) fn prioritize_pair_in_flight(&self, action_id: &str) -> bool {
        let pairs = self
            .inner
            .prioritize_pairs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // 控制行本身在飞（values 命中），或该行是被它共同认领的目标行（keys 命中）。
        pairs.values().any(|control| control == action_id) || pairs.contains_key(action_id)
    }

    pub(crate) fn outbox_runtime(&self) -> &super::outbox::OutboxRuntime {
        &self.inner.outbox
    }

    /// 本代监听/写就绪的**单终验锁**。
    ///
    /// 所有撤销入口（监听 revoke/clear、desired=false、outbox ready 清零）与新动作
    /// 首次路由/动作持久化必须在这一把锁内完成判定与提交；持锁期间不得 await、
    /// 发网络请求、触回调或再取其他锁。动作路径的锁序固定为「DB/事务 → 本锁 → 提交」。
    pub(crate) fn ownership_gate(&self) -> std::sync::MutexGuard<'_, OwnershipState> {
        self.inner
            .ownership
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 与动作账本共用的设备存储（任务 5/7 取用；投影层不读它）。
    pub fn store(&self) -> &DeviceStore {
        &self.inner.store
    }

    /// 落账边界专用：取共享投影锁，让「终验 + 写账本」处于同一提交边界。
    ///
    /// 换代路径（`pause`/`detach`）推进 `epoch` 前必须先拿同一把锁，因此持锁做完
    /// 终验与写入，换代就不可能被夹在中间。调用方**不得**在持锁期间 await 或发
    /// 网络请求——本访问器只用于纯内存校验 + 本地账本写入。
    /// 仅 Windows 动作结算出口（`opencode_native::actions` 的 `windows_action_exit`）使用。
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn inner_state_lock_for_settlement(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner.state_lock()
    }

    /// I2（2026-11-18）：五段计时行**异步落账**——回执等待路径零计时写库。
    ///
    /// 形态论证（brief 三选一，取最小改动）：`tokio::spawn` 每链一任务，行数据
    /// 所有权移交（row 已 owned、store 是 `Arc` 克隆/单位变体），零新组件零通道；
    /// 「回执返回后落账」需改 HTTP 层面回调面（侵入大），「有界 channel 刷写」需
    /// 常驻 writer 任务与背压语义（新增面大）。丢失窗口 = spawn 到落库之间（进程
    /// 崩溃等）——`finish` 的结构化日志行恒同步输出兜底（既有语义）。计时绝不参与
    /// 判定：落库失败只记日志（与本实现前一致）。生产动作链恒在 tokio 运行时内
    /// 调用 `finish`；无运行时上下文（防御面）退回同步落账。
    pub(crate) fn persist_action_timing_row(
        &self,
        row: crate::database::dao::opencode_action_timings::ActionTimingRow,
    ) {
        let store = self.store().clone();
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                #[cfg(any(test, feature = "opencode-coordinator-tests"))]
                let hold = self.timing_persist_test_hold();
                #[cfg(not(any(test, feature = "opencode-coordinator-tests")))]
                let hold: Option<std::sync::Arc<super::budget::TimingPersistHold>> = None;
                handle.spawn(async move {
                    super::budget::pass_timing_persist_hold(hold).await;
                    if let Err(error) = store.with(|conn| {
                        crate::database::dao::opencode_action_timings::record_conn(conn, &row)
                    }) {
                        log::warn!("OC_ACTION_TIMING persist failed: {error}");
                    }
                });
            }
            // 防御面：无 tokio 运行时（生产动作链不会走到）⇒ 退回同步落账。
            Err(_) => {
                if let Err(error) = store.with(|conn| {
                    crate::database::dao::opencode_action_timings::record_conn(conn, &row)
                }) {
                    log::warn!("OC_ACTION_TIMING persist failed: {error}");
                }
            }
        }
    }

    /// 动作账本（**每进程一个实例**）：首次取用时构造，构造即崩溃恢复点
    /// （上一次进程遗留的 `dispatching` → `unconfirmed`，绝不重发）。
    ///
    /// 任务 5 的裁决：构造要写库（恢复在飞动作），所以它**不在** `new`/`with_sources`
    /// 里做——那两个构造仍是零 IO 的惰性容器；第一次派发/查询/核对时才建账本。
    pub(crate) fn action_store(&self) -> &Arc<NativeActionStore> {
        self.inner
            .actions
            .get_or_init(|| Arc::new(NativeActionStore::new(self.inner.store.clone())))
    }

    /// 当前代际的源（派发/核对路径用）：与投影同一条 HTTP 通道（`NativeClient`）。
    /// 会话感知：显式连接形态按目标会话的 argv 证据发现（登记缺失时）。
    pub(crate) async fn current_source_for(
        &self,
        session_id: &str,
    ) -> Result<Arc<Source>, NativeError> {
        self.inner.ensure_live()?;
        self.inner.source_for_session(session_id).await
    }

    /// 使用原客户端重读两个 pending 类别，不刷新会话投影，也不重新发现服务。
    pub(crate) async fn reread_dispatch_pending(
        &self,
        snapshot: &DispatchSnapshot,
    ) -> Result<(), NativeError> {
        self.inner.ensure_epoch(snapshot.read_epoch)?;
        #[cfg(any(windows, target_os = "macos"))]
        if snapshot.source_client.verified_peer().is_some() {
            return self.windows_reread_dispatch_pending(snapshot).await;
        }
        let stale = || {
            NativeError::new(
                codes::OC_BINDING_STALE,
                "the original pending source changed",
            )
        };
        let source = self.snapshot_source(snapshot).ok_or_else(stale)?;
        if !capability_allowed(&source.capabilities, NativeOperationId::ReadPending) {
            return Err(NativeError::new(
                codes::OC_CONTRACT_MISSING,
                "pending native state was not read",
            ));
        }
        let result = reread_pending_lists(snapshot, &source, None).await;
        self.inner.ensure_epoch(snapshot.read_epoch)?;
        self.snapshot_source(snapshot).ok_or_else(stale)?;
        result
    }

    /// 只读核对使用捕获来源；不重新发现或切换其他服务。
    pub(crate) fn snapshot_source(&self, snapshot: &DispatchSnapshot) -> Option<Arc<Source>> {
        let state = self.inner.state_lock();
        state
            .source
            .as_ref()
            .filter(|source| {
                source.descriptor.runtime == snapshot.target.runtime
                    && Arc::ptr_eq(&source.client, &snapshot.source_client)
                    && !source.client.is_invalidated()
            })
            .cloned()
    }

    // 仅非 Windows 动作测试使用这个验证前屏障。
    #[cfg(all(test, not(windows)))]
    pub(crate) fn set_verify_before_store_hook(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        *self.inner.verify_before_store_test_hook.lock().unwrap() = Some(hook);
    }

    #[cfg(test)]
    pub(crate) fn run_verify_before_store_hook(&self) {
        let hook = self
            .inner
            .verify_before_store_test_hook
            .lock()
            .unwrap()
            .clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    /// Task 3 夹具同步点：Windows 动作 GET/verify 判定结论后、落账前的交付点。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub fn set_windows_action_before_settle_hook(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        *self
            .inner
            .windows_action_before_settle_test_hook
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(hook);
    }

    // 实际调用方 actions.rs 的 windows_send_action_result 为 #[cfg(windows)]，且调用点 cfg(any(test, feature))，
    // 按实际引用收紧到 all(windows, any(test, feature))：非 Windows lib 不再编译此死方法。
    #[cfg(all(
        any(windows, target_os = "macos"),
        any(test, feature = "opencode-coordinator-tests")
    ))]
    pub(crate) fn run_windows_action_before_settle_hook(&self) {
        let hook = self
            .inner
            .windows_action_before_settle_test_hook
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    /// 仅测试：当前共享槽里所有已安装来源的连接（供夹具在结算边界标记失效）。
    #[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
    pub fn windows_source_clients_for_tests(
        &self,
    ) -> Vec<Arc<crate::services::opencode_native::NativeClient>> {
        self.inner.windows_source_clients_for_tests()
    }

    pub(crate) fn observation_epoch(&self) -> u64 {
        self.inner.epoch()
    }

    /// 调用方持有 DeviceStore 时使用；source 校验与同步落账保持同一状态临界区。
    pub(crate) fn snapshot_process_current(&self, snapshot: &DispatchSnapshot) -> bool {
        (self.inner.process_fact)(snapshot.target.runtime.pid)
            == Some(snapshot.target.runtime.started_at_ms)
    }

    pub(crate) fn with_current_snapshot<T>(
        &self,
        snapshot: &DispatchSnapshot,
        epoch: u64,
        f: impl FnOnce() -> T,
    ) -> Option<T> {
        let state = self.inner.state_lock();
        if self.inner.epoch() != epoch
            || !state.source.as_ref().is_some_and(|source| {
                source.descriptor.runtime == snapshot.target.runtime
                    && Arc::ptr_eq(&source.client, &snapshot.source_client)
                    && !source.client.is_invalidated()
            })
        {
            return None;
        }
        Some(f())
    }

    /// 派发期的当前投影（一次只读重建，不发布修订）。
    ///
    /// 与 [`NativeHub::view`] 的差别：不发布 watch 修订、不拉起事件上游；只把「当前绑定 +
    /// 能力 + pending + inbox + 带 id 的消息记录」交给派发路径做最终复核。
    pub(crate) async fn dispatch_snapshot(
        &self,
        session: &Session,
    ) -> Result<DispatchSnapshot, NativeError> {
        self.dispatch_snapshot_pinned(session, None).await
    }

    pub(crate) async fn dispatch_snapshot_pinned(
        &self,
        session: &Session,
        expected: Option<&NativeTarget>,
    ) -> Result<DispatchSnapshot, NativeError> {
        self.inner.ensure_live()?;
        let raw = self.inner.refresh_raw_pinned(session, expected).await?;
        Ok(DispatchSnapshot {
            #[cfg(target_os = "macos")]
            initial_mode: None,
            #[cfg(any(windows, target_os = "macos"))]
            shared_session: false,
            #[cfg(target_os = "macos")]
            window_scope_revision: None,
            native_directory: raw.native_directory,
            native_project_id: raw.native_project_id,
            #[cfg(target_os = "macos")]
            creation: raw.creation,
            source_client: raw.source_client,
            read_epoch: self.inner.epoch(),
            target: raw.target,
            capabilities: raw.capabilities,
            contract_attachments: raw.contract_attachments,
            contract_steer: raw.contract_steer,
            contract_sha256: raw.contract_sha256,
            binding_token: raw.binding_token,
            retract: raw.retract,
            ambiguous_first_ids: raw.ambiguous_first_ids,
            records: raw.records,
            complete: raw.complete,
            pending: raw.pending,
            permissions_trusted: raw.permissions_trusted,
            forms_unavailable: raw.forms_unavailable.clone(),
            permissions_unavailable: raw.permissions_unavailable.clone(),
            messages_unavailable: raw.messages_unavailable.clone(),
            inbox_unavailable: raw.inbox_unavailable.clone(),
            agents_unavailable: raw.agents_unavailable.clone(),
            inbox: raw.inbox,
        })
    }

    /// 校验客户端保存的绑定是否仍指向同一固定目标；令牌只用于识别，不替代设备认证。
    pub(crate) fn binding_matches(&self, target: &NativeTarget, token: &str) -> bool {
        !token.is_empty() && self.inner.binding_token(target) == token
    }

    /// 未认领的只读视图也可凭本进程刚发布的快照保持同一目标。
    pub(crate) fn cached_target_for_binding(
        &self,
        session_id: &str,
        token: &str,
    ) -> Option<NativeTarget> {
        // Windows 的视图发布在按窗口分槽的来源表里，不走单槽 `state.sessions`。
        #[cfg(any(windows, target_os = "macos"))]
        if let Some((_, target)) = self.cached_windows_context_for_binding(session_id, token) {
            return Some(target);
        }
        let state = self.inner.state_lock();
        let target = state.sessions.get(session_id)?.selected_target.as_ref()?;
        self.binding_matches(target, token).then(|| target.clone())
    }

    /// 一次状态锁内恢复同一已选目标及其会话上下文，不从新扫描卡补目录。
    pub(crate) fn cached_context_for_binding(
        &self,
        session_id: &str,
        token: &str,
    ) -> Option<(Session, NativeTarget)> {
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(context) = self.cached_windows_context_for_binding(session_id, token) {
            return Some(context);
        }
        let state = self.inner.state_lock();
        let entry = state.sessions.get(session_id)?;
        let target = entry.selected_target.as_ref()?;
        if !self.binding_matches(target, token) {
            return None;
        }
        Some((entry.selected_session.as_ref()?.clone(), target.clone()))
    }

    /// 只读订阅也必须绑定原目标；发现换代不得安装或订阅新服务。
    #[cfg(not(windows))]
    pub(crate) async fn validate_pinned_subscription(
        &self,
        session: &Session,
        expected: &NativeTarget,
        require_active: bool,
    ) -> Result<(), NativeError> {
        let snapshot = self
            .dispatch_snapshot_pinned(session, Some(expected))
            .await?;
        let _ = self
            .inner
            .view_ownership_for(&snapshot.target, true)
            .await?;
        if !self.pinned_subscription_current(expected, require_active) {
            return Err(NativeError::new(
                codes::OC_BINDING_STALE,
                "the fixed native route changed",
            ));
        }
        Ok(())
    }

    /// 供事件流每次发出修订前检查，路由或 source 变化即结束旧订阅。
    #[cfg(not(windows))]
    pub(crate) fn pinned_subscription_current(
        &self,
        expected: &NativeTarget,
        require_active: bool,
    ) -> bool {
        self.inner.store.with(|conn| {
            let state = self.inner.state_lock();
            let route_ok = match crate::database::dao::opencode_actions::route_conn(
                conn,
                &expected.session_id,
            ) {
                Ok(Some(route)) => {
                    route.route_state == crate::database::dao::opencode_actions::ROUTE_ACTIVE
                        && route.same_runtime(expected)
                }
                Ok(None) if !require_active => state
                    .sessions
                    .get(&expected.session_id)
                    .and_then(|entry| entry.selected_target.as_ref())
                    .is_some_and(|target| target == expected),
                _ => false,
            };
            route_ok
                && state
                    .source
                    .as_ref()
                    .is_some_and(|source| source.descriptor.runtime == expected.runtime)
        })
    }

    /// 在 watch 已登记并启动 pump 后固定连接实例；不能仅用服务 PID 代表连接。
    #[cfg(not(windows))]
    pub(crate) fn capture_subscription_pin(
        &self,
        expected: &NativeTarget,
        require_active: bool,
    ) -> Option<Arc<NativeSubscriptionPin>> {
        if !self.pinned_subscription_current(expected, require_active) {
            return None;
        }
        let state = self.inner.state_lock();
        let source = state.source.as_ref()?;
        let pump = state.pump.as_ref()?;
        if source.descriptor.runtime != expected.runtime
            || source.client.is_invalidated()
            || pump.generation != expected.runtime
            || *pump.cancel.borrow()
        {
            return None;
        }
        Some(Arc::new(NativeSubscriptionPin {
            target: expected.clone(),
            require_active,
            client: Arc::clone(&source.client),
            pump: Arc::clone(&pump.cancel),
        }))
    }

    /// 同时确认固定目标、连接和上游实例仍有效；任一失效就结束下游流。
    #[cfg(not(windows))]
    pub(crate) fn subscription_pin_current(&self, pin: &NativeSubscriptionPin) -> bool {
        self.inner.store.with(|conn| {
            let state = self.inner.state_lock();
            let route_ok = match crate::database::dao::opencode_actions::route_conn(
                conn,
                &pin.target.session_id,
            ) {
                Ok(Some(route)) => {
                    route.route_state == crate::database::dao::opencode_actions::ROUTE_ACTIVE
                        && route.same_runtime(&pin.target)
                }
                Ok(None) if !pin.require_active => state
                    .sessions
                    .get(&pin.target.session_id)
                    .and_then(|entry| entry.selected_target.as_ref())
                    .is_some_and(|target| *target == pin.target),
                _ => false,
            };
            route_ok
                && state.source.as_ref().is_some_and(|source| {
                    source.descriptor.runtime == pin.target.runtime
                        && Arc::ptr_eq(&source.client, &pin.client)
                        && !source.client.is_invalidated()
                })
                && state.pump.as_ref().is_some_and(|pump| {
                    pump.generation == pin.target.runtime
                        && Arc::ptr_eq(&pump.cancel, &pin.pump)
                        && !*pump.cancel.borrow()
                })
        })
    }

    /// **原生表单结果**（R5b）：按原 `session + formId` 只读回读官方状态/答案。
    ///
    /// 纪律：
    /// * 先用 [`NativeHub::dispatch_snapshot`] 走一次与派发同源的绑定/代际/目录核对，
    ///   拿到的 `target` 才用于 detail 读——服务未登记/代际不符/会话目录不匹配 ⇒ 整体
    ///   失败，不猜目标；
    /// * detail 端点带权威 `state.status` / `state.answer`（列表读没有），且其 `spec.id`
    ///   必须与请求的 `form_id` 逐字相等（服务回错表单 ⇒ 失败，不串结果）；
    /// * **只读**：不读写动作账本、不写路由归属、不发布修订；未知/读不到都是错误，
    ///   由路由层统一映射为 404（不泄露表单是否存在）。
    ///
    /// 这条路径**不依赖** `metadata.tool`：没有 tool 关联的表单同样可回读（R5b 的目的）。
    pub async fn form_result(
        &self,
        session: &Session,
        form_id: &str,
    ) -> Result<NativeFormResult, NativeError> {
        self.form_result_pinned(session, form_id, None).await
    }

    pub(crate) async fn form_result_pinned(
        &self,
        session: &Session,
        form_id: &str,
        expected: Option<&NativeTarget>,
    ) -> Result<NativeFormResult, NativeError> {
        self.inner.ensure_live()?;
        let form_id = form_id.trim();
        if form_id.is_empty() {
            return Err(NativeError::new(codes::OC_PATH_INVALID, "form id is empty"));
        }
        // 监听代际：detail 是长读，等待期间可能发生远程 pause/重开；返回后必须
        // 再验 epoch，不能凭“请求前 source 相同”把旧监听/旧答案当当前结果。
        let epoch = self.inner.epoch();
        let snapshot = self.dispatch_snapshot_pinned(session, expected).await?;
        let source = self.snapshot_source(&snapshot).ok_or_else(|| {
            NativeError::new(
                codes::OC_RESPONSE_INVALID,
                "native source changed during form result read",
            )
        })?;
        let detail = read_form_detail(&source.client, &snapshot.target, form_id).await?;
        // 终验（长读后）：用捕获的同一 client 重读 `/api/info` 核对服务身份——
        // 同端点换接收方时 client 指针/PID 事实都可能仍成立，只有端点自报能分辨。
        reverify_write_channel_identity(&source).await?;
        if !self.snapshot_process_current(&snapshot)
            || self
                .with_current_snapshot(&snapshot, epoch, || ())
                .is_none()
        {
            return Err(NativeError::new(
                codes::OC_RESPONSE_INVALID,
                "native source changed while reading form result",
            ));
        }
        // 服务回错表单（id 不一致）不能把它的答案挂到请求的 formId 上。
        if detail.spec.id != form_id {
            return Err(NativeError::new(
                codes::OC_FORM_INVALID,
                "form detail does not match the requested id",
            ));
        }
        #[cfg(windows)]
        let detail_session_id = &detail.session_id;
        #[cfg(not(windows))]
        let detail_session_id = &snapshot.target.session_id;
        Ok(form_result_from(
            detail_session_id,
            form_id,
            &detail.spec,
            detail.status.as_deref(),
            detail.answer.as_ref(),
            detail
                .tool_link
                .as_ref()
                .map(|(message_id, call_id)| (message_id.as_str(), call_id.as_str())),
        ))
    }

    /// 权威只读视图：一次成功调用 = 一次重建，返回的 `revision` 与 watch 发布值一致。
    pub async fn view(&self, session: &Session) -> Result<PublicNativeView, NativeError> {
        #[cfg(windows)]
        if self.inner.binding_gate.is_some() {
            return self.windows_readonly_view(session, None, None, None).await;
        }
        self.inner.ensure_live()?;
        // 本次投影所属的监听代际：pause/shutdown 之后 commit 必须拒绝这份旧结果
        //（F2：旧监听在途 view 不得发布到新监听）。
        let epoch = self.inner.epoch();
        // RAII：panic 也必须归还在飞计数，否则释放逻辑会永远认为「还有投影在跑」。
        let _in_flight = ViewGuard::new(&self.inner.views);
        let snapshot = self.inner.refresh(session).await?;
        // R2：绑定状态由服务身份核验给出（多 service 保守闸 / 代际漂移 ⇒ true）。
        let verified =
            view_ownership_status(self.inner.verify_service_identity(&snapshot.target).await)?;
        let view = self.inner.commit(snapshot, epoch, false, !verified)?;
        self.inner.ensure_pump();
        Ok(view)
    }

    /// 只读 agent 视图：当前会话 agent + 当前项目可切换的 primary agent 列表。
    ///
    /// 目标校验与 view 同源：先走 `refresh_raw`（服务/会话/目录），再确认读用的
    /// source 与投影同代际；会话 agent 读不到时返回 `None`，不把默认值猜成事实。
    pub async fn agent_view(&self, session: &Session) -> Result<NativeAgentView, NativeError> {
        self.agent_view_pinned(session, None).await
    }

    pub(crate) async fn agent_view_pinned(
        &self,
        session: &Session,
        expected: Option<&NativeTarget>,
    ) -> Result<NativeAgentView, NativeError> {
        self.inner.ensure_live()?;
        let epoch = self.inner.epoch();
        let raw = self.inner.refresh_raw_pinned(session, expected).await?;
        if !raw
            .capabilities
            .get(&NativeOperationId::ReadAgents)
            .is_some_and(|capability| capability.allowed)
        {
            return Err(NativeError::new(
                codes::OC_CONTRACT_MISSING,
                "agent read contract is unavailable",
            ));
        }
        let source = {
            let state = self.inner.state_lock();
            state
                .source
                .as_ref()
                .filter(|source| {
                    self.inner.epoch() == epoch
                        && source.descriptor.runtime == raw.target.runtime
                        && Arc::ptr_eq(&source.client, &raw.source_client)
                        && !source.client.is_invalidated()
                })
                .cloned()
        }
        .ok_or_else(|| NativeError::new(codes::OC_BINDING_STALE, "agent view source changed"))?;
        let session_path = format!("/api/session/{}", raw.target.session_id);
        let value = source.client.read_json(&session_path, &[]).await?;
        let root = value.get("data").unwrap_or(&value);
        if root.get("id").and_then(Value::as_str) != Some(raw.target.session_id.as_str()) {
            return Err(NativeError::new(
                codes::OC_SESSION_MISMATCH,
                "agent view session mismatch",
            ));
        }
        let directory = root
            .pointer("/location/directory")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                NativeError::new(
                    codes::OC_DIRECTORY_UNRESOLVED,
                    "session response has no directory",
                )
            })?;
        if !Path::new(directory).is_absolute() {
            return Err(NativeError::new(
                codes::OC_DIRECTORY_UNRESOLVED,
                "session directory is not absolute",
            ));
        }
        let canonical = std::fs::canonicalize(directory).map_err(|_| {
            NativeError::new(
                codes::OC_DIRECTORY_UNRESOLVED,
                "session directory unresolved",
            )
        })?;
        let expected = std::fs::canonicalize(&raw.target.directory).map_err(|_| {
            NativeError::new(
                codes::OC_DIRECTORY_UNRESOLVED,
                "target directory unresolved",
            )
        })?;
        if canonical != expected {
            return Err(NativeError::new(
                codes::OC_DIRECTORY_MISMATCH,
                "agent view session directory mismatch",
            ));
        }
        let current = checked_session_agent(root, &source.client, &source.contract_sha256).await?;
        let model = session_model_from(&value);
        let query = [(
            SCOPE_QUERY_KEY.to_string(),
            raw.target.directory.to_string_lossy().into_owned(),
        )];
        let list = source.client.read_json("/api/agent", &query).await?;
        let list_directory = list
            .pointer("/location/directory")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                NativeError::new(
                    codes::OC_DIRECTORY_UNRESOLVED,
                    "agent list directory unavailable",
                )
            })?;
        if !Path::new(list_directory).is_absolute() {
            return Err(NativeError::new(
                codes::OC_DIRECTORY_UNRESOLVED,
                "agent list directory is not absolute",
            ));
        }
        let list_directory = std::fs::canonicalize(list_directory).map_err(|_| {
            NativeError::new(
                codes::OC_DIRECTORY_UNRESOLVED,
                "agent list directory unresolved",
            )
        })?;
        if list_directory != expected {
            return Err(NativeError::new(
                codes::OC_DIRECTORY_MISMATCH,
                "agent list directory mismatch",
            ));
        }
        let options = primary_agents(&list, directory)?;
        // 展示名解析也是**额外一次读**：必须发生在身份终验**之前**，否则目录读回后服务
        // 换代，这份展示名就不再被任何终验覆盖（挂在旧代际上的展示信息）。
        let model_name = match model.as_ref() {
            Some(reference) => model_display_name(&source.client, reference).await,
            None => None,
        };
        // 终验（长读后）：用捕获的同一 client 重读 `/api/info` 核对服务身份——
        // 同端点换接收方时 client 指针/PID 事实都可能仍成立，只有端点自报能分辨。
        reverify_write_channel_identity(&source).await?;
        if (self.inner.process_fact)(raw.target.runtime.pid)
            != Some(raw.target.runtime.started_at_ms)
        {
            return Err(NativeError::new(
                codes::OC_BINDING_STALE,
                "agent view process changed",
            ));
        }
        let valid = {
            let state = self.inner.state_lock();
            self.inner.epoch() == epoch
                && state.source.as_ref().is_some_and(|source| {
                    source.descriptor.runtime == raw.target.runtime
                        && Arc::ptr_eq(&source.client, &raw.source_client)
                        && !source.client.is_invalidated()
                })
        };
        if !valid {
            return Err(NativeError::new(
                codes::OC_BINDING_STALE,
                "agent view source changed",
            ));
        }
        Ok(NativeAgentView {
            unspecified: current.is_none(),
            current,
            options,
            model,
            model_name,
        })
    }

    /// 原生新建首次认领。只认领已创建、已确认的目标与精确窗口，不替换既有绑定。
    pub(crate) async fn claim_created_route(
        &self,
        device: &str,
        request: &str,
        target: &NativeTarget,
        window: &super::binding_gate::LockedWindow,
    ) -> Result<String, NativeError> {
        use crate::database::dao::{
            opencode_actions as dao, opencode_creates, opencode_pinned_windows,
        };
        let store_error = |err: rusqlite::Error| {
            log::warn!("opencode created route: {err}");
            NativeError::new(
                super::actions::action_codes::STORE_FAILED,
                "native route unavailable",
            )
        };
        let stale = || {
            NativeError::new(
                codes::OC_BINDING_STALE,
                "the original created window has changed",
            )
        };
        self.inner.ensure_live()?;
        let epoch = self.inner.epoch();
        let _route_permit = self.legacy_lock(&target.session_id).write_owned().await;
        self.verify_target_preconditions(target).await?;
        self.inner.ensure_epoch(epoch)?;
        if self.is_probe_target(&target.session_id)
            || (self.inner.gate_tui_fact)(window.pid) != Some(window.started_at_ms)
        {
            return Err(stale());
        }
        self.inner.store.with(|conn| {
            let tx = conn.unchecked_transaction().map_err(store_error)?;
            if !opencode_creates::get(&tx, device, request)
                .map_err(store_error)?
                .is_some_and(|record| record.matches_bound_window(target, window))
            {
                return Err(stale());
            }
            let route = dao::route_conn(&tx, &target.session_id).map_err(store_error)?;
            if route.as_ref().is_some_and(|current| {
                current.route_state != dao::ROUTE_ACTIVE || !current.same_runtime(target)
            }) {
                return Err(stale());
            }
            opencode_pinned_windows::ensure_table_conn(&tx).map_err(store_error)?;
            let pin = HubInner::pinned_row_for(target, window);
            if let Some(existing) =
                opencode_pinned_windows::pinned_window_conn(&tx, &target.session_id)
                    .map_err(store_error)?
            {
                if existing != pin {
                    return Err(stale());
                }
            }
            if !dao::claim_route_and_pin_in_transaction(
                &tx,
                target,
                true,
                chrono::Utc::now().timestamp_millis(),
                false,
                Some(&route),
                Some(&pin),
            )
            .map_err(store_error)?
            {
                return Err(NativeError::new(
                    codes::OC_ROUTE_NOT_OWNED,
                    "native route has pending work",
                ));
            }
            tx.commit().map_err(store_error)
        })?;
        self.inner.record_pinned_window_in_registry(target, window);
        Ok(self.binding_token_for(target))
    }

    /// 候选路由入口（任务 8 路由层专用）：一次完整只读投影 + 按需原子认领原生归属。
    ///
    /// 次序刻意（勿重排）：
    /// 1. **投影**（HTTP 只读）：给出绑定 target、逐操作能力与视图内容——认领要用的
    ///    `NativeTarget` 只能来自这次成功投影（服务未登记/代际不符/目录不匹配 ⇒ 整体
    ///    失败，零认领）；
    /// 2. **认领**（`claim=true` 且服务身份核验通过时）：[`NativeHub::select_native_route`]
    ///    持同会话 write permit（等所有在飞旧写结束后）在同一事务内复核旧 pending /
    ///    未决 native 动作并原子登记 `active`；`claim=false`（验证开关关闭）或**服务
    ///    身份未证**（R2 门）时只读不认领——撤回新原生写权限，既有归属原样报告；
    /// 3. **发布修订**（commit + ensure_pump）：与 [`NativeHub::view`] 同一收尾。
    pub async fn view_and_claim(
        &self,
        session: &Session,
        claim: bool,
    ) -> Result<(PublicNativeView, RouteClaim), NativeError> {
        self.view_and_claim_pinned(session, claim, None).await
    }

    pub(crate) async fn view_and_claim_pinned(
        &self,
        session: &Session,
        claim: bool,
        expected: Option<&NativeTarget>,
    ) -> Result<(PublicNativeView, RouteClaim), NativeError> {
        self.view_and_claim_bound(session, claim, expected, expected.is_some())
            .await
    }

    pub(crate) async fn view_and_claim_bound(
        &self,
        session: &Session,
        claim: bool,
        expected: Option<&NativeTarget>,
        require_active: bool,
    ) -> Result<(PublicNativeView, RouteClaim), NativeError> {
        self.inner.ensure_live()?;
        let epoch = self.inner.epoch();
        // bound + worker ready 必须在任何路由持久变化之前判定；只读视图不受影响。
        #[cfg(windows)]
        if claim && self.windows_bound_ready().is_none() {
            return Err(super::attribution_evidence::unproven_error());
        }
        let _in_flight = ViewGuard::new(&self.inner.views);
        let route_before = self.inner.store.with(|conn| {
            crate::database::dao::opencode_actions::route_conn(conn, &session.id).map_err(|_| {
                NativeError::new(
                    super::actions::action_codes::STORE_FAILED,
                    "native route unavailable",
                )
            })
        })?;
        if let Some(expected) = expected {
            let valid = match route_before.as_ref() {
                Some(route) => {
                    route.route_state == crate::database::dao::opencode_actions::ROUTE_ACTIVE
                        && route.same_runtime(expected)
                }
                None => !require_active,
            };
            if !valid {
                return Err(NativeError::new(
                    codes::OC_BINDING_STALE,
                    "the fixed native route changed",
                ));
            }
        }
        let snapshot = self.inner.refresh_pinned(session, expected).await?;
        // 旧监听的只读结果连「认领路由」也不得写：先验代际再进入 DB 事务。
        self.inner.ensure_epoch(epoch)?;
        // 固定目标可在原服务仍可核验时只读；写权仍由独立归属门决定。
        let verified = self
            .inner
            .view_ownership_for(&snapshot.target, expected.is_some())
            .await?;
        // F12 项 1：认领走写权链时捕获回声验证通过的窗口身份（门装配的生产路径此值
        // 为 None——view 认领零远端写；测试逃逸形态有 echo 时优先用它提交绑定）。
        // 结构性护栏：只要装配了 binding_gate，GET/view/claim 路径绝不发起 echo 挑战或建探针。
        let mut verified_window = None;
        if claim && verified && self.inner.binding_gate.is_none() {
            verified_window = self
                .verify_target_identity_capturing(&snapshot.target)
                .await?;
        }
        // 路由改变与视图发布互斥；不能让等待期间的旧投影覆盖新路由。
        let _route_permit = self
            .legacy_lock(&snapshot.target.session_id)
            .write_owned()
            .await;
        self.inner.ensure_epoch(epoch)?;
        // 等锁期间外部服务可能换代，而内存 source 与路由都尚未变化。
        // H03（复审 N1/N2）：读取/认领路径**零远端写副作用**——GET /opencode/view
        // 不做 echo 挑战（上一轮的「认领同链收口」收回；echo 写权证明只在写操作与
        // 显式操作边界完成）。门装配后：
        //   * 认领依据回到「一次成功投影」（R4 既有契约：打开原生视图即选择原生
        //     路由）；归属证明逐次由写权链（execute 预留前 + dispatch 派发权前，
        //     含 ACK 后终验）承担——写不可用只由逐次门拒绝如实呈现；
        //   * 展示态与逐次写权分离：active/新认领路由不再因旧的无条件拒绝发布
        //     bindingRequired（N1：第二次 GET / 泵更新不得把健康路由重新宣告不可写）；
        //   * 探针目标是受保护对象：本地检查即拒绝认领（零远端 IO，I4）。
        let legacy_verified = self
            .inner
            .view_ownership_for(&snapshot.target, expected.is_some())
            .await?;
        self.inner.ensure_epoch(epoch)?;
        if self.inner.binding_gate.is_some() {
            let lookup = self.inner.locked_window_for_write(&snapshot.target);
            let locked = lookup(&snapshot.target.session_id);
            self.inner
                .reject_reloaded_window(&snapshot.target, locked.as_ref())?;
        }
        let (verified, declined_override) = match self.inner.binding_gate.as_ref() {
            Some(gate) => {
                let probe_target = gate.is_probe_session(&snapshot.target.session_id);
                (
                    !probe_target,
                    probe_target.then(|| {
                        super::binding_gate::reason_static(codes::OC_GATE_PROBE_TARGET)
                            .unwrap_or(codes::OC_GATE_PROBE_TARGET)
                    }),
                )
            }
            None => (legacy_verified, None),
        };
        #[cfg(test)]
        {
            let hold = self.inner.before_claim_test_hold.lock().unwrap().clone();
            if let Some(hold) = hold {
                hold.pass().await;
            }
        }
        // 所有可阻塞的进程扫描和动作账本初始化都在双锁外完成。
        let desktop_bound =
            desktop_client_bound(&snapshot.target.session_id, &snapshot.service_url);
        let _ = self.action_store();
        let snapshot = Arc::new(snapshot);
        let (view, route_claim, _claimed_now, committed_window) =
            self.inner.store.with(|conn| {
                // 锁顺序固定：legacy write → DeviceStore → source 状态。
                let mut state = self.inner.state_lock();
                self.inner.ensure_live()?;
                self.inner.ensure_epoch(epoch)?;
                if !state.source.as_ref().is_some_and(|source| {
                    source.descriptor.runtime == snapshot.target.runtime
                        && Arc::ptr_eq(&source.client, &snapshot.source_client)
                        && !source.client.is_invalidated()
                }) {
                    return Err(NativeError::new(
                        codes::OC_GENERATION_MISMATCH,
                        "native source changed during projection",
                    ));
                }
                let current = crate::database::dao::opencode_actions::route_conn(conn, &session.id)
                    .map_err(|_| {
                        NativeError::new(
                            super::actions::action_codes::STORE_FAILED,
                            "native route unavailable",
                        )
                    })?;
                if current != route_before {
                    return Err(NativeError::new(
                        codes::OC_BINDING_STALE,
                        "native route changed during projection",
                    ));
                }
                // 恢复的固定目标只确认既有归属，不允许重新认领或换代。
                let mut committed_window = None;
                let claimed = if claim && verified && expected.is_none() {
                    // F12 项 1：路由 CAS 与窗口绑定行**同事务**提交（绑定写不进 → 路由一并
                    // 回滚）。窗口身份优先用回声验证通过的那个；无 echo 证据时回退新鲜观察
                    // 候选捕获（本地读，view 零远端写语义不变）。捕获失败不写绑定行——
                    // 旧行保留，读取侧判据兜底。同代际活跃路由的刷新（same_route）不算
                    // 选择：不写绑定、不递增版本。
                    let same_route = route_before
                        .as_ref()
                        .is_some_and(|route| route.same_runtime(&snapshot.target));
                    let window_for_pin = if !same_route {
                        verified_window.clone().or_else(|| {
                            (self.inner.gate_locked_window)(&snapshot.target.session_id)
                        })
                    } else {
                        None
                    };
                    let pinned_row = window_for_pin
                        .as_ref()
                        .map(|window| HubInner::pinned_row_for(&snapshot.target, window));
                    let claimed =
                        crate::database::dao::opencode_actions::claim_route_and_pin_checked_conn(
                            conn,
                            &snapshot.target,
                            true,
                            chrono::Utc::now().timestamp_millis(),
                            false,
                            Some(&route_before),
                            pinned_row.as_ref(),
                        )
                        .map_err(|error| match error {
                            rusqlite::Error::QueryReturnedNoRows => NativeError::new(
                                codes::OC_BINDING_STALE,
                                "native route changed during projection",
                            ),
                            _ => NativeError::new(
                                super::actions::action_codes::STORE_FAILED,
                                "native route unavailable",
                            ),
                        })?;
                    if claimed {
                        committed_window = window_for_pin;
                    }
                    claimed
                } else {
                    false
                };
                #[cfg(test)]
                {
                    let hold = self.inner.after_claim_test_hold.lock().unwrap().clone();
                    if let Some(hold) = hold {
                        tokio::task::block_in_place(|| hold.pass());
                    }
                }
                let owned = claimed
                    || current.as_ref().is_some_and(|route| {
                        route.route_state == crate::database::dao::opencode_actions::ROUTE_ACTIVE
                    });
                let declined_reason = if let Some(reason) = declined_override {
                    // 探针目标认领拒绝：原因词 = 具体门受控码（可区分，本地检查零 IO）。
                    Some(reason)
                } else if claim && !verified && self.inner.binding_gate.is_none() {
                    // 门未装配（注入构造既有用例）：保持 B1 展示语义；门装配后归属证明
                    // 逐次由写权链承担，不再因旧的无条件拒绝发布「归属未证」（N1）。
                    Some(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED)
                } else if claim && !claimed && !owned {
                    if current.as_ref().is_some_and(|route| {
                        route.route_state == crate::database::dao::opencode_actions::ROUTE_DRAINING
                    }) {
                        Some(ROUTE_DECLINED_RETURNED)
                    } else {
                        Some(ROUTE_DECLINED_LEGACY_PENDING)
                    }
                } else {
                    None
                };
                let route_version =
                    crate::database::dao::opencode_actions::route_conn(conn, &session.id)
                        .map_err(|_| {
                            NativeError::new(
                                super::actions::action_codes::STORE_FAILED,
                                "native route unavailable",
                            )
                        })?
                        .map(|route| route.route_version);
                let view = HubInner::publish_locked(
                    &mut state,
                    Arc::clone(&snapshot),
                    false,
                    !verified,
                    desktop_bound,
                );
                Ok((
                    view,
                    RouteClaim {
                        owned,
                        declined_reason,
                        route_version,
                    },
                    claimed,
                    committed_window,
                ))
            })?;
        // F12 项 1：绑定行已随路由 CAS 在同一事务落库（见上方 claim 分支）；此处只把
        // **同一**窗口身份同步进内存注册表（伴表失败已随事务回滚，注册表与账本同源）。
        // 同代际刷新（committed_window = None）不写注册表——绝不因刷新自动换窗。
        if let Some(window) = committed_window {
            self.inner
                .record_pinned_window_in_registry(&snapshot.target, &window);
        }
        self.inner.ensure_pump();
        Ok((view, route_claim))
    }

    /// **显式重新进入原生交互**（评审 R-2）：`POST /opencode/route/native` 的唯一实现。
    ///
    /// 与 [`NativeHub::view_and_claim`] 的差别只有两点：
    /// 1. 它**总是**尝试认领（用户刚点了「重新进入」，不是读请求的副作用）；
    /// 2. 它允许把 `draining` 拉回 `active`（`allow_reactivate=true`）。
    ///
    /// 其余规则完全复用：先做一次成功投影拿到 `NativeTarget`（绑定/代际/契约不符即失败、
    /// 零写），再由 `try_claim_route` 在同一事务里复核旧 `inject_queue` 未决行与未决动作。
    pub async fn reenter_native_route(
        &self,
        session: &Session,
        expected_binding: Option<&str>,
    ) -> Result<Option<String>, NativeError> {
        Ok(self
            .reenter_native_route_versioned(session, expected_binding, None, None)
            .await?
            .map(|(token, _)| token))
    }

    /// 候选预览（**只读**）：为「重新选择当前目标」固定用户看到的目标。
    ///
    /// 发现 → 复用同代际缓存连接或临时建连（**不安装 source**）→ `/api/info` + 会话读 →
    /// `bind_session` 三重核对 → 进程事实复核。全程零状态副作用：不作废旧连接、不清快照、
    /// 不写路由行，只发生 GET 读。签发的候选绑定令牌在 TTL 内、同设备、同监听代际才可用于
    /// `POST /opencode/route/native` 的 `candidateToken` 确认。
    pub async fn preview_candidate(
        &self,
        session: &Session,
        device_id: &str,
    ) -> Result<CandidatePreview, NativeError> {
        self.inner.preview_candidate(session, device_id).await
    }

    pub(crate) fn confirm_create_candidate(
        &self,
        session: &Session,
        device_id: &str,
        token: &str,
        service: &ServiceDescriptor,
    ) -> Result<(), NativeError> {
        let (target, preview, _) =
            self.inner
                .candidate_pin(token, device_id, &session.id, self.inner.epoch())?;
        if target.directory != Path::new(&session.project_path)
            || !same_service_descriptor(&preview, service)
        {
            return Err(NativeError::new(
                codes::OC_BINDING_STALE,
                "the previewed creation target changed",
            ));
        }
        Ok(())
    }

    /// 仅协调器测试：缩短预览 TTL，避免过期用例真实等待。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub fn set_candidate_preview_ttl_ms_for_tests(&self, ttl_ms: i64) {
        self.inner.set_candidate_preview_ttl_ms_for_tests(ttl_ms);
    }

    /// 仅测试缝：模拟 Tuvis 进程重启对 N1 窗口绑定注册表的清空（内存态丢失；
    /// 持久化绑定身份不受影响）。生产重启是新进程，注册表天然为空，本缝只服务
    /// 「同一进程内模拟重启后绑定行为」的回归用例（M1）。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub fn clear_pinned_windows_for_restart_tests(&self) {
        self.inner.pinned_windows.lock().unwrap().clear();
    }

    /// 仅测试缝：只注入「当前新鲜 `Opened`」锁定窗口查询（不装配 echo 门）。
    ///
    /// 与 [`Self::arm_binding_gate_for_tests`] 的差别：echo-challenge 门保持未装配
    ///（verify 走 coordinator 测试逃逸），只让选择事件/提交路径能从「新鲜观察」捕获
    /// 窗口身份——服务 F12 项 1 的原子提交/回声窗口直传/派发 fail-closed 单元与
    /// 服务级回归（生产中该查询由真实门装配提供，测试逃逸形态不改变任何判据）。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub fn set_locked_window_provider_for_tests(
        &mut self,
        lookup: super::binding_gate::LockedWindowLookup,
    ) {
        let inner = Arc::get_mut(&mut self.inner).expect("test hub must not be shared");
        inner.gate_locked_window = lookup;
    }

    /// 目标绑定令牌（只读核对端点用）：与投影派生同一算法，供丢回执恢复核对。
    pub(crate) fn binding_token_for(&self, target: &NativeTarget) -> String {
        self.inner.binding_token(target)
    }

    pub(crate) async fn reenter_native_route_versioned(
        &self,
        session: &Session,
        expected_binding: Option<&str>,
        expected_version: Option<i64>,
        candidate: Option<(&str, &str)>,
    ) -> Result<Option<(String, i64)>, NativeError> {
        self.reenter_native_route_recorded(
            session,
            expected_binding,
            expected_version,
            candidate,
            None,
        )
        .await
    }

    pub(crate) async fn reenter_native_route_recorded(
        &self,
        session: &Session,
        expected_binding: Option<&str>,
        expected_version: Option<i64>,
        candidate: Option<(&str, &str)>,
        request: Option<(&str, &str)>,
    ) -> Result<Option<(String, i64)>, NativeError> {
        self.inner.ensure_live()?;
        let epoch = self.inner.epoch();
        if !super::policy::remote_enabled(self.store()) {
            return Err(super::policy::remote_disabled());
        }
        let write_epoch = self
            .outbox_runtime()
            .epoch
            .load(std::sync::atomic::Ordering::SeqCst);
        let request_id = request.map(|(_, id)| id).unwrap_or("legacy");
        let started = std::time::Instant::now();
        let route_before = self
            .inner
            .store
            .with(|conn| crate::database::dao::opencode_actions::route_conn(conn, &session.id))
            .map_err(|_| {
                NativeError::new(
                    super::actions::action_codes::STORE_FAILED,
                    "native route unavailable",
                )
            })?;
        if let Some(route) = &route_before {
            if expected_version.is_some_and(|version| version != route.route_version) {
                return Err(NativeError::new(
                    codes::OC_BINDING_STALE,
                    "the selected native route changed",
                ));
            }
            let target = NativeTarget {
                runtime: RuntimeKey {
                    service_id: route.service_id.clone(),
                    pid: u32::try_from(route.runtime_pid).map_err(|_| {
                        NativeError::new(codes::OC_BINDING_STALE, "native route changed")
                    })?,
                    started_at_ms: route.runtime_started_at_ms,
                },
                session_id: session.id.clone(),
                directory: std::path::PathBuf::from(&route.directory),
            };
            if !expected_binding.is_some_and(|token| self.binding_matches(&target, token)) {
                // D-N5-3（候选重启 + 服务换代 → 残留 active 路由重选永久 409 死锁）：
                // binding token 派生含**本进程内随机锚**（`binding_token`），候选应用重启后
                // 旧 token 随旧 secret 消亡、永不可再生；若路由行锁定的代际已**可证明死亡**
                // （G3 三形态：事实机制明确报告无此 pid，或 pid 在场但 lstart 不匹配），
                // 旧代际不可能再有活体写者——本函数就是显式重选端点，放行后候选预览复核/
                // 身份终验/进程事实复核/路由行 CAS（`claim_route_checked_conn`
                // expected=Some(&route_before)）仍然逐闸核验，显式重选按既有语义原子换代
                // 登记新绑定（N1 捕获点）。
                // 同 pid 存活（死亡不可证明）维持拒绝，fail-closed 不变；G3 收紧同步生效：
                // 事实**读取失败**（三形态缝的 ReadFailure，含两态缝保守桥接的 None）不再
                // 冒充死亡证明——显式重选此时维持 OC_BINDING_STALE（不回退放宽）。
                let provably_dead = match (self.inner.generation_fact)(target.runtime.pid) {
                    // 机制明确报告无此 pid ⇒ 退出可证明。
                    super::actions::ProcessFactProbe::NoSuchProcess => true,
                    // pid 在场但 lstart≠账本 ⇒ PID 已复用（换代）可证明。
                    super::actions::ProcessFactProbe::Alive(started) => {
                        started != target.runtime.started_at_ms
                    }
                    // 通道不可用 ⇒ 死亡不可证明：维持拒绝（G3 收紧，fail-closed）。
                    super::actions::ProcessFactProbe::ReadFailure => false,
                };
                if !provably_dead {
                    return Err(NativeError::new(
                        codes::OC_BINDING_STALE,
                        "the selected native binding changed",
                    ));
                }
            }
        } else if let Some(token) = expected_binding {
            if expected_version.is_some()
                || self.cached_target_for_binding(&session.id, token).is_none()
            {
                return Err(NativeError::new(
                    codes::OC_BINDING_STALE,
                    "the selected native binding changed",
                ));
            }
        }
        // 预览凭据先于任何发现/写入取用：候选过期或跨设备/跨代际立即保守拒绝，零变更。
        let pin = match candidate {
            Some((token, device_id)) => {
                Some(
                    self.inner
                        .candidate_pin(token, device_id, &session.id, epoch)?,
                )
            }
            None => None,
        };
        // 发现比对必须发生在任何读取之前：登记改指别的服务时直接拒绝，绝不把
        // 新服务的连接安装进来（那会作废原连接并清快照，破坏现有只读）。
        if let Some((_, pin_descriptor, _)) = &pin {
            let descriptor_now = self.inner.discover_for_session(&session.id).await?;
            if !same_service_descriptor(&descriptor_now, pin_descriptor) {
                return Err(NativeError::new(
                    codes::OC_BINDING_STALE,
                    "the previewed native candidate changed",
                ));
            }
        }
        // 候选读取走**临时/缓存连接**：本函数在认领成功前绝不安装新 source、
        // 不作废原连接、不清快照——拒绝路径（身份未证/未决动作/读取失败）必须
        // 保留原路由目标的只读能力；换源只作为认领成功的既定效果（见下方 install）。
        let (candidate_source, installed_at_read) = {
            let descriptor = self.inner.discover_for_session(&session.id).await?;
            match self.inner.current(&descriptor.runtime) {
                Some(source) if same_service_descriptor(&source.descriptor, &descriptor) => {
                    let reused = Arc::clone(&source);
                    (reused, Some(source))
                }
                _ => {
                    let installed_now = self.inner.state_lock().source.clone();
                    let client = Arc::new(NativeClient::new(descriptor.clone())?);
                    let openapi = client.read_json(OPENAPI_PATH, &[]).await?;
                    // 能力表只承载结构性判定；写归属门在下面逐次核对，不在这里预判。
                    let op_contract =
                        super::contract::operation::evaluate_operation_contract(&openapi);
                    let source = Arc::new(Source {
                        descriptor,
                        client,
                        capabilities: op_contract.operations,
                        forms_readable: op_contract.forms_readable,
                        permissions_readable: op_contract.permissions_readable,
                        contract_attachments: op_contract.attachments,
                        contract_steer: op_contract.steer,
                        contract_sha256: super::client::contract_sha256(&openapi),
                    });
                    (source, installed_now)
                }
            }
        };
        let descriptor_at_read = candidate_source.descriptor.clone();
        // 绑定目标只能来自这次成功读取（与 view 同源：info + 会话读 + 三重核对）。
        let info = candidate_source.client.read_json(INFO_PATH, &[]).await?;
        let session_path = format!("/api/session/{}", segment(&session.id)?);
        let native = candidate_source
            .client
            .read_json(&session_path, &[])
            .await?;
        let target = bind_session(session, &descriptor_at_read, &info, &native)?;
        // M1：候选核验用「新鲜候选优先」的锁定窗口（死绑定不得锁死恢复路径；
        // 判据本体不放宽——见 `reselect_window_lookup` / `verify_write_authority_using`）。
        log::info!(
            "opencode_reselect request_id={request_id} stage=candidate_read elapsed_ms={}",
            started.elapsed().as_millis()
        );
        let phase = std::time::Instant::now();
        let previewed_window = pin.as_ref().and_then(|(_, _, window)| window.as_ref());
        if pin.is_some() && self.inner.binding_gate.is_some() && previewed_window.is_none() {
            return Err(NativeError::new(
                codes::OC_BINDING_STALE,
                "the preview did not establish a current native window",
            ));
        }
        self.verify_target_identity_for_reselect(
            &target,
            &candidate_source.client,
            previewed_window,
        )
        .await?;
        log::info!(
            "opencode_reselect request_id={request_id} stage=ownership elapsed_ms={}",
            phase.elapsed().as_millis()
        );
        let phase = std::time::Instant::now();
        let _write = self.legacy_lock(&session.id).write_owned().await;
        log::info!(
            "opencode_reselect request_id={request_id} stage=lock_wait elapsed_ms={}",
            phase.elapsed().as_millis()
        );
        let phase = std::time::Instant::now();
        self.inner.ensure_epoch(epoch)?;
        // F12 项 1：捕获本轮（锁后复核）写权链回声验证通过的锁定窗口身份——M2 同轮
        // 单一身份产物，认领事务将原样落绑定行（提交的就是验证的那个窗口）。
        let echo_window = self
            .verify_target_identity_for_reselect(
                &target,
                &candidate_source.client,
                previewed_window,
            )
            .await?;
        if (self.inner.process_fact)(target.runtime.pid) != Some(target.runtime.started_at_ms) {
            return Err(NativeError::new(
                codes::OC_GENERATION_MISMATCH,
                "native source changed during selection",
            ));
        }
        // 终验（所有异步等待结束后、认领前）：用候选的同一连接重读 `/api/info`
        // 核对服务身份——等待期间同端点换接收方时，登记/PID/指针都可能仍成立。
        reverify_write_channel_identity(&candidate_source).await?;
        let latest_descriptor = self.inner.discover_for_session(&session.id).await?;
        if !same_service_descriptor(&latest_descriptor, &descriptor_at_read) {
            return Err(NativeError::new(
                codes::OC_BINDING_STALE,
                "native registration changed during selection",
            ));
        }
        // 提交点复核：当前读取的目标必须仍是预览候选——目标全等 + 同服务连接。
        // 登记改指别的服务（B→C）、目录变化或仅同代际换连接，一律拒绝并保留原路由。
        if let Some((pin_target, pin_descriptor, _)) = &pin {
            if target != *pin_target
                || !same_service_descriptor(&descriptor_at_read, pin_descriptor)
            {
                return Err(NativeError::new(
                    codes::OC_BINDING_STALE,
                    "the previewed native candidate changed",
                ));
            }
        }
        if let Some(window) = previewed_window {
            self.inner.recheck_previewed_window(&target, window)?;
        }
        log::info!(
            "opencode_reselect request_id={request_id} stage=final_verify elapsed_ms={}",
            phase.elapsed().as_millis()
        );
        let phase = std::time::Instant::now();
        let binding_token = self.inner.binding_token(&target);
        let result = self
            .inner
            .store
            .with(|conn| {
                if !super::policy::remote_enabled_conn(self.store(), conn)
                    || self
                        .outbox_runtime()
                        .epoch
                        .load(std::sync::atomic::Ordering::SeqCst)
                        != write_epoch
                {
                    return Err(rusqlite::Error::QueryReturnedNoRows);
                }
                let state = self.inner.state_lock();
                // 认领前守卫（临时读取不安装）：代际未变，且**我开始读取时在册的 source**
                // 仍是当前在册者（指针同源）——等待期间任何换源（含同代际换连接）都拒绝。
                // 不要求在册连接未作废：401 作废但未摘除的前驱不应阻断向新目标显式切换
                //（候选连接的有效性由上面的同通道终验独立核验）。
                if self.inner.epoch() != epoch {
                    return Err(rusqlite::Error::QueryReturnedNoRows);
                }
                let installed_ok = match (&installed_at_read, state.source.as_ref()) {
                    (None, None) => true,
                    (Some(read), Some(current)) => Arc::ptr_eq(&read.client, &current.client),
                    _ => false,
                };
                if !installed_ok {
                    return Err(rusqlite::Error::QueryReturnedNoRows);
                }
                // 候选连接自身的有效性独立检查：终验成功后、等待数据库锁期间，
                // 并发读取收到 401 仍可作废同一连接（不受状态锁保护）。已作废的
                // 候选绝不认领——否则 draining→active 已提交而连接已死。
                if candidate_source.client.is_invalidated()
                    || previewed_window.is_some_and(|window| {
                        self.inner
                            .recheck_previewed_window(&target, window)
                            .is_err()
                    })
                {
                    return Err(rusqlite::Error::QueryReturnedNoRows);
                }
                // 进程事实在取得数据库锁之后复核（与 verify 的锁后复核同口径）：
                // 等待锁期间 PID 退出或复用不得认领。
                if (self.inner.process_fact)(target.runtime.pid)
                    != Some(target.runtime.started_at_ms)
                {
                    return Err(rusqlite::Error::QueryReturnedNoRows);
                }
                // F12 项 1：路由 CAS 与窗口绑定行**同事务**提交。窗口身份 = 上面回声
                // 验证通过的那个（echo_window）；门未装配（测试逃逸）时回退新鲜观察
                // 捕获。捕获失败（此刻无新鲜 Opened）不写绑定行——旧行保留，读取侧
                // 判据兜底。绑定行写不进（约束冲突/注入错误）⇒ 整个事务回滚（路由
                // CAS 一并撤销，绝不半提交）。
                let window_for_pin = echo_window
                    .clone()
                    .or_else(|| (self.inner.gate_locked_window)(&target.session_id));
                let pinned_row = window_for_pin
                    .as_ref()
                    .map(|window| HubInner::pinned_row_for(&target, window));
                let tx = conn.unchecked_transaction()?;
                if request.is_some() && window_for_pin.is_none() {
                    return Ok(None);
                }
                let claimed =
                    crate::database::dao::opencode_actions::claim_route_and_pin_for_actor_in_transaction(
                        &tx,
                        &target,
                        true,
                        chrono::Utc::now().timestamp_millis(),
                        true,
                        Some(&route_before),
                        pinned_row.as_ref(),
                        candidate.map(|(_, dev)| dev),
                    )?;
                if !claimed {
                    return Ok(None);
                }
                let version = crate::database::dao::opencode_actions::route_conn(&tx, &session.id)?
                    .map(|route| route.route_version)
                    .ok_or(rusqlite::Error::QueryReturnedNoRows)?;
                if let Some((device, request_id)) = request {
                    use crate::database::dao::opencode_reselect::{self, Committed};
                    let receipt = Committed {
                        binding_token: binding_token.clone(),
                        route_version: version,
                        window: window_for_pin
                            .clone()
                            .ok_or(rusqlite::Error::QueryReturnedNoRows)?,
                    };
                    if !opencode_reselect::finish(
                        &tx,
                        device,
                        &session.id,
                        request_id,
                        Some(&receipt),
                    )? {
                        return Err(rusqlite::Error::QueryReturnedNoRows);
                    }
                }
                tx.commit()?;
                let source_revision = state.source_revision;
                Ok::<_, rusqlite::Error>(Some((version, source_revision, window_for_pin)))
            })
            .map_err(|error| match error {
                rusqlite::Error::QueryReturnedNoRows => NativeError::new(
                    codes::OC_BINDING_STALE,
                    "native route changed during selection",
                ),
                _ => NativeError::new(
                    super::actions::action_codes::STORE_FAILED,
                    "native route unavailable",
                ),
            })?;
        log::info!(
            "opencode_reselect request_id={request_id} stage=commit elapsed_ms={}",
            phase.elapsed().as_millis()
        );
        if let Some((_, source_revision, _)) = &result {
            // 认领成功后才换源：作废旧连接/停旧 pump/清快照是路由变更的既定效果。
            // 版本 CAS：认领与换源两段临界区之间若已有别的 source 胜出（revision
            // 前进），保留胜者，不回写覆盖。代际前进（pause/shutdown）同理——路由
            // 提交已生效，读取侧随后按新路由惰性重装；不能向客户端谎报失败。
            if let Err(error) =
                self.inner
                    .install_guarded(candidate_source, epoch, Some(*source_revision), false)
            {
                log::warn!(
                    "路由认领成功但换源被跳过（source 已换代或代际前进）: {}",
                    error.code
                );
            }
            // F12 项 1：绑定行已随路由 CAS 在同一事务落库；此处把**同一**窗口身份
            // 同步进内存注册表（伴表失败已随事务回滚，注册表与账本同源）。显式重选
            // 是换窗的唯一合法途径（隐式刷新绝不换窗）；捕获失败（此刻无新鲜 Opened
            // 且无 echo 窗口）不写注册表，旧绑定按不适用回退。
            if let Some((_, _, Some(window))) = &result {
                self.inner.record_pinned_window_in_registry(&target, window);
            }
        }
        Ok(result.map(|(version, _, _)| (binding_token, version)))
    }

    /// F12 项 2 + G3 取用缝：三形态进程事实（只读）——原动作代际三态判定与
    /// patch5 死亡代际豁免的证据源（判定本体在 `actions::classify_original_generation_with`）。
    pub(crate) fn original_generation_fact(
        &self,
    ) -> &dyn Fn(u32) -> super::actions::ProcessFactProbe {
        &*self.inner.generation_fact
    }

    /// 当前服务代际（**只读**：登记文件 + 进程事实；不建连接、不发 HTTP、不写任何状态）。
    ///
    /// `None` = 服务未登记 / 进程事实不可得 —— 与发现层同一口径，**绝不猜代际**。
    /// 用途：强制交回时判定「哪些动作行已经无法再核对」（评审 Blocker 2）。
    pub(crate) fn current_runtime(&self) -> Option<RuntimeKey> {
        discover(
            &self.inner.input,
            &|path| self.inner.read_service_registration(path),
            &*self.inner.process_fact,
        )
        .ok()
        .map(|descriptor| descriptor.runtime)
    }

    /// 协调器测试夹具判据：`with_coordinator_facts` / `with_coordinator_sources`
    /// 构造的测试专用 hub 恒为 true，普通构建无此字段与入口（不是生产放行）。
    // 实际调用方仅 actions.rs cfg(all(windows, feature = "opencode-coordinator-tests")) 的判定点，按其 cfg 精确收紧：
    // 无该 feature 的构建（含 Windows GNU clippy 的 lib-test）不再编译此死方法，Windows+feature 构建仍配对。
    #[cfg(all(windows, feature = "opencode-coordinator-tests"))]
    pub(crate) fn coordinator_test_only(&self) -> bool {
        self.inner.coordinator_test_only
    }

    /// 上传拒绝码面判定（D-N5-1）：「归属未证」展示面是否适用于本 hub。
    ///
    /// 门未装配的注入构造（`with_sources` 系既有用例）里，投影的 bindingRequired、
    /// 能力禁用原因与恢复派发拒绝统一报 `OC_INSTANCE_OWNERSHIP_UNVERIFIED`；上传口
    /// 无 active 路由的拒绝必须与之同码——该会话**从未有过绑定**，报「绑定已变」
    /// 是误传。生产门恒装配 → 归属证明逐次由写权链承担（N1），本判定恒 false，
    /// 保持 `OC_BINDING_STALE` 契约不变。与 [`HubInner::reject_unproven_ownership`]
    /// 同一套测试逃逸口径；纯构造检查，零网络读、零状态写。
    pub fn ownership_display_unverified(&self) -> bool {
        #[cfg(any(test, feature = "opencode-coordinator-tests"))]
        if self.inner.coordinator_test_only {
            return false;
        }
        #[cfg(test)]
        if self.inner.ownership_test_evidence {
            return false;
        }
        self.inner.binding_gate.is_none()
    }

    /// 「强制交回」的预读：当前**无法再核对**的动作条数（零副作用）。
    ///
    /// 有当前代际 ⇒ 只数「存储代际 ≠ 当前代际」的未终态行；代际不可证 ⇒ 数**全部**
    /// 未终态行（评审 R-1：没有可比的代际，就再也无法核对）。本进程在飞的写不计入。
    /// 调用方据此决定是否给出强制交回的二次确认。
    pub fn unverifiable_actions(&self, session_id: &str) -> Result<usize, NativeError> {
        // 代际不可证时**不是 0**：没有可比的当前代际 ⇒ 每条未终态行都无法再核对（R-1）。
        let current = self.current_runtime();
        // 与 force 同一排除集：真实在飞的写即使已被 verify 改写成 Unconfirmed，
        // 也不该在 409 回执里被宣称为「可作废」。
        let in_flight = self.active_in_flight();
        self.action_store()
            .unverifiable_count_excluding(session_id, current.as_ref(), &in_flight)
    }

    /// 绑定探测（`session-send-info` 的**候选**路由判定，评审 Blocker 1）：
    /// 一次只读发现 + 契约 + `/api/info` + 会话读 + 三重核对，**不认领、不发布修订、
    /// 不写路由行**。任何失败都只是 `false`——候选判定永远不能变成错误响应。
    ///
    /// 判据与 [`NativeHub::view_and_claim`] 的投影前半段同源（同一 `discover` /
    /// `bind_session` / 同一客户端），因此「候选」= 「此刻打开视图大概率能认领」，
    /// 而不是另一套猜测。
    pub async fn can_bind(&self, session: &Session) -> bool {
        if self.inner.ensure_live().is_err() {
            return false;
        }
        let Ok(source) = self.inner.source_for_session(&session.id).await else {
            return false;
        };
        let Ok(info) = source.client.read_json(INFO_PATH, &[]).await else {
            return false;
        };
        let Ok(session_segment) = segment(&session.id) else {
            return false;
        };
        let path = format!("/api/session/{session_segment}");
        let Ok(native) = source.client.read_json(&path, &[]).await else {
            return false;
        };
        bind_session(session, &source.descriptor, &info, &native).is_ok()
    }

    /// 旧路径写许可（read permit，任务 8 屏障）：旧 OpenCode 写入口与 flush 在写出前
    /// 取用，**持有到本次写入与结果记录全部结束**。与 [`NativeHub::select_native_route`]
    /// 的 write permit 互斥——后者必须等所有在飞旧写结束才原子登记归属，杜绝
    /// 「守卫检查后才切路由」的竞态。
    ///
    /// **不可失败**（M-1，评审裁定）：锁表是纯内存短临界区、`read_owned` 只有
    /// 「写者在场需等待」一种语义（等待不是错误），因此这里没有错误变体——调用方
    /// 不需要（也不允许）为它编造 500 死臂。让位语义只存在于同步变体
    /// [`NativeHub::try_legacy_permit_now`]（拿不到即本轮让位）。
    pub async fn try_legacy_permit(
        &self,
        session_id: &str,
    ) -> tokio::sync::OwnedRwLockReadGuard<()> {
        self.legacy_lock(session_id).read_owned().await
    }

    /// 同步变体（flush 内核运行在 spawn_blocking，无 async 上下文）：拿不到即让位——
    /// write permit 在场（切路由进行中）时返回 `None`，调用方本轮不投递不消费队首。
    /// 常规无竞争时与 [`NativeHub::try_legacy_permit`] 等价（多个读者共享）。
    pub fn try_legacy_permit_now(
        &self,
        session_id: &str,
    ) -> Option<tokio::sync::OwnedRwLockReadGuard<()>> {
        self.legacy_lock(session_id).try_read_owned().ok()
    }

    /// 每会话许可锁（不存在则建；纯内存短临界区，零 IO）。
    /// `pub(crate)`：`actions::select_native_route` 的 write 侧取用同一把锁。
    pub(crate) fn legacy_lock(&self, session_id: &str) -> Arc<tokio::sync::RwLock<()>> {
        self.inner.legacy_lock(session_id)
    }

    /// 订阅某会话的修订号。只登记频道；上游由 `view`/`watch` 按需拉起并共享。
    ///
    /// 永久 shutdown 之后不再给出「活着但永远静默」的频道：返回一个值 0、发送端已丢弃
    /// 的频道，调用方的 `changed()` 立即得到关闭信号。**pause 不在此列**：pause 只是
    /// 关闭旧监听的订阅，重新开启后新 `watch` 照常可用（F2）。
    pub fn watch(&self, session_id: &str) -> watch::Receiver<u64> {
        let receiver = {
            let mut state = self.inner.state_lock();
            if self.inner.stopped.load(Ordering::SeqCst) {
                let (tx, rx) = watch::channel(0);
                drop(tx);
                return rx;
            }
            let entry = state
                .sessions
                .entry(session_id.to_string())
                .or_insert_with(Entry::new);
            entry.tx.subscribe()
        };
        self.inner.ensure_pump();
        receiver
    }

    /// 投递证据门：只有「最后一次消息读取完整」时，消息列表缺席某个 id 才可作为
    /// 「未投递」的否定证据。未知会话、部分历史、被释放的缓存一律 false。
    pub fn delivery_evidence(&self, session_id: &str) -> bool {
        self.inner
            .state_lock()
            .sessions
            .get(session_id)
            .and_then(|entry| entry.snapshot.as_ref())
            .is_some_and(|snapshot| snapshot.complete)
    }

    /// **可恢复的监听停用**（F2）：停远程 / 热重启的停半程调用它，而不是永久
    /// [`NativeHub::shutdown`]。
    ///
    /// 做的事与 shutdown 相同——取消 SSE 上游、作废旧 source client、丢弃全部会话
    /// 订阅（旧 watch 立即关闭）——但**不置 `stopped`**：下一次 `view`/`watch` 走
    /// 只读重新发现，重建投影与上游。动作账本、路由归属、设备都在共享存储里，本方法
    /// 不触碰。
    ///
    /// 代际先前进再清状态：任何在 pause 之前开始的 view/pump 都带着旧代际进
    /// `commit`，结果会因代际不等被丢弃，绝不污染新监听（评审 F2 的旧任务隔离要求）。
    pub fn pause(&self) {
        self.stop_outbox();
        self.inner.detach();
        #[cfg(windows)]
        if let Some(bridge) = self.bridge_runtime() {
            // 停服只先撤销写资格/确认证明；管道与 peer 的物理关闭必须等同代
            // DrainWork 在真实连接/worker/派发退出后统一执行。
            bridge.revoke_proof();
        }
    }

    /// 停止上游与所有后台任务，关闭订阅频道（永久语义：此后 `view` 不再服务）。
    ///
    /// 进程退出/永久销毁路径用它；停远程、热重启用可恢复的 [`NativeHub::pause`]。
    pub fn shutdown(&self) {
        self.stop_outbox();
        self.inner.stopped.store(true, Ordering::SeqCst);
        self.inner.detach();
    }
}

/// pump 任务的一次性输入：把 7 个参数收成结构体，避免函数参数膨胀
///（clippy too_many_arguments），字段语义仍一目了然。
struct PumpInputs {
    client: Arc<NativeClient>,
    generation: RuntimeKey,
    epoch: u64,
    cancel: Arc<watch::Sender<bool>>,
    stop: watch::Receiver<bool>,
    events_tx: mpsc::Sender<RuntimeKey>,
    events: mpsc::Receiver<RuntimeKey>,
}

/// 全局只允许一个可执行 service 进程；多个时产品无法证明 session 卡属于谁。
/// 不接受目录参数（保留签名兼容）；目标目录仅用于上层语义，不参与计数。
/// `serve --stdio` 是 ACP/TUI 内嵌服务，不是 managed/service 目标，排除。
pub(crate) fn production_service_conflict(_directory: &Path) -> bool {
    production_service_roster().0.len() > 1
}

/// 恢复裸启动除了不能有多个服务，还要证明可见的唯一服务就是本次核验的登记进程。
#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn production_sole_service_is(expected_pid: u32) -> bool {
    let (pids, unreadable) = production_service_roster();
    sole_service_is(&pids, unreadable, expected_pid)
}

#[cfg(any(windows, target_os = "macos"))]
pub(super) fn sole_service_is(pids: &[u32], unreadable: bool, expected_pid: u32) -> bool {
    !unreadable && pids == [expected_pid]
}

fn production_service_roster() -> (Vec<u32>, bool) {
    #[cfg(all(test, target_os = "macos"))]
    if let Some(owned) = crate::adapter::r3_launch_scope() {
        if owned.is_empty() {
            return (Vec::new(), true);
        }
        return service_roster(sysinfo::ProcessesToUpdate::Some(&owned));
    }
    service_roster(sysinfo::ProcessesToUpdate::All)
}

fn service_roster(selection: sysinfo::ProcessesToUpdate<'_>) -> (Vec<u32>, bool) {
    let mut system = sysinfo::System::new();
    system.refresh_processes_specifics(
        selection,
        true,
        sysinfo::ProcessRefreshKind::nothing()
            .with_cmd(sysinfo::UpdateKind::Always)
            .with_exe(sysinfo::UpdateKind::Always),
    );
    // J6 只排除实际应用包内的内嵌服务，debug 构建目录没有该资格。
    let own = std::env::current_exe().ok();
    let bundle = own
        .as_deref()
        .and_then(|path| path.ancestors().nth(3))
        .filter(|path| {
            cfg!(target_os = "macos") && path.extension().is_some_and(|ext| ext == "app")
        });
    let is_candidate_bundle_serve = |process: &sysinfo::Process| {
        bundle.is_some_and(|root| process.exe().is_some_and(|exe| exe.starts_with(root)))
    };
    let mut pids = Vec::new();
    let mut unreadable = false;
    for process in system.processes().values() {
        if is_candidate_bundle_serve(process)
            || !is_opencode_process(&process.name().to_string_lossy())
        {
            continue;
        }
        let cmd = process.cmd();
        // 只读不到命令行，不能判成普通 TUI，也不能证明没有第二个服务。
        if cmd.is_empty() {
            unreadable = true;
        } else if is_running_service(cmd) {
            pids.push(process.pid().as_u32());
        }
    }
    (pids, unreadable)
}

fn is_opencode_process(name: &str) -> bool {
    name.eq_ignore_ascii_case("opencode")
        || (cfg!(windows) && name.eq_ignore_ascii_case("opencode.exe"))
}

fn is_running_service(cmd: &[impl AsRef<std::ffi::OsStr>]) -> bool {
    cmd.iter().any(|part| part.as_ref() == "serve")
        && !cmd.iter().any(|part| part.as_ref() == "--stdio")
}

#[cfg(test)]
#[path = "../../../tests/fixtures/opencode-native/scope-service/src/modes.rs"]
mod scope_fixture_modes;

#[cfg(test)]
fn running_service_count(processes: impl Iterator<Item = (String, Vec<String>)>) -> usize {
    processes
        .filter(|(name, cmd)| is_opencode_process(name) && is_running_service(cmd))
        .count()
}

/// 纯计数：name 精确 opencode、命令含 serve 且不含 --stdio、cwd 与目标目录 canonical 相等。
/// 返回 >1 即冲突。测试注入进程描述，不依赖本机进程表。
#[cfg(test)]
fn conflicting_service_count(
    processes: impl Iterator<Item = (String, Vec<String>, Option<std::path::PathBuf>)>,
    directory: &Path,
) -> usize {
    let expected = std::fs::canonicalize(directory).unwrap_or_else(|_| directory.to_path_buf());
    processes
        .filter(|(name, cmd, cwd)| {
            name.eq_ignore_ascii_case("opencode")
                && cmd.iter().any(|part| part == "serve")
                && !cmd.iter().any(|part| part == "--stdio")
                && cwd.as_ref().is_some_and(|cwd| {
                    std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.clone()) == expected
                })
        })
        .count()
}

/// 相同代际还须拥有相同端点、版本与凭据，才能复用连接。
fn same_service_descriptor(a: &ServiceDescriptor, b: &ServiceDescriptor) -> bool {
    a.runtime == b.runtime
        && a.endpoint == b.endpoint
        && a.version == b.version
        && a.explicit == b.explicit
        && a.password == b.password
}

/// 只把缺少桌面归属视为只读；服务代际或发现失效的投影不可发布。
fn view_ownership_status(result: Result<(), NativeError>) -> Result<bool, NativeError> {
    match result {
        Ok(()) => Ok(true),
        Err(error) if error.code == codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED => Ok(false),
        Err(error) => Err(error),
    }
}

impl HubInner {
    fn legacy_lock(&self, session_id: &str) -> Arc<tokio::sync::RwLock<()>> {
        let mut permits = self
            .legacy_permits
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        permits
            .entry(session_id.to_owned())
            .or_insert_with(|| Arc::new(tokio::sync::RwLock::new(())))
            .clone()
    }

    /// 固定目标允许读取仍可核验的原服务；全局发现不匹配时只读而不授予写权。
    async fn view_ownership_for(
        &self,
        target: &NativeTarget,
        pinned: bool,
    ) -> Result<bool, NativeError> {
        match self.verify_service_identity(target).await {
            Ok(()) => Ok(true),
            Err(_) if pinned => {
                self.source_for_session_pinned(&target.session_id, Some(target))
                    .await?;
                Ok(false)
            }
            Err(error) => view_ownership_status(Err(error)),
        }
    }

    /// 写前检查服务代际及桌面归属（**不含** echo-challenge 证据）。
    ///
    /// 服务登记和 `/api/info` 仅能证明接收服务，不能证明目标 TUI 当前连接了它；
    /// 在可信的连接证据来源接入之前保守拒写（H02 既有裁决）。测试协调器的显式
    /// 注入只用于独立测试，不代表生产归属证据。
    ///
    /// 消费方：投影泵/视图归属（**只读、展示与软判定**——写权不经过这里；写权链
    /// 见 [`HubInner::verify_write_authority`]，H03 起生产写链以 echo-challenge
    /// 证据替代本函数的无条件拒绝）。
    async fn verify_service_identity(
        &self,
        target: &super::types::NativeTarget,
    ) -> Result<(), NativeError> {
        self.verify_service_preconditions(target).await?;
        self.reject_unproven_ownership()
    }

    /// 写权链前置：同目录多 service 保守闸 + 发现 + 代际核对（登记/info/pid 三互证的
    /// 必要前置）。返回发现的描述符供 ACK 后的服务通道终验复用。
    async fn verify_service_preconditions(
        &self,
        target: &super::types::NativeTarget,
    ) -> Result<ServiceDescriptor, NativeError> {
        #[cfg(any(test, feature = "opencode-coordinator-tests"))]
        if self.coordinator_test_only {
            return self.discover_for_session(&target.session_id).await;
        }
        if (self.service_conflict)(&target.directory) {
            return Err(NativeError::new(
                codes::OC_INSTANCE_AMBIGUOUS,
                "multiple OpenCode services are running; refusing to choose an execution owner",
            ));
        }
        // 与 source_for_session 同一发现次序：登记缺失（且仅缺失）时按目标会话回退
        // 显式形态证据（服务身份锚 = argv 端点的 /api/info，客户端 PID 不进 RuntimeKey）
        // ——普通启动与显式连接复用同一目标与代际核验规则。
        let descriptor = self.discover_for_session(&target.session_id).await?;
        if descriptor.runtime != target.runtime {
            return Err(NativeError::new(
                codes::OC_GENERATION_MISMATCH,
                "opencode service generation does not match the verified target",
            ));
        }
        Ok(descriptor)
    }

    /// 旧归属裁决（H02 之前）：无可信连接证据 → 保守拒写；仅测试逃逸可过。
    fn reject_unproven_ownership(&self) -> Result<(), NativeError> {
        #[cfg(any(test, feature = "opencode-coordinator-tests"))]
        if self.coordinator_test_only {
            return Ok(());
        }
        #[cfg(test)]
        if self.ownership_test_evidence {
            return Ok(());
        }
        Err(NativeError::new(
            codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
            "the target TUI's current service connection is not verified",
        ))
    }

    /// N1 选择事件：从新鲜观察捕获目标会话的窗口身份，与会话/目录/服务代际一起保存。
    ///
    /// 捕获失败（此刻无新鲜 `Opened`）**不写**注册表——该目标随后回退到「当前新鲜
    /// `Opened`」查询（fail-closed 语义与既有门一致）。重复选择覆盖旧绑定
    ///（显式重选 = 换窗口的唯一合法途径；「禁止自动换窗」由读取侧判据保证）。
    ///
    /// M1（复审 P1）：同一身份同步持久化到伴表（[`super::super::super::database::
    /// dao::opencode_pinned_windows`]），Tuvis 重启清空内存注册表后由
    /// [`Self::locked_window_for_write`] 恢复——否则重启后持久待发项的后台派发会
    /// 经「新鲜 `Opened`」回退用另一扇正打开 A 的窗口取得授权。持久化失败只降级为
    /// N1 原语义（本进程内存态），不阻断选择事件；读取侧对持久层错误 fail-closed。
    /// F12 项 1：把窗口身份构造为绑定行（伴表 DAO 形态；提交事务内落库用）。
    fn pinned_row_for(
        target: &NativeTarget,
        window: &super::binding_gate::LockedWindow,
    ) -> crate::database::dao::opencode_pinned_windows::PinnedWindowRow {
        crate::database::dao::opencode_pinned_windows::PinnedWindowRow {
            service_id: target.runtime.service_id.clone(),
            runtime_pid: i64::from(target.runtime.pid),
            runtime_started_at_ms: target.runtime.started_at_ms,
            directory: target.directory.to_string_lossy().into_owned(),
            window_pid: i64::from(window.pid),
            window_started_at_ms: window.started_at_ms,
            window_boot: window.boot.clone(),
        }
    }

    /// F12 项 1：提交成功后把**同一**窗口身份记入内存注册表（伴表行已在同一事务
    /// 落库，此处只补进程内注册表；两者同源，读取侧判据逐字一致）。
    fn record_pinned_window_in_registry(
        &self,
        target: &NativeTarget,
        window: &super::binding_gate::LockedWindow,
    ) {
        self.pinned_windows.lock().unwrap().insert(
            target.session_id.clone(),
            PinnedWindowBinding {
                target: target.clone(),
                window: window.clone(),
            },
        );
    }

    #[cfg(test)]
    fn bind_pinned_window(&self, target: &NativeTarget) {
        let Some(window) = (self.gate_locked_window)(&target.session_id) else {
            return;
        };
        self.pinned_windows.lock().unwrap().insert(
            target.session_id.clone(),
            PinnedWindowBinding {
                target: target.clone(),
                window: window.clone(),
            },
        );
        let persisted = self.store.with(|conn| {
            crate::database::dao::opencode_pinned_windows::ensure_table_conn(conn)?;
            crate::database::dao::opencode_pinned_windows::pin_conn(
                conn,
                &target.session_id,
                &crate::database::dao::opencode_pinned_windows::PinnedWindowRow {
                    service_id: target.runtime.service_id.clone(),
                    runtime_pid: i64::from(target.runtime.pid),
                    runtime_started_at_ms: target.runtime.started_at_ms,
                    directory: target.directory.to_string_lossy().into_owned(),
                    window_pid: i64::from(window.pid),
                    window_started_at_ms: window.started_at_ms,
                    window_boot: window.boot.clone(),
                },
                chrono::Utc::now().timestamp_millis(),
            )
        });
        if let Err(error) = persisted {
            log::warn!("窗口绑定身份持久化失败（本进程内仍按内存注册表生效）: {error}");
        }
    }

    /// M1 重启恢复：注册表无该目标条目时（进程重启后的必然形态）读持久化绑定身份。
    ///
    /// 三态返回，区分「无绑定」与「持久层错误」——两者处理不同：
    /// * `Ok(Some(binding))`：读回的选择时刻绑定身份，交回既有 `applies` 判据
    ///   （绑定目标与写目标全等 + 路由行 `active` 同代际同目录）即时核对——适用则
    ///   锁定该窗口（重启后同一窗口仍开 A 照常放行），不适用则与内存注册表一致地
    ///   回退新鲜查询；
    /// * `Ok(None)`：该会话从无持久绑定（未绑定过 / 旧路由行时代）→ 回退新鲜查询，
    ///   与 N1 之前的门语义一致；
    /// * `Err`：持久层读失败——**绝不冒充「无绑定」回退新鲜查询**（那正是复审 P1
    ///   的授权漏洞面），fail-closed：本次写对该会话无锁定窗口（门按缺身份拒绝）。
    fn restore_pinned_window(
        &self,
        target: &NativeTarget,
    ) -> Result<Option<PinnedWindowBinding>, ()> {
        let row = self
            .store
            .with(|conn| {
                // 旧库首次读不得迁移。缺表等同无持久 pin，active 路由仍由下游严格拒绝。
                if !conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='opencode_native_pinned_windows')", [], |r| r.get::<_, bool>(0))? {
                    return Ok(None);
                }
                crate::database::dao::opencode_pinned_windows::pinned_window_conn(
                    conn,
                    &target.session_id,
                )
            })
            .map_err(|_| ())?;
        let Some(row) = row else {
            return Ok(None);
        };
        let runtime = RuntimeKey {
            service_id: row.service_id,
            pid: u32::try_from(row.runtime_pid).map_err(|_| ())?,
            started_at_ms: row.runtime_started_at_ms,
        };
        let window_pid = u32::try_from(row.window_pid).map_err(|_| ())?;
        Ok(Some(PinnedWindowBinding {
            target: NativeTarget {
                runtime,
                session_id: target.session_id.clone(),
                directory: std::path::PathBuf::from(row.directory),
            },
            window: super::binding_gate::LockedWindow {
                pid: window_pid,
                started_at_ms: row.window_started_at_ms,
                boot: row.window_boot,
            },
        }))
    }

    /// N1 写授权锁定窗口：已固定目标的绑定窗口身份优先，其余回退当前新鲜查询。
    ///
    /// 绑定仅在**全部**成立时适用（任一不成立 → 回退 [`Self::gate_locked_window`]，
    /// 绝不放宽）：
    /// * 绑定记录的目标与本次写目标全等（会话/目录/服务代际）；
    /// * 路由行仍 `active` 且与目标同代际同目录（交回/换代后旧绑定不再适用——
    ///   读取时即时核对，交回路径无需额外清理也能保持正确）。
    ///
    /// M1（复审 P1）：内存注册表无该目标条目时（Tuvis 重启后的必然形态）先读
    /// 持久化绑定身份（[`Self::restore_pinned_window`]）再走同一 `applies` 判据——
    /// 同一窗口仍开 A 照常放行、原窗口退出/换代/换窗仍拒；持久层**读错误**则对该
    /// 会话 fail-closed（不冒充「无绑定」回退新鲜查询）。适用判据与回退语义对两种
    /// 绑定来源逐字同源，绝不放宽既有门。
    ///
    /// F12 项 1.5：本会话有活动路由（`active`）但窗口绑定记录**缺失或不匹配**时，
    /// **不再**回退新鲜查询——本会话 fail-closed（None）：后台派发不得自行换窗，
    /// 恢复路径 = 显式重选（其新鲜候选优先的豁免在 [`Self::reselect_window_lookup`]，
    /// patch5 死亡代际语义不变）；落未知/待发由 M3/patch6 既有出口承接。路由非
    /// active（交回/无路由）的回退保留：该面没有派发权，不构成换窗授权。
    ///
    /// 其他会话照常回退生产新鲜查询。绑定窗口仍要过门内全套判据：
    /// 进程存活与代际（`tui_fact`）、插件代际（控制文件 `expectBoot`）、实际连接
    ///（challenge 经服务 S 回声 + ack pid 比对）与 ACK 后终验。
    fn locked_window_for_write(
        &self,
        target: &NativeTarget,
    ) -> super::binding_gate::LockedWindowLookup {
        /// 锁定窗口来源三态：绑定可用 / 回退新鲜查询 / 持久层未知（fail-closed）。
        enum BindingSource {
            /// 内存注册表命中，或注册表 miss 后从持久层恢复（适用性由后续判据即时核对）。
            Binding(PinnedWindowBinding),
            /// 无绑定（注册表 miss 且持久层确认无行）→ 与 N1 之前一致回退新鲜查询。
            FreshFallback,
            /// 持久层读错误 → 本会话无锁定窗口（fail-closed），其他会话照常新鲜查询。
            FailClosed,
        }
        // 注册表守卫用 `let` 落地（match scrutinee 的临时量会活过全部分支——
        // 守卫横跨 store 锁会引入锁序风险），先摘取再判来源。
        let cached = self
            .pinned_windows
            .lock()
            .unwrap()
            .get(&target.session_id)
            .cloned();
        let source = match cached {
            Some(binding) => BindingSource::Binding(binding),
            None => match self.restore_pinned_window(target) {
                Ok(Some(binding)) => BindingSource::Binding(binding),
                Ok(None) => BindingSource::FreshFallback,
                Err(()) => BindingSource::FailClosed,
            },
        };
        let binding = match &source {
            BindingSource::Binding(binding) => Some(binding.clone()),
            _ => None,
        };
        let route_row = self
            .store
            .with(|conn| {
                crate::database::dao::opencode_actions::route_conn(conn, &target.session_id)
            })
            .ok()
            .flatten();
        let route_active = route_row.as_ref().is_some_and(|route| {
            route.route_state == crate::database::dao::opencode_actions::ROUTE_ACTIVE
        });
        let applies = binding.as_ref().is_some_and(|binding| {
            binding.target == *target
                && route_row.as_ref().is_some_and(|route| {
                    route.route_state == crate::database::dao::opencode_actions::ROUTE_ACTIVE
                        && route.same_runtime(target)
                })
        });
        match (source, applies) {
            (BindingSource::Binding(binding), true) => {
                let session_id = target.session_id.clone();
                let window = binding.window;
                let fallback = Arc::clone(&self.gate_locked_window);
                Arc::new(move |sid: &str| {
                    if sid == session_id {
                        Some(window.clone())
                    } else {
                        fallback(sid)
                    }
                })
            }
            // 持久层读错误 → 本会话无锁定窗口（fail-closed：不冒充「无绑定」回退
            // 新鲜查询——那正是复审 P1 的授权漏洞面）；其他会话不受影响。
            (BindingSource::FailClosed, _) => {
                let session_id = target.session_id.clone();
                let fallback = Arc::clone(&self.gate_locked_window);
                Arc::new(move |sid: &str| {
                    if sid == session_id {
                        None
                    } else {
                        fallback(sid)
                    }
                })
            }
            // F12 项 1.5：路由 active 但窗口绑定记录**缺失或不匹配** ⇒ 本会话无锁定
            // 窗口（fail-closed）——后台派发不得经新鲜查询把「另一扇正打开同一会话的
            // 窗口」当成授权自行换窗；恢复路径 = 显式重选（patch5 死亡代际豁免在
            // `reselect_window_lookup` 的新鲜候选优先里，不经本回退面）。落未知/待发
            // 语义由 M3/patch6 既有出口承接。路由非 active（交回/无路由）保留回退：
            // 该面没有派发权，回退只服务展示语义，不构成换窗授权。
            (_, _) if route_active => {
                let session_id = target.session_id.clone();
                let fallback = Arc::clone(&self.gate_locked_window);
                Arc::new(move |sid: &str| {
                    if sid == session_id {
                        None
                    } else {
                        fallback(sid)
                    }
                })
            }
            _ => Arc::clone(&self.gate_locked_window),
        }
    }

    #[cfg(not(windows))]
    fn verify_legacy_window_scope(
        &self,
        target: &NativeTarget,
        locked: &super::binding_gate::LockedWindow,
    ) -> Result<(), NativeError> {
        if (self.gate_tui_fact)(locked.pid) != Some(locked.started_at_ms) {
            return Err(NativeError::new(
                codes::OC_GATE_PID_UNVERIFIED,
                "locked tui exited or regenerated",
            ));
        }
        #[cfg(target_os = "macos")]
        {
            let (windows, unresolved) = self
                .observation
                .windows_write_set_checked(&self.input.home, &target.session_id)
                .ok_or_else(|| {
                    NativeError::new(codes::OC_READ_BUSY, "window observations changed")
                })?;
            // 同 SID 存在未决观察时，先证明原窗仍是当前窗。仅原窗失联不能
            // 声称原窗已观察到，也不能据此提示用户去关闭另一扇窗。
            if unresolved
                && !windows
                    .iter()
                    .any(|w| w.pid == locked.pid && w.boot == locked.boot)
            {
                return Err(NativeError::new(
                    codes::OC_BINDING_STALE,
                    "the selected window is no longer observed",
                ));
            }
            if unresolved || windows.iter().any(|w| w.pid != locked.pid) {
                return Err(super::managed_admission::shared_window_scope());
            }
        }
        let current = (self.gate_locked_window)(&target.session_id);
        if current.as_ref().is_some_and(|w| w.pid != locked.pid) {
            return Err(super::managed_admission::shared_window_scope());
        }
        if current.as_ref() != Some(locked) {
            return Err(NativeError::new(
                codes::OC_BINDING_STALE,
                "the original window no longer observes this session",
            ));
        }
        self.reject_reloaded_window(target, Some(locked))
    }

    /// 新鲜的同窗观察只可否定旧插件身份。换窗、进程换代或无观察仍走既有写门。
    fn reject_reloaded_window(
        &self,
        target: &NativeTarget,
        locked: Option<&super::binding_gate::LockedWindow>,
    ) -> Result<(), NativeError> {
        let Some(locked) = locked.filter(|window| window.boot.is_some()) else {
            return Ok(());
        };
        let fresh = self
            .observed_window_for_pid(&target.session_id, locked.pid)
            .or_else(|| (self.gate_locked_window)(&target.session_id));
        if self.plugin_boot_changed(locked)?
            || fresh.is_some_and(|fresh| {
                fresh.pid == locked.pid
                    && fresh.started_at_ms == locked.started_at_ms
                    && fresh.boot.is_some()
                    && fresh.boot != locked.boot
            })
        {
            return Err(NativeError::new(
                codes::OC_BINDING_STALE,
                "the observation plugin reloaded in the fixed native window",
            ));
        }
        Ok(())
    }

    /// **N2/M2 语义证据准入**（写权链第一道，先于探针创建/改写；机制依据 = H02 结论
    /// 速览 9 的版本绑定警示）：当前「OpenCode 构建（二进制 SHA-256）/平台/启动形态」
    /// 组合必须命中 [`attribution_evidence`] 登记表的同一条目，才允许开始一轮依赖
    /// 「数据层 per-session SSE 失效刷新」行为事实的 echo-challenge 归属核验。
    ///
    /// M2 起生产写权链经 `verify_write_authority_using` 的单次解析入口；本入口
    /// 保留给准入单元测试（解析来源与 [`Self::admit_semantic_evidence_for_window`]
    /// 判据零改动）。
    #[cfg(test)]
    fn admit_semantic_evidence(
        &self,
        target: &NativeTarget,
        descriptor: &ServiceDescriptor,
    ) -> Result<(), NativeError> {
        let lookup = self.locked_window_for_write(target);
        let window = lookup(target.session_id.as_str());
        self.admit_semantic_evidence_for_window(descriptor, window.as_ref())
    }

    /// 语义准入本体（M2）：登记组合 =（锚定 TUI 构建 SHA, 服务构建 SHA, 平台,
    /// 启动形态）四元组对登记表**同一条目**精确匹配。
    ///
    /// fail-closed 三面：
    /// * 锚定 TUI 身份取不到（`window` = `None`——与门内锁定同一次解析的结果）
    ///   → 缺 TUI 身份，按不适用拒绝；
    /// * 任一构建 SHA 解析失败（`None`：进程死/无 exe/读失败；TUI 与服务各自
    ///   解析、各自缓存）→ 按不适用拒绝，不猜版本；
    /// * 组合未登记（含只换 TUI 构建、只换服务构建、双换、其他平台、未覆盖启动
    ///   形态）→ 稳定原因码 `OC_GATE_SEMANTICS_UNPROVEN`，双语恢复说明在前端
    ///   H05 族呈现。
    ///
    /// 已证组合只获得「继续走门内判据」的资格：绑定核对、回声门三件套、ACK 后终验
    /// 逐动作照旧；读取与非依赖能力不经本函数（各自契约控制）。
    fn admit_semantic_evidence_for_window(
        &self,
        descriptor: &ServiceDescriptor,
        window: Option<&super::binding_gate::LockedWindow>,
    ) -> Result<(), NativeError> {
        let launch_form = if descriptor.explicit {
            super::attribution_evidence::LAUNCH_EXPLICIT
        } else {
            super::attribution_evidence::LAUNCH_MANAGED
        };
        // 锚定窗口 = 门即将锁定的窗口（调用方解析一次传两处）。取不到 = 缺 TUI
        // 身份：语义证据无从锚定 → fail-closed。
        let Some(window) = window else {
            return Err(super::attribution_evidence::unproven_error());
        };
        let Some(tui_sha) = self.tui_binary_sha_cached(window.pid, window.started_at_ms) else {
            return Err(super::attribution_evidence::unproven_error());
        };
        // 服务构建（M2 补全的维度）：锚 = 服务描述符的 RuntimeKey（pid + 启动毫秒，
        // 托管/显式两形态均为服务进程身份）；解析经服务进程可执行路径，每代际缓存。
        let Some(service_sha) = self
            .service_binary_sha_cached(descriptor.runtime.pid, descriptor.runtime.started_at_ms)
        else {
            return Err(super::attribution_evidence::unproven_error());
        };
        let platform = super::attribution_evidence::platform_word();
        if super::attribution_evidence::admitted(platform, launch_form, &tui_sha, &service_sha) {
            Ok(())
        } else {
            Err(super::attribution_evidence::unproven_error())
        }
    }

    /// **显式重选端点专用**的锁定窗口查询（M1）：本会话「新鲜候选优先，既有绑定
    /// 兜底」，其他会话走常规查询。
    ///
    /// 为什么需要：重启恢复后既有绑定可能锁定**已死窗口**（一般写 fail-closed 拒绝
    /// 是正确语义），但显式重选的目的正是换绑当前窗口——候选核验（语义准入锚定 +
    /// 门内锁定）必须锚定**将要被绑定的新鲜候选**，否则死绑定会把恢复路径永久锁死
    ///（重选被旧绑定挡住 → 无法换绑 → 永远拒绝）。旧绑定仍存活且无新鲜候选时回退
    /// 常规查询（原判定不变）；门内判据不因覆盖放宽（换绑后逐次写照常全链核验）。
    fn reselect_window_lookup(
        &self,
        target: &NativeTarget,
    ) -> super::binding_gate::LockedWindowLookup {
        let fallback = self.locked_window_for_write(target);
        let fresh = Arc::clone(&self.gate_locked_window);
        let session_id = target.session_id.clone();
        Arc::new(move |sid: &str| {
            if sid == session_id {
                fresh(sid).or_else(|| fallback(sid))
            } else {
                fallback(sid)
            }
        })
    }

    fn isolated_observation_unavailable(&self) -> bool {
        #[cfg(all(windows, any(test, feature = "opencode-coordinator-tests")))]
        {
            self.isolated_observation
        }
        #[cfg(not(all(windows, any(test, feature = "opencode-coordinator-tests"))))]
        {
            false
        }
    }

    fn read_service_registration(&self, path: &Path) -> Result<Vec<u8>, NativeError> {
        if self.isolated_observation_unavailable() {
            return Err(NativeError::new(
                codes::OC_RUNTIME_UNVERIFIED,
                "isolated registration backend is unavailable",
            ));
        }
        read_state_file(path)
    }

    fn plugin_boot_changed(
        &self,
        window: &super::binding_gate::LockedWindow,
    ) -> Result<bool, NativeError> {
        if self.isolated_observation_unavailable() {
            return Err(NativeError::new(
                codes::OC_RUNTIME_UNVERIFIED,
                "isolated observation backend is unavailable",
            ));
        }
        Ok(crate::monitor::opencode_observation::plugin_boot_changed(
            window,
        ))
    }

    fn observed_window_for_pid(
        &self,
        session_id: &str,
        pid: u32,
    ) -> Option<super::binding_gate::LockedWindow> {
        self.observation
            .find_opened_window(session_id, Some(pid), false)
    }

    fn fresh_window_for_pid(
        &self,
        target: &NativeTarget,
        pid: u32,
    ) -> Option<super::binding_gate::LockedWindow> {
        self.observed_window_for_pid(&target.session_id, pid)
            .or_else(|| {
                (self.gate_locked_window)(&target.session_id).filter(|window| window.pid == pid)
            })
    }

    fn preview_window(&self, target: &NativeTarget) -> Option<super::binding_gate::LockedWindow> {
        let lookup = self.locked_window_for_write(target);
        if let Some(locked) = lookup(&target.session_id) {
            let fresh = self.fresh_window_for_pid(target, locked.pid);
            if self.plugin_boot_changed(&locked).ok()?
                || fresh.as_ref().is_some_and(|window| {
                    window.started_at_ms == locked.started_at_ms && window.boot != locked.boot
                })
            {
                return fresh.filter(|window| window.started_at_ms == locked.started_at_ms);
            }
        }
        (self.gate_locked_window)(&target.session_id)
    }

    fn recheck_previewed_window(
        &self,
        target: &NativeTarget,
        window: &super::binding_gate::LockedWindow,
    ) -> Result<(), NativeError> {
        if self.plugin_boot_changed(window)?
            || self.fresh_window_for_pid(target, window.pid).as_ref() != Some(window)
        {
            return Err(NativeError::new(
                codes::OC_BINDING_STALE,
                "the previewed native window no longer observes this session",
            ));
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn mac_binary_processes(&self, window: u32, service: u32) -> Option<[(u32, u64); 2]> {
        Some([
            (window, self.binary_process_creation(window)?),
            (service, self.binary_process_creation(service)?),
        ])
    }

    fn binary_process_creation(&self, pid: u32) -> Option<u64> {
        #[cfg(target_os = "macos")]
        {
            (self.binary_creation)(pid).filter(|creation| *creation != 0)
        }
        #[cfg(windows)]
        {
            super::platform_target::process_creation(pid)
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = pid;
            Some(0)
        }
    }

    /// 缓存成功值。读镜像和命中缓存都要在返回前复核原生创建代际。
    fn binary_sha_cached(
        &self,
        pid: u32,
        started_at_ms: i64,
        cache: &Mutex<HashMap<(u32, i64, u64), String>>,
        resolve: &super::attribution_evidence::TuiBinarySha,
    ) -> Option<String> {
        if self.isolated_observation_unavailable() {
            return None;
        }
        let mut cache = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let creation = self.binary_process_creation(pid)?;
        let key = (pid, started_at_ms, creation);
        let sha = cache.get(&key).cloned().or_else(|| resolve(pid))?;
        if sha.is_empty() || self.binary_process_creation(pid) != Some(creation) {
            return None;
        }
        cache.entry(key).or_insert_with(|| sha.clone());
        Some(sha)
    }

    pub(super) fn tui_binary_sha_cached(&self, pid: u32, started_at_ms: i64) -> Option<String> {
        self.binary_sha_cached(
            pid,
            started_at_ms,
            &self.semantic_sha_cache,
            &self.tui_binary_sha,
        )
    }

    pub(super) fn service_binary_sha_cached(&self, pid: u32, started_at_ms: i64) -> Option<String> {
        self.binary_sha_cached(
            pid,
            started_at_ms,
            &self.service_sha_cache,
            &self.service_binary_sha,
        )
    }

    /// **写权链**（H03 C1 接通）：三互证前置 → echo-challenge 归属证明 → ACK 后终验。
    ///
    /// * 门**装配**（生产构造 `NativeHub::new`，或测试显式装门）：前置通过后执行一轮
    ///   探针回声挑战；**echo 门通过 = 生产归属证明成立，替代旧的无条件拒绝**；拒绝
    ///   按具体 `OC_GATE_*` 受控码（fail-closed）。ACK 成功后、返回前对锁定 TUI 做
    ///   **同代际终验**（pid+启动时间）与**服务通道终验**（`/api/info` 与代际锚互证，
    ///   与 C1 同源），覆盖「应答后退出/换代仍取得派发权」的时序（复审 I1）。
    /// * 门**未装配**（注入构造既有用例）：保持旧行为（测试逃逸 / `OC_INSTANCE_
    ///   OWNERSHIP_UNVERIFIED`）——这是可测缝，不是产品开关。
    async fn verify_write_authority(
        &self,
        target: &super::types::NativeTarget,
        client: Option<&Arc<NativeClient>>,
    ) -> Result<(), NativeError> {
        self.verify_write_authority_using(target, client, None, false, None)
            .await
            .map(|_| ())
    }

    /// 写权链的锁定窗口可覆盖形态（M1，仅供**显式重选**端点使用）：`lookup` 给定时，
    /// 语义准入锚定与门内锁定都用它；`None` = 常规 `locked_window_for_write`。
    /// 判据本体（存活/插件代际/回声/ACK 后终验）不因覆盖而放宽——覆盖只改「锁定
    /// 哪扇窗口」，见 [`Self::reselect_window_lookup`]。
    ///
    /// F12 项 1：成功返回**本轮回声验证通过的锁定窗口身份**（M2 同轮单一身份产物），
    /// 供显式重选把它直接带进认领事务（同一事务内落路由 CAS + 绑定行）。门未装配
    ///（测试逃逸）或核对未走门内 echo 时返回 `None`——调用方回退新鲜观察捕获。
    async fn verify_write_authority_using(
        &self,
        target: &super::types::NativeTarget,
        client: Option<&Arc<NativeClient>>,
        lookup: Option<super::binding_gate::LockedWindowLookup>,
        require_current_window: bool,
        probe: Option<&ProbeAuthorization<'_>>,
    ) -> Result<Option<super::binding_gate::LockedWindow>, NativeError> {
        let descriptor = self.verify_service_preconditions(target).await?;
        #[cfg(target_os = "macos")]
        if self.binding_gate.is_some() {
            // C5：若已存在固定/锁定窗口，physical_v2 绝不得静默切向同 SID 另一窗口。
            let locked_lookup = match lookup.as_ref() {
                Some(lookup) => lookup.clone(),
                None => self.locked_window_for_write(target),
            };
            let frozen_locked = locked_lookup(target.session_id.as_str());
            let hint_pid = frozen_locked.as_ref().map(|w| w.pid);
            match super::macos_send::resolve_macos_window_track(
                &self.input,
                &|path| self.read_service_registration(path),
                &*self.process_fact,
                target.session_id.as_str(),
                hint_pid,
            ) {
                super::macos_send::MacosTrackResolution::ReadOnly(err) => {
                    return Err(err);
                }
                super::macos_send::MacosTrackResolution::PhysicalV2 {
                    tui_pid,
                    tui_creation_us,
                    tui_boot,
                    tui_started_ms,
                    peer,
                    descriptor: resolved_desc,
                } => {
                    // C5：严格校验解析出的窗口与锁定窗口的 pid / started_at_ms / boot 完全一致。
                    if let Some(expected_locked) = frozen_locked.as_ref() {
                        if expected_locked.pid != tui_pid
                            || expected_locked.started_at_ms != tui_started_ms
                            || expected_locked.boot.as_deref() != Some(tui_boot.as_str())
                        {
                            return Err(NativeError::new(
                                codes::OC_ROUTE_WINDOW_MISMATCH,
                                "physical_v2 resolved window does not match locked window",
                            ));
                        }
                    }
                    // 单一核心物理归属终验：不查 H02 登记表、不发 echo 探针。
                    if super::binding_key_macos::check_published_macos_binding_key_state(
                        &self.store,
                    )
                    .is_err()
                    {
                        return Err(NativeError::new(
                            codes::OC_BINDING_KEY_UNAVAILABLE,
                            "binding key unavailable",
                        ));
                    }
                    if resolved_desc.runtime != target.runtime {
                        return Err(NativeError::new(
                            codes::OC_GENERATION_MISMATCH,
                            "physical_v2 service runtime mismatch",
                        ));
                    }
                    if !super::macos_send::is_observed_window_unique_with_fact(
                        tui_pid,
                        &target.session_id,
                        &*self.process_fact,
                    ) {
                        return Err(NativeError::new(
                            codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                            "window observation is not unique for session",
                        ));
                    }
                    let bridge = self
                        .ownership
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .slot
                        .as_ref()
                        .map(|owned| Arc::clone(&owned.runtime))
                        .ok_or_else(|| {
                            NativeError::new(
                                codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                                "unix bridge v2 is required for physical_v2 writes",
                            )
                        })?;
                    let confirmed = bridge
                        .confirm_session_for(peer, &target.session_id, &target.directory)
                        .await?;
                    if confirmed.runtime != target.runtime || confirmed.location != target.directory
                    {
                        return Err(NativeError::new(
                            codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                            "bridge v2 confirmation mismatch",
                        ));
                    }
                    let tui_sha = super::macos_process::process_executable_sha256(tui_pid)
                        .ok_or_else(|| {
                            NativeError::new(
                                codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                                "tui executable sha256 unavailable",
                            )
                        })?;
                    let srv_sha = super::macos_process::process_executable_sha256(peer.pid)
                        .ok_or_else(|| {
                            NativeError::new(
                                codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                                "service executable sha256 unavailable",
                            )
                        })?;
                    let _ = (tui_sha, srv_sha);
                    // 同连接 acceptor 终验 + 重读 /api/info。
                    let mut conn = super::client::VerifiedHttpConnection::connect(peer).await?;
                    let mut info_url = resolved_desc.endpoint.clone();
                    info_url.set_path(INFO_PATH);
                    let req = reqwest::Client::builder()
                        .no_proxy()
                        .redirect(reqwest::redirect::Policy::none())
                        .build()
                        .map_err(|_| {
                            NativeError::new(
                                codes::OC_TRANSPORT_FAILED,
                                "build info request failed",
                            )
                        })?
                        .get(info_url)
                        .basic_auth("opencode", Some(&resolved_desc.password))
                        .header(reqwest::header::ACCEPT, "application/json")
                        .build()
                        .map_err(|_| {
                            NativeError::new(codes::OC_ENDPOINT_INVALID, "invalid info request")
                        })?;
                    let (status, bytes) = conn
                        .exchange_checked(
                            req,
                            std::time::Duration::from_secs(5),
                            super::client::MAX_RESPONSE_BYTES,
                            || Ok(()),
                        )
                        .await?;
                    if !(200..300).contains(&status) {
                        return Err(NativeError::new(codes::OC_HTTP_STATUS, "/api/info failed"));
                    }
                    let info: Value = serde_json::from_slice(&bytes).map_err(|_| {
                        NativeError::new(codes::OC_RESPONSE_INVALID, "invalid /api/info json")
                    })?;
                    super::discovery::verify_service_info(&info, &resolved_desc)?;
                    if super::macos_process::process_creation(peer.pid) != Some(peer.creation)
                        || super::macos_process::process_creation(tui_pid) != Some(tui_creation_us)
                    {
                        return Err(NativeError::new(
                            codes::OC_GENERATION_MISMATCH,
                            "process microsecond creation drifted during verification",
                        ));
                    }
                    let locked = super::binding_gate::LockedWindow {
                        pid: tui_pid,
                        started_at_ms: tui_started_ms,
                        boot: Some(tui_boot),
                    };
                    if require_current_window {
                        self.recheck_previewed_window(target, &locked)?;
                    } else {
                        self.reject_reloaded_window(target, Some(&locked))?;
                    }
                    return Ok(Some(locked));
                }
                super::macos_send::MacosTrackResolution::H02Legacy => {}
                super::macos_send::MacosTrackResolution::NoObservation => {
                    // 缺实时原窗证据不能仅凭持久 pin 触发旧回声探针。
                    if frozen_locked.is_some()
                        && (self.gate_locked_window)(&target.session_id).is_none()
                    {
                        return Err(NativeError::new(
                            codes::OC_BINDING_STALE,
                            "the original window is no longer observed",
                        ));
                    }
                    // 已存在持久化 `physical_v2` 记录的会话，观察瞬态过期/缺席时必须
                    // fail-closed 拒写，严禁隐式滑回旧 H02 路径。
                    let has_physical_v2 = self
                        .store
                        .with(|conn| -> rusqlite::Result<bool> {
                            let has_table = |name: &str| -> rusqlite::Result<bool> {
                                conn.query_row(
                                    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
                                    [name],
                                    |r| r.get(0),
                                )
                            };
                            let in_actions = if has_table("opencode_native_actions")? {
                                conn.query_row(
                                    "SELECT EXISTS(SELECT 1 FROM opencode_native_actions WHERE session_id=?1 AND attribution_track=?2)",
                                    rusqlite::params![
                                        target.session_id.as_str(),
                                        crate::database::dao::opencode_actions::ATTRIBUTION_TRACK_PHYSICAL_V2,
                                    ],
                                    |r| r.get(0),
                                )?
                            } else {
                                false
                            };
                            if in_actions {
                                return Ok(true);
                            }
                            if has_table("opencode_outbox")? {
                                conn.query_row(
                                    "SELECT EXISTS(SELECT 1 FROM opencode_outbox WHERE session_id=?1 AND attribution_track=?2)",
                                    rusqlite::params![
                                        target.session_id.as_str(),
                                        crate::database::dao::opencode_actions::ATTRIBUTION_TRACK_PHYSICAL_V2,
                                    ],
                                    |r| r.get(0),
                                )
                            } else {
                                Ok(false)
                            }
                        })
                        .unwrap_or(true);
                    if has_physical_v2 {
                        return Err(NativeError::new(
                            codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                            "physical_v2 observation unavailable",
                        ));
                    }
                }
            }
        }
        match self.binding_gate.as_ref() {
            Some(gate) => {
                // M2（复审「准入与实际回声分两次选窗」）：锁定窗口解析提到准入
                // 之前、**只解析一次**——语义准入（SHA 语义适用性）与回声门
                //（challenge/ack）共用同一窗口身份。无固定绑定时两次解析之间窗口
                // 世界可能变化（等待期间换窗），双选窗会让「准入所验的构建/身份」
                // 与「实际回声所用」不一致；单次解析后，解析窗口之外的世界变化由
                // 门内既有判据兜底：解析窗口的换代核对（进程存活/换代，探针前）、
                // 控制文件 expectBoot（插件代际）、ack pid 比对（他窗应答，探针
                // 轮内）与 ACK 后终验——判据零放宽。
                let locked_lookup = match lookup {
                    Some(lookup) => lookup,
                    None => self.locked_window_for_write(target),
                };
                let locked_window = locked_lookup(target.session_id.as_str());
                self.reject_reloaded_window(target, locked_window.as_ref())?;
                // N2 语义证据准入（写权链第一道）：当前构建/平台/启动形态组合不在
                // H02 已证登记表内（或锚定 TUI 身份/任一构建 SHA 取不到）→ 在探针
                // 创建或改写之前拒绝依赖该证明的新写（三零：零探针写、零动作行、
                // 零队列项）。已证组合继续逐动作走门内全套判据（准入不替代绑定
                // 核对/回声门/ACK 终验）；服务身份与代际证据仍先于本准入（前置链
                // 未倒转）。
                self.admit_semantic_evidence_for_window(&descriptor, locked_window.as_ref())?;
                let client = match client {
                    Some(c) => Arc::clone(c),
                    None => {
                        let source = self.source_for_session(&target.session_id).await?;
                        Arc::clone(&source.client)
                    }
                };
                // I4 前置：目标不可是探针会话（探针目标身份注册表）。
                if gate.is_probe_session(&target.session_id) {
                    return Err(NativeError::new(
                        codes::OC_GATE_PROBE_TARGET,
                        "the target session is the binding gate probe",
                    ));
                }
                if let Some(check) = probe {
                    check(
                        &descriptor,
                        locked_window.as_ref().ok_or_else(|| {
                            NativeError::new(
                                codes::OC_BINDING_STALE,
                                "original first-message window missing",
                            )
                        })?,
                    )?;
                }
                let transport = super::binding_gate::GateTransport::for_client(
                    Arc::clone(&client),
                    target.directory.clone(),
                );
                // 回声门消费**同一个**已解析窗口（同轮单一窗口身份）；门内判据
                // （存活/插件代际/实际连接）与 ACK 后终验不变。
                let (tui_pid, tui_started) = gate
                    .verify_with_locked(
                        &target.runtime,
                        &transport,
                        &target.directory,
                        locked_window.as_ref(),
                        &self.gate_tui_fact,
                        |locked, step| {
                            if step == super::binding_gate::ProbeStep::Acquired {
                                if require_current_window {
                                    self.recheck_previewed_window(target, locked)?;
                                } else {
                                    self.reject_reloaded_window(target, Some(locked))?;
                                }
                            }
                            if let Some(check) = probe {
                                check(&descriptor, locked)?;
                            }
                            Ok(())
                        },
                    )
                    .await?;
                let verified_window = locked_window.clone();
                // I1 ACK 后终验（次序 = 复审残余修正）：先做**最后一次网络等待**
                // （对实际写通道重读 `/api/info` 与代际锚互证——ACK 等待窗口内同端口
                // 换接收方时只有端点自报能分辨），**之后**再做进程代际终验——保证
                // 取得派发权前的最后一刻仍有「锁定 TUI 存活且同代际」的证据，
                // 覆盖「终验等待期间退出」的时序。
                let info = client.read_json(INFO_PATH, &[]).await?;
                super::discovery::verify_service_info(&info, &descriptor)?;
                self.reject_reloaded_window(target, verified_window.as_ref())?;
                if (self.gate_tui_fact)(tui_pid) != Some(tui_started) {
                    return Err(NativeError::new(
                        codes::OC_GATE_PID_UNVERIFIED,
                        "locked tui exited or regenerated after the ack",
                    ));
                }
                #[cfg(target_os = "macos")]
                if let Some(locked) = &verified_window {
                    self.verify_legacy_window_scope(target, locked)?;
                }
                Ok(verified_window)
            }
            // 门未装配（注入构造既有用例）：无 echo 证据，归属维持旧裁决
            //（测试逃逸 / 无条件拒）。给定了**实际写通道**时保留原 C1 复核（同端点
            // 换接收方只有端点自报能分辨）；未给定 client 的通用身份核对保持旧形态
            //（零额外 IO，认领/重入路径的原语义不变）。
            None => {
                self.reject_unproven_ownership()?;
                match client {
                    Some(c) => {
                        let info = c.read_json(INFO_PATH, &[]).await?;
                        super::discovery::verify_service_info(&info, &descriptor)?;
                        Ok(None)
                    }
                    None => Ok(None),
                }
            }
        }
    }

    /// 状态锁：缓存 poisoned 也继续用内部值——一次 panic 不能让整个 hub 永久不可用。
    fn state_lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 当前监听代际（只读快照；在途工作据此判断自己是否已过期）。
    fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    /// 代际守卫：不等于当前代际即视为旧监听的在途结果。
    fn ensure_epoch(&self, epoch: u64) -> Result<(), NativeError> {
        if self.epoch() == epoch {
            Ok(())
        } else {
            Err(detached())
        }
    }

    /// 监听停用/销毁的共用清理：代际前进（在状态锁内，保证与 source/pump 变更原子），
    /// 停上游、作废旧凭据、丢弃会话订阅。调用方决定是否永久置 stopped。
    fn detach(&self) {
        let mut state = self.state_lock();
        // 代际与状态在同一把锁内推进：ensure_pump/commit 看到的
        // epoch 与 source/pump 永远属于同一代，不出现「新代际 + 旧 source」。
        self.epoch.fetch_add(1, Ordering::SeqCst);
        self.observed_revisions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        if let Some(pump) = state.pump.take() {
            let _ = pump.cancel.send(true);
            if let Some(handle) = pump.handle {
                handle.abort();
            }
        }
        if let Some(source) = state.source.take() {
            // 旧凭据立即作废：pause/shutdown 后不允许任何残留路径再用它打服务。
            source.client.invalidate();
            state.source_revision = state.source_revision.wrapping_add(1);
        }
        state.sessions.clear();
        #[cfg(any(windows, target_os = "macos"))]
        state.windows_sources.clear();
    }

    fn ensure_live(&self) -> Result<(), NativeError> {
        if self.isolated_observation_unavailable() {
            return Err(NativeError::new(
                codes::OC_RUNTIME_UNVERIFIED,
                "isolated native backend is unavailable",
            ));
        }
        if self.stopped.load(Ordering::SeqCst) {
            Err(stopped())
        } else {
            Ok(())
        }
    }

    /// 当前代际的源：命中即复用；新代际则新建连接并重读契约。
    ///
    /// 会话感知：登记缺失（且仅缺失）时按目标会话回退**显式连接形态证据**
    /// （argv `--server`+`--session` + 进程事实 + 进程环境凭据，R0 §4d 单列）；
    /// 其余发现失败原样拒绝，不换证据源。
    async fn source_for_session(&self, session_id: &str) -> Result<Arc<Source>, NativeError> {
        self.source_for_session_pinned(session_id, None).await
    }

    async fn source_for_session_pinned(
        &self,
        session_id: &str,
        expected: Option<&NativeTarget>,
    ) -> Result<Arc<Source>, NativeError> {
        self.ensure_live()?;
        let epoch = self.epoch();
        let source_revision = self.state_lock().source_revision;
        if let Some(target) = expected {
            if target.session_id != session_id {
                return Err(NativeError::new(
                    codes::OC_BINDING_STALE,
                    "the fixed native target changed",
                ));
            }
            if let Some(cached) = self.current(&target.runtime) {
                if (self.process_fact)(target.runtime.pid) != Some(target.runtime.started_at_ms) {
                    return Err(NativeError::new(
                        codes::OC_RUNTIME_UNVERIFIED,
                        "the fixed native service process is unavailable",
                    ));
                }
                reverify_write_channel_identity(&cached).await?;
                self.ensure_epoch(epoch)?;
                if !self
                    .current(&target.runtime)
                    .is_some_and(|current| Arc::ptr_eq(&current, &cached))
                {
                    return Err(NativeError::new(
                        codes::OC_GENERATION_MISMATCH,
                        "native source changed during verification",
                    ));
                }
                return Ok(cached);
            }
            if self.state_lock().source.as_ref().is_some_and(|source| {
                source.descriptor.runtime != target.runtime || !source.client.is_invalidated()
            }) {
                return Err(NativeError::new(
                    codes::OC_BINDING_STALE,
                    "another native source is active",
                ));
            }
        }
        let descriptor = self.discover_for_session(session_id).await?;
        // 固定目标不能先安装新 source 再拒绝：那会清除原实例的监听和快照。
        if expected.is_some_and(|target| {
            target.runtime != descriptor.runtime || target.session_id != session_id
        }) {
            return Err(NativeError::new(
                codes::OC_BINDING_STALE,
                "the fixed native target changed",
            ));
        }
        if let Some(cached) = self.current(&descriptor.runtime) {
            if same_service_descriptor(&cached.descriptor, &descriptor) {
                return Ok(cached);
            }
        }
        let client = Arc::new(NativeClient::new(descriptor.clone())?);
        let openapi = client.read_json(OPENAPI_PATH, &[]).await?;
        // 能力表只承载结构性判定（路径/形状/决定词是否被契约支持）。写归属门是
        // 动态证据判定（R2 服务身份门），在 reserve/claim 前逐次核对，不在这里
        // 按任何静态归属状态预关写能力。
        let op_contract = super::contract::operation::evaluate_operation_contract(&openapi);
        self.install_guarded(
            Arc::new(Source {
                descriptor,
                client,
                capabilities: op_contract.operations,
                forms_readable: op_contract.forms_readable,
                permissions_readable: op_contract.permissions_readable,
                contract_attachments: op_contract.attachments,
                contract_steer: op_contract.steer,
                contract_sha256: super::client::contract_sha256(&openapi),
            }),
            epoch,
            Some(source_revision),
            expected.is_some(),
        )
    }

    // source 自己可能重发现同一服务；它的 epoch 不能替代调用方的监听代际。
    // 必须在最后一次 await 后复核，避免旧表单结果跨 pause/重连返回。
    #[cfg(test)]
    async fn source_for_epoch(
        &self,
        epoch: u64,
        session_id: &str,
    ) -> Result<Arc<Source>, NativeError> {
        let source = self.source_for_session(session_id).await?;
        self.ensure_epoch(epoch)?;
        Ok(source)
    }

    /// macOS 保留原发现顺序。Windows 先固定该会话窗口，再按活连接匹配凭据来源。
    async fn discover_for_session(
        &self,
        session_id: &str,
    ) -> Result<ServiceDescriptor, NativeError> {
        #[cfg(windows)]
        if self.binding_gate.is_some() {
            // 单槽路径没有 Windows 窗口关联，不得将窗口核对退化为裸 session id。
            return Err(windows_target_unverified());
        }
        #[cfg(target_os = "macos")]
        if self.binding_gate.is_some() {
            // 7B 双轨硬互斥：真实观察窗口先定 argv 与物理回环对端；managed+registered
            // 唯一走物理归属链（任一步失败直接拒写，绝不回退 discover_explicit_service）。
            let hint_pid = (self.gate_locked_window)(session_id).map(|w| w.pid);
            match super::macos_send::resolve_macos_window_track(
                &self.input,
                &|path| self.read_service_registration(path),
                &*self.process_fact,
                session_id,
                hint_pid,
            ) {
                super::macos_send::MacosTrackResolution::PhysicalV2 { descriptor, .. } => {
                    return Ok(*descriptor);
                }
                super::macos_send::MacosTrackResolution::ReadOnly(err) => {
                    return Err(err);
                }
                super::macos_send::MacosTrackResolution::H02Legacy => {
                    return self.discover_explicit_service(session_id).await;
                }
                super::macos_send::MacosTrackResolution::NoObservation => {}
            }
        }
        match discover(
            &self.input,
            &|path| self.read_service_registration(path),
            &*self.process_fact,
        ) {
            Ok(descriptor) => Ok(descriptor),
            Err(err) if err.code == codes::OC_SERVICE_NOT_REGISTERED => {
                self.discover_explicit_service(session_id).await
            }
            Err(err) => Err(err),
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    async fn read_discovered_info(
        descriptor: &ServiceDescriptor,
        peer: super::platform_target::VerifiedPeer,
        created: Option<(&ServiceDescriptor, u64)>,
    ) -> Result<Value, NativeError> {
        if let Some((original, creation)) = created {
            if !same_service_descriptor(original, descriptor)
                || descriptor.explicit
                || peer.creation != creation
                || peer.pid != original.runtime.pid
                || windows_socket_addr(&original.endpoint, peer.address.ip()) != Some(peer.address)
            {
                return Err(NativeError::new(
                    codes::OC_GENERATION_MISMATCH,
                    "the delivered OpenCode service changed before its first read",
                ));
            }
        }
        let client = NativeClient::new_windows_at(descriptor.clone(), peer)?;
        client.read_json(INFO_PATH, &[]).await
    }

    #[cfg(any(windows, target_os = "macos"))]
    async fn discover_windows_window(
        &self,
        session_id: &str,
        window: &super::binding_gate::LockedWindow,
    ) -> Result<
        (
            ServiceDescriptor,
            super::platform_target::VerifiedPeer,
            Value,
        ),
        NativeError,
    > {
        self.discover_windows_window_for(session_id, window, None)
            .await
    }

    #[cfg(any(windows, target_os = "macos"))]
    async fn discover_windows_window_for(
        &self,
        session_id: &str,
        window: &super::binding_gate::LockedWindow,
        created: Option<(&ServiceDescriptor, u64)>,
    ) -> Result<
        (
            ServiceDescriptor,
            super::platform_target::VerifiedPeer,
            Value,
        ),
        NativeError,
    > {
        #[cfg(target_os = "macos")]
        use super::platform_target::peer_reject_reason_word;
        use super::platform_target::{
            credential_source, established_service_peer_detailed, process_creation,
            CredentialSource, PeerSelectionOutcome, VerifiedPeer,
        };

        if self.isolated_observation_unavailable() {
            return Err(windows_target_unverified());
        }
        let tui_creation = process_creation(window.pid).ok_or_else(windows_target_unverified)?;
        let explicit = windows_explicit_endpoint(window.pid)?;
        let registered_hint = windows_registered_identity_hint(&self.input, &*self.process_fact);
        let explicit_hint = explicit.as_ref().and_then(|url| {
            windows_socket_addr(url, std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))
        });
        let selected =
            match established_service_peer_detailed(window.pid, registered_hint, explicit_hint) {
                PeerSelectionOutcome::Unique { peer: selected, .. } => selected,
                PeerSelectionOutcome::Rejected(reason) => {
                    #[cfg(target_os = "macos")]
                    return Err(NativeError::new(
                        codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                        &format!("tcp_peer_rejected:{}", peer_reject_reason_word(reason)),
                    ));
                    #[cfg(windows)]
                    {
                        let _ = reason;
                        return Err(windows_target_unverified());
                    }
                }
            };
        let actual = (selected.endpoint, selected.pid);
        let peer = VerifiedPeer {
            address: actual.0,
            pid: actual.1,
            creation: process_creation(actual.1).ok_or_else(windows_target_unverified)?,
        };
        // 登记/凭据可能属于旧服务，发现会在进入后续终验前失败。保留这一拍
        // 已证的唯一对端，仅在与当前读取原锚冲突时额外校验原窗代际和登记。
        #[cfg(target_os = "macos")]
        windows_projection::record_read_peer(session_id, window, tui_creation, peer, || {
            process_creation(window.pid) == Some(tui_creation)
                && self
                    .observed_window_for_pid(session_id, window.pid)
                    .as_ref()
                    == Some(window)
                && crate::monitor::opencode_observation::windows_registration_current(
                    &self.input.home,
                    window,
                )
        });
        let registered = windows_registered_for_peer(&self.input, &*self.process_fact, actual.0)?;
        let registered_identity = registered.as_ref().and_then(|descriptor| {
            windows_socket_addr(&descriptor.endpoint, actual.0.ip())
                .map(|addr| (addr, descriptor.runtime.pid))
        });
        let explicit_addr = explicit
            .as_ref()
            .map(|url| {
                windows_socket_addr(url, actual.0.ip()).ok_or_else(windows_target_unverified)
            })
            .transpose()?;
        let source = credential_source(actual, registered_identity, explicit_addr)
            .ok_or_else(windows_target_unverified)?;
        let still_current = || self.windows_window_observed(session_id, window, tui_creation, peer);
        if !still_current() {
            return Err(windows_target_unverified());
        }
        let mut descriptor = match source {
            CredentialSource::Registered => registered.ok_or_else(windows_target_unverified)?,
            CredentialSource::Explicit => {
                let endpoint = explicit.ok_or_else(windows_target_unverified)?;
                // 只查已匹配到该端点的窗口进程，优先级与上游显式客户端一致。
                let password = (self.explicit_env)(window.pid, "OPENCODE_PASSWORD")
                    .or_else(|| (self.explicit_env)(window.pid, "OPENCODE_SERVER_PASSWORD"))
                    .ok_or_else(windows_target_unverified)?;
                ServiceDescriptor {
                    runtime: RuntimeKey {
                        service_id: format!("explicit:{}", endpoint.origin().ascii_serialization()),
                        pid: peer.pid,
                        started_at_ms: (self.process_fact)(peer.pid)
                            .ok_or_else(windows_target_unverified)?,
                    },
                    endpoint,
                    password,
                    version: String::new(),
                    explicit: true,
                }
            }
        };
        if !still_current() {
            return Err(windows_target_unverified());
        }
        let info = Self::read_discovered_info(&descriptor, peer, created).await?;
        if descriptor.explicit {
            let (pid, version) =
                super::discovery::explicit_service_identity(&info, &descriptor.endpoint)?;
            if pid != peer.pid {
                return Err(windows_target_unverified());
            }
            descriptor.version = version;
        } else {
            super::discovery::verify_service_info(&info, &descriptor)?;
        }
        if !still_current() || !self.windows_descriptor_current(&descriptor, window.pid, Some(peer))
        {
            return Err(windows_target_unverified());
        }
        Ok((descriptor, peer, info))
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn windows_window_observed(
        &self,
        session_id: &str,
        window: &super::binding_gate::LockedWindow,
        tui_creation: u64,
        peer: super::platform_target::VerifiedPeer,
    ) -> bool {
        self.windows_window_peer_match(session_id, window, tui_creation, peer) == Some(true)
    }

    /// 只把唯一且已核验的不同对端判为 Some(false)。未解不能授权，也不证明已切换。
    #[cfg(any(windows, target_os = "macos"))]
    fn windows_window_peer_match(
        &self,
        session_id: &str,
        window: &super::binding_gate::LockedWindow,
        tui_creation: u64,
        peer: super::platform_target::VerifiedPeer,
    ) -> Option<bool> {
        use super::platform_target::{
            established_service_peer_detailed, process_creation, PeerSelectionOutcome,
        };
        use crate::monitor::opencode_observation::windows_registration_current;
        if self.isolated_observation_unavailable()
            || process_creation(window.pid) != Some(tui_creation)
            || self
                .observed_window_for_pid(session_id, window.pid)
                .as_ref()
                != Some(window)
            || !windows_registration_current(&self.input.home, window)
        {
            return None;
        }
        let before = process_creation(peer.pid);
        let PeerSelectionOutcome::Unique { peer: selected, .. } =
            established_service_peer_detailed(window.pid, Some((peer.address, peer.pid)), None)
        else {
            return None;
        };
        if process_creation(window.pid) != Some(tui_creation) {
            return None;
        }
        let actual = process_creation(selected.pid)?;
        if selected.pid != peer.pid || selected.endpoint != peer.address || actual != peer.creation
        {
            // 合成 PTY 在内核事实已取到、尚未交给调用方时切回原连接。
            #[cfg(all(test, target_os = "macos"))]
            if self.input.home.join("hold-peer-conflict").exists() {
                std::fs::write(self.input.home.join("peer-conflict"), "").unwrap();
                let start = std::time::Instant::now();
                while self.input.home.join("hold-peer-conflict").exists() {
                    assert!(start.elapsed() < std::time::Duration::from_secs(10));
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
            #[cfg(target_os = "macos")]
            windows_projection::record_read_peer(
                session_id,
                window,
                tui_creation,
                super::platform_target::VerifiedPeer {
                    pid: selected.pid,
                    address: selected.endpoint,
                    creation: actual,
                },
                || true,
            );
            return Some(false);
        }
        (before == Some(peer.creation)).then_some(true)
    }

    /// 显式形态服务发现（R0 §4d）：**客户端证据**（argv 端点 + 客户端环境凭据）与
    /// **接收服务代际**分别建模。服务身份锚取自 argv 指认端点的 `/api/info`
    /// （服务自身 pid/version/urls，凭据核对内含于该读），服务 pid 再经进程事实
    /// 取启动时间；**客户端 PID 绝不进入服务 RuntimeKey**（TUI 与服务是两个进程）。
    async fn discover_explicit_service(
        &self,
        session_id: &str,
    ) -> Result<ServiceDescriptor, NativeError> {
        let evidence = super::discovery::discover_explicit_client(
            session_id,
            &*self.explicit_scan,
            &*self.explicit_env,
        )?;
        let info = self
            .fetch_explicit_service_info(&evidence.endpoint, &evidence.password)
            .await?;
        let (service_pid, version) =
            super::discovery::explicit_service_identity(&info, &evidence.endpoint)?;
        let started_at_ms = (self.process_fact)(service_pid).ok_or_else(|| {
            NativeError::new(
                codes::OC_RUNTIME_UNVERIFIED,
                "explicit opencode service process start time is unavailable",
            )
        })?;
        // 代际锚的稳定串：as_str()（scheme+host+port+规范化路径）；显式形态无登记 id。
        let service_id = format!(
            "explicit:{}",
            evidence.endpoint.as_str().trim_end_matches('/')
        );
        Ok(ServiceDescriptor {
            runtime: RuntimeKey {
                service_id,
                pid: service_pid,
                started_at_ms,
            },
            endpoint: evidence.endpoint,
            password: evidence.password,
            version,
            explicit: true,
        })
    }

    /// 取显式端点的服务 `/api/info`（生产实现含阻塞 HTTP，放 blocking 池执行）。
    async fn fetch_explicit_service_info(
        &self,
        endpoint: &reqwest::Url,
        password: &str,
    ) -> Result<Value, NativeError> {
        let fetch = Arc::clone(&self.explicit_info);
        let endpoint = endpoint.clone();
        let password = password.to_string();
        tokio::task::spawn_blocking(move || (fetch)(endpoint, password))
            .await
            .map_err(|_| {
                NativeError::new(
                    codes::OC_TRANSPORT_FAILED,
                    "explicit opencode service info task failed",
                )
            })?
    }

    /// 候选预览（只读，零状态副作用）：发现 → **独立临时连接** GET → `bind_session` → 进程事实。
    /// 不安装 source、不作废旧连接、不清快照、不写路由行。
    async fn preview_candidate(
        &self,
        session: &Session,
        device_id: &str,
    ) -> Result<CandidatePreview, NativeError> {
        self.ensure_live()?;
        let epoch = self.epoch();
        let descriptor = self.discover_for_session(&session.id).await?;
        // 恒用独立临时连接：预览读到的 401 只作废临时对象。复用在册连接会让一次
        // 失败的预览把原连接置为 invalid（401 作废不受状态锁保护），破坏零副作用。
        let client = Arc::new(NativeClient::new(descriptor.clone())?);
        let info = client.read_json(INFO_PATH, &[]).await?;
        let session_path = format!("/api/session/{}", segment(&session.id)?);
        let native = client.read_json(&session_path, &[]).await?;
        let target = bind_session(session, &descriptor, &info, &native)?;
        if (self.process_fact)(target.runtime.pid) != Some(target.runtime.started_at_ms) {
            return Err(NativeError::new(
                codes::OC_RUNTIME_UNVERIFIED,
                "native candidate process is unavailable",
            ));
        }
        let binding_token = self.binding_token(&target);
        // 预览令牌必须一次性、不可预测：稳定 binding token 做键会让多设备互相覆盖，
        // 也会让过期 token 被同设备重刷续期。
        let preview_token = {
            let mut bytes = [0u8; 16];
            rand::fill(&mut bytes);
            bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        };
        let ttl_ms = self.candidate_preview_ttl();
        let expires_at =
            std::time::Instant::now() + std::time::Duration::from_millis(ttl_ms as u64);
        {
            let mut pins = self
                .candidate_pins
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            pins.retain(|_, pin| pin.expires_at > std::time::Instant::now());
            pins.insert(
                preview_token.clone(),
                CandidatePin {
                    session_id: session.id.clone(),
                    device_id: device_id.to_string(),
                    window: self.preview_window(&target),
                    target: target.clone(),
                    descriptor,
                    epoch,
                    expires_at,
                },
            );
        }
        self.ensure_epoch(epoch)?;
        Ok(CandidatePreview {
            target,
            binding_token,
            preview_token,
            expires_at_ms: chrono::Utc::now().timestamp_millis() + ttl_ms,
        })
    }

    /// 取预览凭据：同设备、同会话、同监听代际且未过期才有效；否则保守拒绝（零变更）。
    fn candidate_pin(
        &self,
        token: &str,
        device_id: &str,
        session_id: &str,
        epoch: u64,
    ) -> Result<
        (
            NativeTarget,
            ServiceDescriptor,
            Option<super::binding_gate::LockedWindow>,
        ),
        NativeError,
    > {
        let mut pins = self
            .candidate_pins
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        pins.retain(|_, pin| pin.expires_at > std::time::Instant::now());
        let pin = pins.get(token).ok_or_else(|| {
            NativeError::new(
                codes::OC_BINDING_STALE,
                "the previewed native candidate is missing or expired",
            )
        })?;
        if pin.device_id != device_id || pin.session_id != session_id || pin.epoch != epoch {
            return Err(NativeError::new(
                codes::OC_BINDING_STALE,
                "the previewed native candidate belongs to another device or generation",
            ));
        }
        Ok((
            pin.target.clone(),
            pin.descriptor.clone(),
            pin.window.clone(),
        ))
    }

    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    fn candidate_preview_ttl(&self) -> i64 {
        use std::sync::atomic::Ordering;
        self.candidate_preview_ttl_ms.load(Ordering::SeqCst)
    }

    #[cfg(not(any(test, feature = "opencode-coordinator-tests")))]
    fn candidate_preview_ttl(&self) -> i64 {
        CANDIDATE_PREVIEW_TTL_MS
    }

    /// 仅协调器测试：缩短预览 TTL，避免过期用例真实等待。
    #[cfg(any(test, feature = "opencode-coordinator-tests"))]
    pub fn set_candidate_preview_ttl_ms_for_tests(&self, ttl_ms: i64) {
        use std::sync::atomic::Ordering;
        self.candidate_preview_ttl_ms
            .store(ttl_ms, Ordering::SeqCst);
    }

    fn current(&self, runtime: &RuntimeKey) -> Option<Arc<Source>> {
        let state = self.state_lock();
        match &state.source {
            Some(source)
                if &source.descriptor.runtime == runtime && !source.client.is_invalidated() =>
            {
                Some(Arc::clone(source))
            }
            _ => None,
        }
    }

    /// 安装（或发现已有）本代际的源；换代际时作废旧连接、停旧上游、清投影缓存。
    ///
    /// 复用条件必须同时满足「同代际」与「未被作废」：401 之后 `current` 已经拒用旧源，
    /// 若这里只比 `RuntimeKey`，就会把刚作废的同代际源再还回去，形成
    /// 「每次 view 读一次 /openapi.json 然后立刻 OC_UNAUTHORIZED」的死循环。
    ///
    /// `epoch` 是调用方开始发现时的监听代际：pause/shutdown 之后才完成的发现不得
    /// 安装进新监听（否则旧 view 的迟到结果会换掉新 source）。
    #[cfg(test)]
    fn install(&self, source: Arc<Source>, epoch: u64) -> Result<Arc<Source>, NativeError> {
        self.install_guarded(source, epoch, None, false)
    }

    fn install_guarded(
        &self,
        source: Arc<Source>,
        epoch: u64,
        expected_revision: Option<u64>,
        pinned: bool,
    ) -> Result<Arc<Source>, NativeError> {
        let mut state = self.state_lock();
        if self.epoch() != epoch {
            source.client.invalidate();
            return Err(detached());
        }
        // 并发发现同一完整服务时复用胜出的连接；不同端点或凭据不能只凭 PID 复用。
        if let Some(existing) = &state.source {
            // 同一连接对象（重入复用/重复安装）：已作废的连接不能当安装成功返回，
            // 交由调用方按 stale 记录并留给后续读取惰性重装；未作废则幂等返回。
            if Arc::ptr_eq(&existing.client, &source.client) {
                if source.client.is_invalidated() {
                    return Err(NativeError::new(
                        codes::OC_BINDING_STALE,
                        "native source invalidated before installation",
                    ));
                }
                return Ok(Arc::clone(existing));
            }
            if same_service_descriptor(&existing.descriptor, &source.descriptor)
                && !existing.client.is_invalidated()
            {
                source.client.invalidate();
                return Ok(Arc::clone(existing));
            }
        }
        let revision_changed =
            expected_revision.is_some_and(|revision| revision != state.source_revision);
        let fixed_conflict = pinned
            && state.source.as_ref().is_some_and(|existing| {
                !same_service_descriptor(&existing.descriptor, &source.descriptor)
                    || !existing.client.is_invalidated()
            });
        if revision_changed || fixed_conflict {
            source.client.invalidate();
            return Err(NativeError::new(
                codes::OC_BINDING_STALE,
                "native source changed before installation",
            ));
        }
        if let Some(existing) = &state.source {
            existing.client.invalidate();
        }
        if let Some(pump) = state.pump.take() {
            // 只发取消：本函数可能正跑在该 pump 的重建里，abort 会打断自己。
            let _ = pump.cancel.send(true);
        }
        for entry in state.sessions.values_mut() {
            entry.snapshot = None;
        }
        state.source = Some(Arc::clone(&source));
        state.source_revision = state.source_revision.wrapping_add(1);
        Ok(source)
    }

    /// 一次完整只读重建（不发布）：所有读都走唯一 HTTP 通道。
    ///
    /// 逐能力设门：`evaluate_contract` 关掉的操作（缺路径/缺形状/未知词）只让**那一段**
    /// 返回空，其余段照常读——计划要求「缺能力仅限制对应操作」，不得连坐整份视图。
    async fn refresh(&self, session: &Session) -> Result<Snapshot, NativeError> {
        self.refresh_pinned(session, None).await
    }

    async fn refresh_pinned(
        &self,
        session: &Session,
        expected: Option<&NativeTarget>,
    ) -> Result<Snapshot, NativeError> {
        let raw = self.refresh_raw_pinned(session, expected).await?;
        Ok(Self::snapshot_from_raw(raw))
    }

    fn snapshot_from_raw(raw: RawSnapshot) -> Snapshot {
        Snapshot {
            #[cfg(any(windows, target_os = "macos"))]
            summary_state: summary_state(
                raw.summary_valid
                    && raw.messages_unavailable.is_none()
                    && capability_allowed(&raw.capabilities, NativeOperationId::ReadMessages),
                raw.complete,
                &raw.records,
                &raw.messages,
            ),
            native_busy: raw.native_busy,
            native_idle: raw.native_idle,
            native_agent: raw.native_agent,
            source_client: raw.source_client,
            #[cfg(any(windows, target_os = "macos"))]
            native_title: raw.native_title,
            #[cfg(any(windows, target_os = "macos"))]
            native_updated_at_ms: raw.native_updated_at_ms,
            message_ids: raw.message_ids,
            tool_call_ids: raw.tool_call_ids,
            question_answers: raw.question_answers,
            session: raw.session,
            target: raw.target,
            capabilities: raw.capabilities,
            contract_attachments: raw.contract_attachments,
            contract_steer: raw.contract_steer,
            contract_sha256: raw.contract_sha256,
            #[cfg(any(windows, target_os = "macos"))]
            local_queue_admission: raw.local_queue_admission,
            messages: raw.messages,
            files: raw.files,
            complete: raw.complete,
            partial_reason: raw.partial_reason,
            pending: raw.pending,
            pending_unavailable: raw.pending_unavailable,
            forms_unavailable: raw.forms_unavailable,
            permissions_unavailable: raw.permissions_unavailable,
            messages_unavailable: raw.messages_unavailable,
            inbox_unavailable: raw.inbox_unavailable,
            agents_unavailable: raw.agents_unavailable,
            inbox: raw.inbox,
            runtime_state: raw.runtime_state,
            service_url: raw.service_url,
            permission_rules: raw.permission_rules,
            permission_rules_known: raw.permission_rules_known,
            model: raw.model,
            binding_token: raw.binding_token,
        }
    }

    /// 一次完整只读重建的原始产物（保留消息的原生 `id`）。仅测试消费；
    /// 生产确认链路已改为临时来源读取。
    #[cfg(test)]
    async fn refresh_raw(&self, session: &Session) -> Result<RawSnapshot, NativeError> {
        self.refresh_raw_pinned(session, None).await
    }

    async fn refresh_raw_pinned(
        &self,
        session: &Session,
        expected: Option<&NativeTarget>,
    ) -> Result<RawSnapshot, NativeError> {
        if let Some(target) = expected {
            if std::path::Path::new(&session.project_path)
                .canonicalize()
                .is_ok_and(|directory| directory != target.directory)
            {
                return Err(NativeError::new(
                    codes::OC_BINDING_STALE,
                    "the fixed native target changed",
                ));
            }
        }
        let source = self
            .source_for_session_pinned(&session.id, expected)
            .await?;
        self.refresh_raw_from_source(session, expected, source, None)
            .await
    }

    async fn refresh_raw_from_source(
        &self,
        session: &Session,
        expected: Option<&NativeTarget>,
        source: Arc<Source>,
        binding_scope: Option<&str>,
    ) -> Result<RawSnapshot, NativeError> {
        self.refresh_raw_from_source_checked(
            session,
            expected,
            source,
            binding_scope,
            |_, _| Ok(()),
        )
        .await
    }

    async fn refresh_raw_from_source_checked(
        &self,
        session: &Session,
        expected: Option<&NativeTarget>,
        source: Arc<Source>,
        binding_scope: Option<&str>,
        check_session: impl Fn(&Value, bool) -> Result<(), NativeError>,
    ) -> Result<RawSnapshot, NativeError> {
        if expected.is_some_and(|target| {
            target.runtime != source.descriptor.runtime || target.session_id != session.id
        }) {
            return Err(NativeError::new(
                codes::OC_BINDING_STALE,
                "the fixed native target changed",
            ));
        }
        let info = source.client.read_json(INFO_PATH, &[]).await?;
        let session_path = format!("/api/session/{}", segment(&session.id)?);
        let native = source.client.read_json(&session_path, &[]).await?;
        // 会话绑定可能先因位置不同失败。原窗核对必须在该错误返回前得到同一条服务事实。
        let bound = bind_session(session, &source.descriptor, &info, &native);
        if bound.is_ok()
            || bound.as_ref().is_err_and(|error| {
                matches!(
                    error.code.as_str(),
                    codes::OC_DIRECTORY_MISMATCH | codes::OC_DIRECTORY_UNRESOLVED
                )
            })
        {
            let directory_changed = match &bound {
                Ok(actual) => expected.is_some_and(|old| old.directory != actual.directory),
                Err(error) => error.code == codes::OC_DIRECTORY_MISMATCH,
            };
            check_session(
                native
                    .get("data")
                    .filter(|v| v.is_object())
                    .unwrap_or(&native),
                directory_changed,
            )?;
        }
        let target = bound?;
        let project_id = native
            .get("data")
            .filter(|value| value.is_object())
            .unwrap_or(&native)
            .get("projectID")
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty());
        // 协调器的模拟服务也返回正式 location。跨平台测试须核对原目录，
        // 否则撤回在写前即被拒绝，永久审批也无法读取保存规则。
        #[cfg(any(test, feature = "opencode-coordinator-tests"))]
        let simulated = self.coordinator_test_only;
        #[cfg(not(any(test, feature = "opencode-coordinator-tests")))]
        let simulated = false;
        let native_scope = if cfg!(any(windows, target_os = "macos")) || simulated {
            native
                .get("data")
                .filter(|data| data.is_object())
                .unwrap_or(&native)
                .pointer("/location/directory")
                .and_then(Value::as_str)
        } else {
            None
        };
        // 卡片来自原会话行。相同物理目录不代表同一个 OpenCode 位置。
        // 这是**会话绑定**层：失败即整包拒绝，不给任何正文。
        if binding_scope.is_some() {
            require_native_directory(&session.project_path, native_scope)?;
        }
        if expected.is_some_and(|expected| expected != &target) {
            return Err(NativeError::new(
                codes::OC_BINDING_STALE,
                "the fixed native target changed",
            ));
        }
        let (permission_rules, permission_rules_known) = permission_rules_from(&native);
        let model = session_model_from(&native);
        let capabilities = &source.capabilities;
        let mut messages_unavailable = None;
        // 展示分页仍按原契约整体报错。撤回反证逐页留在调用者，后页错误不能抹掉前页事实。
        let mut retract = RetractRead::default();
        let (records, complete, oversize_stopped, ambiguous_first_ids, page_evidence) =
            if capability_allowed(capabilities, NativeOperationId::ReadMessages) {
                match read_projection_records(
                    &source.client,
                    &target,
                    &mut retract,
                    binding_scope.is_some() && !source.descriptor.explicit,
                )
                .await
                {
                    Ok(result) => result,
                    Err(error)
                        if is_session_binding_failure(&error)
                            || error.code == codes::OC_DIRECTORY_MISMATCH =>
                    {
                        return Err(error)
                    }
                    Err(error) => {
                        messages_unavailable = Some(error.code);
                        (Vec::new(), false, false, HashSet::new(), Default::default())
                    }
                }
            } else {
                // 关掉只读消息：不给历史，也不声称「读完整」（不可作投递证据）。
                (Vec::new(), false, false, HashSet::new(), Default::default())
            };
        // D-N5-4：超限终止是可归因事实，与预算耗尽等其它部分原因如实区分。
        let partial_reason = if oversize_stopped {
            Some(codes::OC_RESPONSE_TOO_LARGE.to_owned())
        } else {
            None
        };
        let activity = super::actions::session_activity_for_write(&native, &session.id);
        // 正式活动戳优先于可能滞后的最后一条消息。这里只判当前忙闲，
        // 不生成自然结束记录，队列仍按原回合的正式终态证据决定能否续派。
        let runtime_state = match activity {
            Ok(true) => "running".to_owned(),
            Ok(false) => {
                let state = runtime_state(&records);
                if state.starts_with("idle:") {
                    state
                } else {
                    "idle".to_owned()
                }
            }
            Err(_) if messages_unavailable.is_some() => "unknown".to_owned(),
            Err(_)
                if complete
                    && records.is_empty()
                    && super::actions::is_session_time_unstarted(&native, &session.id) =>
            {
                "idle".to_owned()
            }
            Err(_) => runtime_state(&records),
        };
        #[cfg(target_os = "macos")]
        let initial_mode = if binding_scope.is_some()
            && !source.descriptor.explicit
            && page_evidence.strict_tail
            && complete
            && !records.is_empty()
            && activity.is_err()
            && capability_allowed(capabilities, NativeOperationId::ReadAgents)
        {
            if let Some(read) =
                initial_mode::readback(&source.client, &target, &native, &records, None).await
            {
                let after = &read.after;
                let moved = after["id"] == session.id
                    && (after["projectID"]
                        .as_str()
                        .filter(|id| !id.trim().is_empty())
                        .is_some_and(|id| project_id.is_some_and(|p| p != id))
                        || after["location"]["directory"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .is_some_and(|loc| {
                                Some(loc) != native_scope
                                    || Path::new(loc)
                                        .canonicalize()
                                        .is_ok_and(|d| d != target.directory)
                            }));
                check_session(after, moved)?;
                if moved {
                    return Err(session_binding_mismatch_for_children());
                }
                read.proof
            } else {
                None
            }
        } else {
            None
        };
        #[cfg(target_os = "macos")]
        let runtime_state = if initial_mode.is_some() {
            "idle".to_owned()
        } else {
            runtime_state
        };
        let scoped_binding =
            binding_scope
                .zip(native_scope)
                .map(|(scope, location)| match project_id {
                    Some(project_id) => format!("{scope}\0{location}\0{project_id}"),
                    None => format!("{scope}\0{location}"),
                });
        let binding_token = self.binding_token_with_scope(&target, scoped_binding.as_deref());
        // R5c：消息与附件同源产出；异常 files 形态只影响附件条目，不影响消息投影。
        let projection = project_records_with_seq(&records)?;
        let files = project_attachments(&records, &projection, Some(&target));
        // **分级降级（Task 1）**：正文与工具结果已经读到并可信。待处理列表读失败
        // 时只把这一块标记为不可用，绝不因此丢掉整份投影——旧实现用 `?` 把一次
        // 列表读失败升级成整包失败，用户就只能看到「目录不匹配」，正文与工具结果
        // 一起消失（R1 的直接表现）。
        let mut forms_unavailable = None;
        let mut permissions_unavailable = None;
        let mut permissions_trusted = false;
        let mut pending = Vec::new();
        // 两份列表独立取证。只有需要两路都可信的动作才使用聚合 ReadPending。
        if source.forms_readable {
            match read_forms(&source.client, &target, &binding_token, native_scope).await {
                Ok((forms, trusted)) => {
                    pending.extend(forms);
                    if !trusted {
                        forms_unavailable = Some(codes::OC_DIRECTORY_MISMATCH.to_owned());
                    }
                }
                Err(error) if is_session_binding_failure(&error) => return Err(error),
                Err(error) => forms_unavailable = Some(error.code),
            }
        } else {
            forms_unavailable = Some(codes::OC_CONTRACT_MISSING.to_owned());
        }
        if source.permissions_readable {
            match read_permissions(
                &source.client,
                &target,
                &binding_token,
                capabilities,
                native_scope,
                project_id,
            )
            .await
            {
                Ok((permissions, trusted)) => {
                    pending.extend(permissions);
                    permissions_trusted = trusted;
                    if !trusted {
                        permissions_unavailable = Some(codes::OC_DIRECTORY_MISMATCH.to_owned());
                    }
                }
                Err(error) if is_session_binding_failure(&error) => return Err(error),
                Err(error) => permissions_unavailable = Some(error.code),
            }
        } else {
            permissions_unavailable = Some(codes::OC_CONTRACT_MISSING.to_owned());
        }
        let pending_unavailable = forms_unavailable
            .clone()
            .or_else(|| permissions_unavailable.clone());
        let mut inbox_unavailable = None;
        retract.valid &= capability_allowed(capabilities, NativeOperationId::ReadInbox);
        let inbox = if capability_allowed(capabilities, NativeOperationId::ReadInbox) {
            // 空会话必须同时是首个空页、合法尾游标和可信会话。普通回合不以历史完整性为准入条件。
            let empty = complete && records.is_empty() && page_evidence.summary_valid;
            let turn = if messages_unavailable.is_none() {
                inbox_turn_revision(&native, &target.session_id, empty)
            } else {
                None
            };
            retract.valid &= turn.is_some() && !oversize_stopped;
            match read_inbox(
                &source.client,
                &target,
                &records,
                turn.as_deref(),
                &mut retract,
            )
            .await
            {
                Ok(items) => items,
                Err(error)
                    if is_session_binding_failure(&error)
                        || error.code == codes::OC_DIRECTORY_MISMATCH =>
                {
                    return Err(error)
                }
                Err(error) => {
                    inbox_unavailable = Some(error.code);
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        let agents_unavailable = None;
        let mut capabilities = source.capabilities.clone();
        restrict_unknown_rules(&mut capabilities, permission_rules_known);
        Ok(RawSnapshot {
            retract,
            #[cfg(any(windows, target_os = "macos"))]
            summary_valid: page_evidence.summary_valid,
            #[cfg(target_os = "macos")]
            creation: super::lifecycle::location::CreationObservation::capture(
                native.get("data").unwrap_or(&native),
            ),
            #[cfg(target_os = "macos")]
            initial_mode,
            native_busy: super::actions::session_busy_stamp(&native),
            native_idle: activity.is_ok().then_some(&native).and_then(|native| {
                native
                    .get("data")
                    .unwrap_or(native)
                    .pointer("/time/idle")
                    .and_then(Value::as_i64)
            }),
            // 只比较正式会话模式，消息里的 agent 表示历史回合，不能代替当前设置。
            native_agent: session_agent(native.get("data").unwrap_or(&native), None)
                .ok()
                .flatten(),
            native_directory: native_scope.map(str::to_owned),
            native_project_id: project_id.map(str::to_owned),
            source_client: Arc::clone(&source.client),
            #[cfg(any(windows, target_os = "macos"))]
            native_title: native
                .get("data")
                .filter(|v| v.is_object())
                .unwrap_or(&native)
                .get("title")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned),
            #[cfg(any(windows, target_os = "macos"))]
            native_updated_at_ms: native
                .get("data")
                .filter(|v| v.is_object())
                .unwrap_or(&native)
                .pointer("/time/updated")
                .and_then(Value::as_i64),
            pending_unavailable,
            forms_unavailable,
            permissions_unavailable,
            messages_unavailable,
            inbox_unavailable,
            agents_unavailable,
            message_ids: projection.message_ids,
            tool_call_ids: projection.tool_call_ids,
            question_answers: projection.question_answers,
            session: session.clone(),
            target,
            capabilities,
            contract_attachments: source.contract_attachments,
            contract_steer: source.contract_steer,
            contract_sha256: source.contract_sha256.clone(),
            #[cfg(any(windows, target_os = "macos"))]
            local_queue_admission: None,
            records,
            ambiguous_first_ids,
            messages: projection.messages,
            files,
            complete,
            partial_reason,
            pending,
            permissions_trusted,
            inbox,
            runtime_state,
            service_url: source.descriptor.endpoint.to_string(),
            permission_rules,
            permission_rules_known,
            model,
            binding_token,
        })
    }

    /// 发布一次重建：修订号单调递增，watch 只收到这个数。
    ///
    /// `epoch` 是本次重建开始时所属的监听代际；pause/shutdown 之后旧代际的结果
    /// 一律拒绝（包括 pump 在取消前已经读完的那一份），不推进新监听的修订号。
    /// `binding_required` 由调用方按 R2 服务身份核验结果给出（快照构建成功只证明
    /// 发现链成立；多 service 冲突 / 两次读取间的代际漂移仍会拒绝新写）。
    fn commit(
        &self,
        snapshot: Snapshot,
        epoch: u64,
        publish_even_if_unchanged: bool,
        binding_required: bool,
    ) -> Result<PublicNativeView, NativeError> {
        self.ensure_live()?;
        let desktop_bound =
            desktop_client_bound(&snapshot.target.session_id, &snapshot.service_url);
        let snapshot = Arc::new(snapshot);
        let mut state = self.state_lock();
        if self.epoch() != epoch {
            return Err(detached());
        }
        // source 与投影在同一状态锁下比较，迟到的旧代际不得覆盖新视图。
        if !state.source.as_ref().is_some_and(|source| {
            source.descriptor.runtime == snapshot.target.runtime
                && Arc::ptr_eq(&source.client, &snapshot.source_client)
                && !source.client.is_invalidated()
        }) {
            return Err(NativeError::new(
                codes::OC_GENERATION_MISMATCH,
                "native source changed during projection",
            ));
        }
        Ok(Self::publish_locked(
            &mut state,
            snapshot,
            publish_even_if_unchanged,
            binding_required,
            desktop_bound,
        ))
    }

    /// 调用方已持有状态锁并完成代际校验；发布过程不再执行可失败的业务操作。
    fn publish_locked(
        state: &mut State,
        snapshot: Arc<Snapshot>,
        publish_even_if_unchanged: bool,
        binding_required: bool,
        desktop_bound: bool,
    ) -> PublicNativeView {
        let entry = state
            .sessions
            .entry(snapshot.target.session_id.clone())
            .or_insert_with(Entry::new);
        Self::publish_entry(
            entry,
            snapshot,
            publish_even_if_unchanged,
            binding_required,
            desktop_bound,
        )
    }

    fn publish_entry(
        entry: &mut Entry,
        snapshot: Arc<Snapshot>,
        publish_even_if_unchanged: bool,
        binding_required: bool,
        desktop_bound: bool,
    ) -> PublicNativeView {
        entry.selected_target = Some(snapshot.target.clone());
        let mut selected_session = snapshot.session.clone();
        selected_session.title = None;
        selected_session.git_branch = None;
        selected_session.github_url = None;
        selected_session.last_message = None;
        selected_session.last_message_role = None;
        entry.selected_session = Some(selected_session);
        // 修订 = **视图内容**的版本，不是“读了一次”的计数。纯 HTTP 读取若内容
        // 未变就不能发布新 revision：否则两个只读客户端会互相把对方的读取当成
        // “变更”，形成 SSE→GET→SSE 的持续重读（C1 的根因）。
        let unchanged = entry.snapshot.as_ref().is_some_and(|prev| {
            let unchanged = prev.capabilities == snapshot.capabilities
                && prev.messages == snapshot.messages
                && prev.message_ids == snapshot.message_ids
                && prev.files == snapshot.files
                && prev.complete == snapshot.complete
                && prev.pending == snapshot.pending
                && prev.forms_unavailable == snapshot.forms_unavailable
                && prev.permissions_unavailable == snapshot.permissions_unavailable
                && prev.messages_unavailable == snapshot.messages_unavailable
                && prev.inbox_unavailable == snapshot.inbox_unavailable
                && prev.agents_unavailable == snapshot.agents_unavailable
                && prev.inbox == snapshot.inbox
                && prev.contract_sha256 == snapshot.contract_sha256
                && prev.permission_rules_known == snapshot.permission_rules_known
                && prev.permission_rules == snapshot.permission_rules
                && prev.native_idle == snapshot.native_idle
                && prev.native_busy == snapshot.native_busy
                && prev.native_agent == snapshot.native_agent
                && prev.runtime_state == snapshot.runtime_state
                && prev.binding_token == snapshot.binding_token;
            // Windows 的标题/更新时间不参与消息投影，但它们是看板与详情顶栏的
            // 可见内容：标题改名或会话 time.updated 前进都必须发布新 revision，
            // 否则首次读之后的改名会被去重吞掉（详情页永远停在旧标题）。
            #[cfg(windows)]
            let unchanged = unchanged
                && prev.native_title == snapshot.native_title
                && prev.native_updated_at_ms == snapshot.native_updated_at_ms;
            unchanged
        });
        let revision = if unchanged && !publish_even_if_unchanged {
            entry.revision
        } else {
            entry.revision += 1;
            entry.snapshot = Some(Arc::clone(&snapshot));
            let revision = entry.revision;
            entry.tx.send_replace(revision);
            revision
        };
        let mut effective_capabilities = snapshot.capabilities.clone();
        // 逐窗读可能重新叠加了最新契约，发布决定词前再与动态授权取交集。
        restrict_unknown_rules(&mut effective_capabilities, snapshot.permission_rules_known);
        if binding_required {
            for operation in [
                NativeOperationId::Send,
                NativeOperationId::Retract,
                NativeOperationId::PromoteInbox,
                NativeOperationId::PermissionOnce,
                NativeOperationId::PermissionReject,
                NativeOperationId::PermissionAlways,
                NativeOperationId::AnswerGroup,
                NativeOperationId::StopSession,
                NativeOperationId::SetAgent,
            ] {
                if let Some(capability) = effective_capabilities.get_mut(&operation) {
                    capability.allowed = false;
                    capability.reason_code =
                        Some(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED.to_owned());
                }
            }
        }
        // pending 任一列表读失败时，阻断依赖 pending 终验的新发送（但不影响已核验的另一列表与绑定态）。
        if let Some(pending_err) = snapshot
            .forms_unavailable
            .as_deref()
            .or(snapshot.permissions_unavailable.as_deref())
            .or_else(|| {
                (!snapshot.pending.is_empty()).then_some(super::actions::action_codes::STATE)
            })
        {
            if let Some(capability) = effective_capabilities.get_mut(&NativeOperationId::Send) {
                if capability.allowed {
                    capability.allowed = false;
                    capability.reason_code = Some(pending_err.to_owned());
                }
            }
        }
        if let Some(forms_err) = snapshot.forms_unavailable.as_deref() {
            if let Some(capability) =
                effective_capabilities.get_mut(&NativeOperationId::AnswerGroup)
            {
                if capability.allowed {
                    capability.allowed = false;
                    capability.reason_code = Some(forms_err.to_owned());
                }
            }
        }
        if let Some(perm_err) = snapshot.permissions_unavailable.as_deref() {
            for op in [
                NativeOperationId::PermissionOnce,
                NativeOperationId::PermissionReject,
                NativeOperationId::PermissionAlways,
            ] {
                if let Some(capability) = effective_capabilities.get_mut(&op) {
                    if capability.allowed {
                        capability.allowed = false;
                        capability.reason_code = Some(perm_err.to_owned());
                    }
                }
            }
        }
        // D24（2026-12-25 用户裁决）：未取得可靠、终端可见且真正生效的原生 steer
        // 语义证据前，收紧 PromoteInbox 能力（保留既有更具体的拒绝原因码）。
        if !super::NATIVE_STEER_SEMANTICS_PROVEN {
            if let Some(capability) =
                effective_capabilities.get_mut(&NativeOperationId::PromoteInbox)
            {
                if capability.allowed {
                    capability.allowed = false;
                }
                if capability.reason_code.is_none() {
                    capability.reason_code = Some(codes::OC_GATE_SEMANTICS_UNPROVEN.to_owned());
                }
            }
        }
        let operation_decisions =
            build_operation_decisions(&effective_capabilities, snapshot.as_ref());
        // 审批决定词与本次发布的能力表同源：Windows 的 `effective_capabilities`
        // 已在 `/view` 发布前按**当前选中窗口**的即时准入证据逐操作叠加
        // （`windows_window_capabilities`），未绑定门控也在上面收紧；因此
        // `once/reject/always` 与能力表同窗、同代，服务级 `Source` 契约缓存不能
        // 单独决定某一扇窗广告哪些决定词。
        let pending = pending_with_effective_decisions(&snapshot.pending, &effective_capabilities);
        let turn_id = busy_turn_id(snapshot.as_ref());
        let object_revision = super::types::compute_busy_turn_object_revision(
            &snapshot.target.session_id,
            &snapshot.runtime_state,
            turn_id,
            snapshot.native_busy,
        );
        // 公开视图、派发快照和临写前复读使用同一份条目修订，避免丢掉附件事实。
        let inbox = snapshot.inbox.clone();
        PublicNativeView {
            message_ids: snapshot.message_ids.clone(),
            session_id: snapshot.target.session_id.clone(),
            service_id: Some(snapshot.target.runtime.service_id.clone()),
            service_pid: Some(snapshot.target.runtime.pid),
            service_url: Some(snapshot.service_url.clone()),
            directory: Some(snapshot.target.directory.to_string_lossy().into_owned()),
            binding_required,
            desktop_bound,
            binding_token: snapshot.binding_token.clone(),
            revision,
            complete: snapshot.complete,
            partial_reason: snapshot.partial_reason.clone(),
            capabilities: effective_capabilities,
            read_capabilities: {
                // 读取能力从单一来源派生：Windows 默认值 + 契约能力；其它平台沿用
                // 平台矩阵。send-info 使用同一默认值，端点不再手写清单。
                #[cfg(windows)]
                let mut capabilities =
                    crate::services::opencode_native::NativeHub::windows_read_capabilities_default(
                    );
                #[cfg(not(windows))]
                let capabilities = super::types::NativeReadCapabilities {
                    read_agents: cfg!(target_os = "macos")
                        && snapshot
                            .capabilities
                            .get(&NativeOperationId::ReadAgents)
                            .is_some_and(|capability| capability.allowed),
                    read_action_list: cfg!(target_os = "macos"),
                    read_outbox: cfg!(target_os = "macos"),
                    verify_action: cfg!(target_os = "macos"),
                    confirm_unknown: cfg!(target_os = "macos"),
                    reselect: cfg!(target_os = "macos"),
                    reconnect_command: cfg!(target_os = "macos"),
                };
                #[cfg(windows)]
                {
                    // reselect / confirm_unknown / read_action_list 已在 Windows
                    // 逐窗已核验路径（`/view` 与带 `windowIdentity` 的 send-info）
                    // 统一开放；read_outbox 仍为 false（P3-3 才开放）。
                    // read_agents 按本次快照的契约能力细化（读能力不依赖写准入）。
                    capabilities.read_agents = snapshot
                        .capabilities
                        .get(&NativeOperationId::ReadAgents)
                        .is_some_and(|capability| capability.allowed);
                }
                capabilities
            },
            messages: snapshot.messages.clone(),
            pending,
            pending_unavailable: snapshot.pending_unavailable.clone(),
            forms_unavailable: snapshot.forms_unavailable.clone(),
            permissions_unavailable: snapshot.permissions_unavailable.clone(),
            messages_unavailable: snapshot.messages_unavailable.clone(),
            inbox_unavailable: snapshot.inbox_unavailable.clone(),
            agents_unavailable: snapshot.agents_unavailable.clone(),
            operation_decisions,
            inbox,
            runtime_state: snapshot.runtime_state.clone(),
            model: snapshot.model.clone(),
            permission_rules: snapshot.permission_rules.clone(),
            permission_rules_known: snapshot.permission_rules_known,
            files: snapshot.files.clone(),
            tool_call_ids: snapshot.tool_call_ids.clone(),
            capability_revision: None,
            initial_mode_only: None,
            previous_dispatch_revision: None,
            previous_dispatch_reason: None,
            object_revision,
            question_answers: snapshot.question_answers.clone(),
        }
    }

    /// binding token：服务代际 + 会话 id + 归一目录 + 进程内随机锚。
    /// 消息增长、pending 变化都不参与，因此不会在回答途中失效。
    fn binding_token(&self, target: &NativeTarget) -> String {
        self.binding_token_with_scope(target, None)
    }

    fn binding_token_with_scope(&self, target: &NativeTarget, scope: Option<&str>) -> String {
        let mut hasher = Sha256::new();
        hash_text(&mut hasher, "binding");
        hash_text(&mut hasher, &format!("{:?}", self.secret));
        hash_text(&mut hasher, &target.runtime.service_id);
        hash_text(&mut hasher, &target.runtime.pid.to_string());
        hash_text(&mut hasher, &target.runtime.started_at_ms.to_string());
        hash_text(&mut hasher, &target.session_id);
        hash_text(&mut hasher, &target.directory.to_string_lossy());
        if let Some(scope) = scope {
            hash_text(&mut hasher, scope);
        }
        short_hex(hasher)
    }

    /// 有订阅者且没有在飞的投影时才拉起上游；一个代际最多一条。
    ///
    /// 「检查 + 占位」在同一次锁内完成：并发调用者要么看到占位（同代际直接返回），
    /// 要么看到已被摘除（自己成为唯一的新上游）。因此不会出现两条流同时被视为在册、
    /// 也不会出现「后写者覆盖前者、前者的任务再没人能停」的孤儿流。
    fn ensure_pump(self: &Arc<Self>) {
        if self.stopped.load(Ordering::SeqCst) {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            // 没有运行时上下文（同步调用方）：等下一次 view 再拉起。
            return;
        };

        let (client, generation, epoch, cancel, replaced) = {
            let mut state = self.state_lock();
            if self.stopped.load(Ordering::SeqCst) {
                return;
            }
            let Some(source) = state.source.as_ref() else {
                return;
            };
            let generation = source.descriptor.runtime.clone();
            // 与 source/pump 同锁读取：pause 在同一把锁内推进代际并摘走 source，
            // 因此这里的 epoch 与新上游必然属于同一代。
            let epoch = self.epoch();
            if state
                .pump
                .as_ref()
                .is_some_and(|pump| pump.generation == generation)
            {
                return;
            }
            if !state
                .sessions
                .values()
                .any(|entry| entry.tx.receiver_count() > 0)
            {
                return;
            }
            let client = Arc::clone(&source.client);
            let cancel = Arc::new(watch::Sender::new(false));
            // 先登记占位（handle 为空），再在锁外 spawn。
            let replaced = state.pump.replace(Pump {
                generation: generation.clone(),
                cancel: Arc::clone(&cancel),
                handle: None,
            });
            (client, generation, epoch, cancel, replaced)
        };
        if let Some(pump) = replaced {
            let _ = pump.cancel.send(true);
            if let Some(handle) = pump.handle {
                handle.abort();
            }
        }

        let (events_tx, events_rx) = mpsc::channel(8);
        let task = Arc::clone(self);
        let task_cancel = Arc::clone(&cancel);
        let stop = cancel.subscribe();
        let task_generation = generation.clone();
        let task_epoch = epoch;
        let handle = runtime.spawn(async move {
            task.run_pump(PumpInputs {
                client,
                generation: task_generation,
                epoch: task_epoch,
                cancel: task_cancel,
                stop,
                events_tx,
                events: events_rx,
            })
            .await;
        });

        let mut state = self.state_lock();
        let still_ours = state
            .pump
            .as_ref()
            .is_some_and(|pump| Arc::ptr_eq(&pump.cancel, &cancel));
        if !still_ours {
            // spawn 期间占位被 install/shutdown 摘走：不留没人能停的孤儿流。
            drop(state);
            let _ = cancel.send(true);
            handle.abort();
            return;
        }
        if handle.is_finished() {
            // 极短窗口内上游已自行结束：不要在状态里留一个死句柄。
            state.pump = None;
        } else if let Some(pump) = state.pump.as_mut() {
            pump.handle = Some(handle);
        }
    }

    /// SSE 上游 + 事件驱动的只读重建。事件只用来「提示有变化」，内容一律另读。
    async fn run_pump(self: Arc<Self>, input: PumpInputs) {
        let PumpInputs {
            client,
            generation,
            epoch,
            cancel,
            mut stop,
            events_tx,
            mut events,
        } = input;
        let mut upstream = Box::pin(client.read_events(cancel.subscribe(), events_tx));
        let mut ticker = tokio::time::interval(REAP_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            if *stop.borrow() {
                break;
            }
            tokio::select! {
                _ = stop.changed() => break,
                _ = ticker.tick() => {
                    if self.take_idle_pump(&cancel) {
                        break;
                    }
                }
                event = events.recv() => {
                    match event {
                        // 上游结束（取消或出错）时本任务也收尾。
                        None => break,
                        Some(key) => {
                            // 陈旧代际的事件不参与重建（传输层已守卫，这里再挡一次）。
                            if key != generation {
                                continue;
                            }
                            // 合并连续事件：只做一次只读重建。
                            while events.try_recv().is_ok() {}
                            self.rebuild_watched_for_pump(epoch, Some((&cancel, &client))).await;
                        }
                    }
                }
                outcome = &mut upstream => {
                    let invalidated = matches!(&outcome, Err(err) if err.code == codes::OC_UNAUTHORIZED);
                    self.detach_pump(&cancel);
                    #[cfg(test)]
                    let hold = if invalidated { self.pump_retire_test_hold.lock().unwrap().clone() } else { None };
                    #[cfg(test)]
                    if let Some(hold) = &hold { hold.started.notify_one(); hold.release.notified().await; }
                    self.retire_source(&generation, &client, invalidated, epoch);
                    #[cfg(test)]
                    if let Some(hold) = &hold { hold.finished.notify_one(); }
                    return;
                }
            }
        }
        let _ = cancel.send(true);
        let _ = tokio::time::timeout(PUMP_DRAIN, &mut upstream).await;
        self.detach_pump(&cancel);
        self.retire_source(&generation, &client, false, epoch);
    }

    /// 空闲判定与摘除是同一次锁内原子操作：要么新订阅在检查前被看见（不释放），
    /// 要么在摘除之后才登记（`ensure_pump` 必然看到空槽并拉起新流）。
    /// 二者之间没有「已判定空闲但还在册」的窗口，因此不会丢掉上游。
    fn take_idle_pump(&self, cancel: &Arc<watch::Sender<bool>>) -> bool {
        if self.views.load(Ordering::SeqCst) > 0 {
            return false;
        }
        let mut state = self.state_lock();
        if state
            .sessions
            .values()
            .any(|entry| entry.tx.receiver_count() > 0)
        {
            return false;
        }
        // 只摘自己：同代际可能已经换过一条新流，不能把别人的摘掉。
        if !state
            .pump
            .as_ref()
            .is_some_and(|pump| Arc::ptr_eq(&pump.cancel, cancel))
        {
            return false;
        }
        for entry in state.sessions.values_mut() {
            entry.snapshot = None;
        }
        state.pump = None;
        true
    }

    /// 对每个有订阅者的会话做一次只读重建；失败保留上次快照，不发布修订。
    ///
    /// `epoch` 是本条上游所属的监听代际：pause 之后即使重建已经读完，`commit` 也会
    /// 以代际不等拒绝，旧 pump 的结果不会出现在新监听的 watch 上。
    #[cfg(test)]
    async fn rebuild_watched(&self, epoch: u64) {
        self.rebuild_watched_for_pump(epoch, None).await;
    }

    async fn rebuild_watched_for_pump(
        &self,
        epoch: u64,
        pin: Option<(&Arc<watch::Sender<bool>>, &Arc<NativeClient>)>,
    ) {
        let sessions: Vec<(Session, NativeTarget)> = {
            let state = self.state_lock();
            state
                .sessions
                .values()
                .filter(|entry| entry.tx.receiver_count() > 0)
                .filter_map(|entry| {
                    Some((
                        entry.selected_session.as_ref()?.clone(),
                        entry.selected_target.as_ref()?.clone(),
                    ))
                })
                .collect()
        };
        for (session, target) in sessions {
            if let Some((cancel, client)) = pin {
                let state = self.state_lock();
                if *cancel.borrow()
                    || !state
                        .pump
                        .as_ref()
                        .is_some_and(|pump| Arc::ptr_eq(&pump.cancel, cancel))
                    || !state.source.as_ref().is_some_and(|source| {
                        Arc::ptr_eq(&source.client, client) && !client.is_invalidated()
                    })
                {
                    return;
                }
            }
            let route_before = match self
                .store
                .with(|conn| crate::database::dao::opencode_actions::route_conn(conn, &session.id))
            {
                Ok(route) => route,
                Err(_) => continue,
            };
            // 已有路由必须仍是该目标的 active 归属；无路由仅用于未认领只读视图。
            if route_before.as_ref().is_some_and(|route| {
                route.route_state != crate::database::dao::opencode_actions::ROUTE_ACTIVE
                    || !route.same_runtime(&target)
            }) {
                continue;
            }
            #[cfg(test)]
            if pin.is_some() {
                let hold = self.pump_after_route_test_hold.lock().unwrap().clone();
                if let Some(hold) = hold {
                    hold.pass().await;
                }
            }
            let snapshot = if let Some((cancel, client)) = pin {
                if (self.process_fact)(target.runtime.pid) != Some(target.runtime.started_at_ms) {
                    let _ = cancel.send(true);
                    return;
                }
                let source = {
                    let state = self.state_lock();
                    if self.epoch() != epoch
                        || *cancel.borrow()
                        || !state
                            .pump
                            .as_ref()
                            .is_some_and(|pump| Arc::ptr_eq(&pump.cancel, cancel))
                    {
                        return;
                    }
                    let Some(source) = state.source.as_ref().filter(|source| {
                        Arc::ptr_eq(&source.client, client) && !client.is_invalidated()
                    }) else {
                        return;
                    };
                    Arc::clone(source)
                };
                let raw = match self
                    .refresh_raw_from_source(&session, Some(&target), source, None)
                    .await
                {
                    Ok(raw) => raw,
                    Err(error) => {
                        // 身份失配（端点自报换了 pid/版本/目录）证明原固定目标已无法
                        // 证明有效：明确结束这条流，而不是反复静默跳过重建（既不发
                        // 有效更新也不结束）。传输类失败保留快照，下一 tick 有界重试。
                        if matches!(
                            error.code.as_str(),
                            codes::OC_GENERATION_MISMATCH
                                | codes::OC_VERSION_MISMATCH
                                | codes::OC_DIRECTORY_MISMATCH
                                | codes::OC_DIRECTORY_UNRESOLVED
                        ) {
                            if let Some((cancel, _)) = pin {
                                let _ = cancel.send(true);
                            }
                            return;
                        }
                        continue;
                    }
                };
                Self::snapshot_from_raw(raw)
            } else {
                let Ok(snapshot) = self.refresh_pinned(&session, Some(&target)).await else {
                    continue;
                };
                snapshot
            };
            // 泵只能沿用自己的连接；身份发现失败时不重新发现或安装 source。
            // H03（N1）：下面的身份判定仍完整执行（代际失配的断流控制保留），
            // 但门装配时**展示态**不再消费其归属结论——active 路由经 SSE 更新
            // 不得被重新宣告 bindingRequired（归属证明逐次由写权链承担）。
            let legacy_verified = if pin.is_some() {
                match self.verify_service_identity(&snapshot.target).await {
                    Ok(()) => true,
                    Err(error) if error.code == codes::OC_GENERATION_MISMATCH => {
                        // 登记指向另一端点时，已固定来源仍可经进程事实和 /api/info 只读核验。
                        // 同端点换代则无法证明仍是旧来源，主动结束流而非保持静默。
                        let endpoint = {
                            let state = self.state_lock();
                            state
                                .source
                                .as_ref()
                                .filter(|source| {
                                    Arc::ptr_eq(&source.client, &snapshot.source_client)
                                })
                                .map(|source| source.descriptor.endpoint.clone())
                        };
                        match (endpoint, self.discover_for_session(&session.id).await) {
                            (Some(original), Ok(discovered))
                                if discovered.endpoint.origin() != original.origin() =>
                            {
                                false
                            }
                            _ => {
                                if let Some((cancel, _)) = pin {
                                    let _ = cancel.send(true);
                                }
                                return;
                            }
                        }
                    }
                    Err(_) => false,
                }
            } else {
                let Ok(verified) = self.view_ownership_for(&snapshot.target, true).await else {
                    continue;
                };
                verified
            };
            let verified = if self.binding_gate.is_some() {
                true
            } else {
                legacy_verified
            };
            let desktop_bound =
                desktop_client_bound(&snapshot.target.session_id, &snapshot.service_url);
            let _route_permit = self.legacy_lock(&session.id).read_owned().await;
            if let Some((cancel, _)) = pin {
                if (self.process_fact)(target.runtime.pid) != Some(target.runtime.started_at_ms) {
                    let _ = cancel.send(true);
                    return;
                }
            }
            let snapshot = Arc::new(snapshot);
            self.store.with(|conn| {
                let mut state = self.state_lock();
                if self.ensure_live().is_err() || self.epoch() != epoch {
                    return;
                }
                if let Some((cancel, client)) = pin {
                    if *cancel.borrow()
                        || !state
                            .pump
                            .as_ref()
                            .is_some_and(|pump| Arc::ptr_eq(&pump.cancel, cancel))
                        || !Arc::ptr_eq(client, &snapshot.source_client)
                    {
                        return;
                    }
                    // 进程事实在**拿到数据库锁之后**复核：等待锁期间 PID 退出或复用
                    // 不得发布旧代际（与 verify 的锁后复核同口径）。
                    if (self.process_fact)(target.runtime.pid) != Some(target.runtime.started_at_ms)
                    {
                        let _ = cancel.send(true);
                        return;
                    }
                }
                let Ok(current_route) =
                    crate::database::dao::opencode_actions::route_conn(conn, &session.id)
                else {
                    return;
                };
                if current_route != route_before
                    || !state.source.as_ref().is_some_and(|source| {
                        source.descriptor.runtime == target.runtime
                            && Arc::ptr_eq(&source.client, &snapshot.source_client)
                            && !source.client.is_invalidated()
                    })
                {
                    return;
                }
                let _ = Self::publish_locked(&mut state, snapshot, true, !verified, desktop_bound);
            });
        }
    }

    /// 只摘「自己」这条流：同代际可能已有更新的流在册。
    fn detach_pump(&self, cancel: &Arc<watch::Sender<bool>>) {
        let mut state = self.state_lock();
        if state
            .pump
            .as_ref()
            .is_some_and(|pump| Arc::ptr_eq(&pump.cancel, cancel))
        {
            state.pump = None;
        }
    }

    /// 上游因凭据失效结束时，丢掉本代际的源：下一次 `view` 走只读重新发现。
    ///
    /// `epoch` 是这条上游建立时的监听代际：旧代际的 pump 收尾时不得摘掉新监听的
    /// source（pause 后重新发现可能拿到同一 RuntimeKey 的新连接）。
    fn retire_source(
        &self,
        generation: &RuntimeKey,
        client: &Arc<NativeClient>,
        invalidated: bool,
        epoch: u64,
    ) {
        let mut state = self.state_lock();
        if self.epoch() != epoch {
            return;
        }
        let stale = invalidated
            || state
                .source
                .as_ref()
                .is_some_and(|s| s.client.is_invalidated());
        if stale
            && state.source.as_ref().is_some_and(|s| {
                &s.descriptor.runtime == generation && Arc::ptr_eq(&s.client, client)
            })
        {
            state.source = None;
            state.source_revision = state.source_revision.wrapping_add(1);
        }
    }
}

#[derive(Default)]
struct PageEvidence {
    #[cfg(target_os = "macos")]
    strict_tail: bool,
    summary_valid: bool,
}

#[cfg(target_os = "macos")]
async fn read_records(
    client: &NativeClient,
    target: &NativeTarget,
) -> Result<(Vec<Value>, bool, bool, HashSet<String>, bool), NativeError> {
    let (records, complete, oversize, conflicts, evidence) =
        read_projection_records(client, target, &mut RetractRead::default(), false).await?;
    Ok((records, complete, oversize, conflicts, evidence.strict_tail))
}

/// 全量/分页消息读：按原生 id 去重（后到者覆盖），权威终止才算完整。
///
/// 首页**非超限**失败即失败（连会话是否可读都无法确认）；后续页失败保留已读部分并标记
/// 不完整；首页超限且降到 limit=1 仍超限时按部分历史返回（空记录 + `complete=false`），
/// 不上抛——超限不是「会话不可读」，但也绝不能算完整。**401 例外**：凭据代际已消失不是
/// 「这一页读不到」，任何一页都必须上抛（同时让调用方走重新发现），不能被降级成部分历史。
///
/// 终止规则（任务 2 裁定 R8，对应跨平台实测形状）：
/// * 首页 `order=asc`（不带 cursor）；后续页只带 `limit`+`cursor`（不再带 `order`）；
/// * 游标读回同时支持标量 `cursor`（Windows 2.2.2）与 `cursor.next`（Mac 2.0.22）；
/// * `data` 为空 ⇒ 权威终止且 `complete=true`——**即使回执还带 token**；
/// * 游标字段缺失或为 `null`（文档尾页形状）⇒ 读到尾页，`complete=true`；
/// * 游标字段存在但畸形（空串/数字/布尔/数组/`next` 缺失、null 或非字符串）⇒ 保守终止且
///   `complete=false`——存在一个读不懂的游标不能证明读完；
/// * 重复 token / 单页没有新增记录 id ⇒ 无进展终止且 `complete=false`
///   （服务端可能静默忽略游标并回默认页，翻页预算不是进度证明）；
/// * 最多 [`MAX_MESSAGE_PAGES`] 页，预算停止 ⇒ `complete=false`。
///
/// 响应超限（任务 3 裁定 R3）：单页体超过整包预算时**对同一 cursor** 折半 `limit`
/// 重试（20→10→5→2→1）；limit=1 仍超限 ⇒ 停止、保留已读记录、`complete=false`。
/// 重试不占成功页预算，但受 [`MAX_MESSAGE_PAGE_ATTEMPTS`] 总尝试上限约束。降档只作用于
/// 触发超限的那一页：换到新 cursor 后 limit 回到 20，避免一次大页把后续所有页都压小
/// 而烧穿 20 页预算、把本可完整的历史误报成不完整。
///
/// 读回**原始记录**（分页去重前的原生形态）：只有原始记录带原生 `id`，
/// 而 `Confirmed` 的唯一依据正是这个 id 出现在消息列表里。
///
/// 第三项为超限终止标注，第四项为合并前已见冲突的首句 ID。
async fn read_projection_records(
    client: &NativeClient,
    target: &NativeTarget,
    retract: &mut RetractRead,
    managed_window: bool,
) -> Result<(Vec<Value>, bool, bool, HashSet<String>, PageEvidence), NativeError> {
    read_records_with(
        client,
        target,
        MAX_MESSAGE_PAGES,
        MAX_MESSAGE_PAGE_ATTEMPTS,
        MAX_RESPONSE_BYTES,
        retract,
        managed_window,
    )
    .await
}

/// [`read_projection_records`] 的可注入预算版本（生产固定 20 页 / 100 次尝试 / 32 MiB 整包）：
/// `page_budget` 是成功页数上限，`attempt_budget` 是页请求总数上限（含降档重试），
/// `response_budget` 是单页响应体预算。
///
/// 响应预算单列出来只为一个目的：让「超限 → 折半 → 继续」能在几 MB 的小夹具上被证明，
/// 不必生成 >32 MiB 的真实响应。生产调用方见 [`read_projection_records`]。
/// 返回值第三项 = **枚举因「单页超限且降到 limit=1 仍超限」终止**（D-N5-4）：
/// 视图据此把「部分内容过大未载入」与预算耗尽等其它部分历史原因区分开，如实标注。
async fn read_records_with(
    client: &NativeClient,
    target: &NativeTarget,
    page_budget: usize,
    attempt_budget: usize,
    response_budget: usize,
    retract: &mut RetractRead,
    _managed_window: bool,
) -> Result<(Vec<Value>, bool, bool, HashSet<String>, PageEvidence), NativeError> {
    let path = format!("/api/session/{}/message", segment(&target.session_id)?);
    let mut summary_valid = true;
    retract.valid = true;
    let mut records: Vec<Value> = Vec::new();
    let mut ambiguous_first_ids = HashSet::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut seen_cursors: HashSet<String> = HashSet::new();
    let mut complete = false;
    let mut oversize_stopped = false;
    // 单独记录 v2.6.6 的原始页形态。展示去重、宽松末页与 complete 均不代签这份证明。
    #[cfg(target_os = "macos")]
    let mut strict = true;
    #[cfg(target_os = "macos")]
    let mut strict_tail = false;
    let mut cursor: Option<String> = None;
    let mut limit = MESSAGE_LIMIT;
    let mut pages = 0usize;
    let mut attempts = 0usize;
    while pages < page_budget && attempts < attempt_budget {
        let mut query = vec![("limit".to_string(), limit.to_string())];
        match cursor.as_deref() {
            // 后续页只带 limit+cursor；首页（含首页降档重试）保持 order=asc、不带 cursor。
            Some(token) => query.push(("cursor".to_string(), token.to_string())),
            None => query.push(("order".to_string(), "asc".to_string())),
        }
        attempts += 1;
        let page = match client
            .read_json_within(&path, &query, response_budget)
            .await
        {
            Ok(page) => page,
            // 超限页不是「读到空」：同一 cursor 折半 limit 再试，不消耗成功页预算。
            Err(err) if err.code == codes::OC_RESPONSE_TOO_LARGE => {
                match next_limit(limit) {
                    Some(next) => {
                        limit = next;
                        continue;
                    }
                    // limit=1 仍超限：停止，保留已读记录，complete 保持 false。
                    // D-N5-4：终止原因 = 超限，必须如实标注（区别于预算耗尽等其它
                    // 部分历史原因——「部分内容过大未载入」是可归因事实，不冒充）。
                    None => {
                        oversize_stopped = true;
                        break;
                    }
                }
            }
            // 401：凭据已作废，任何一页都得上抛；其它错误只让本次读变成「部分历史」。
            Err(err) if cursor.is_none() || err.code == codes::OC_UNAUTHORIZED => return Err(err),
            Err(_) => {
                retract.valid = false;
                break;
            }
        };
        pages += 1;
        retract.observe_page(&page, &target.session_id);
        let items = page
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(|| contract_missing("native message page has no data array"))?;
        if !items.is_empty() || records.is_empty() {
            summary_valid &= summary_page_valid(&page, items, &target.session_id, limit, false);
        }
        // 终止条件按优先级：空页（true）→ 无新增记录（false）→ 文档尾页形状（true）
        // → 存在但畸形的游标（false）→ 重复 token（false）→ 20 页预算（false）。
        // 空页最高优先：这一页带不带 token 都不再追。
        #[cfg(target_os = "macos")]
        if strict {
            strict &= strict_message_cursor(&page, items.is_empty());
            strict_tail = strict && items.is_empty();
        }
        if items.is_empty() {
            complete = true;
            break;
        }
        let before = records.len();
        // 保留正式消息的原始冲突证据。跨页完全相同的重叠不算重复写；
        // 展示仍按原先的“后到覆盖”规则，绝不从上游自报字段推断唯一性。
        let mut in_page = HashSet::new();
        for item in items {
            // 跨页完全相同的重叠可去重，同一 id 的冲突只作废看板摘要。
            if let Some(index) = item
                .get("id")
                .and_then(Value::as_str)
                .and_then(|id| seen.get(id))
            {
                summary_valid &= records[*index] == *item;
            }
            if let Some(id) = item
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| cfg!(target_os = "macos") && id.starts_with("msg_act_create_"))
            {
                if !in_page.insert(id) || seen.get(id).is_some_and(|&i| records[i] != *item) {
                    ambiguous_first_ids.insert(id.to_owned());
                }
            }
            merge_record(&mut records, &mut seen, item);
        }
        #[cfg(target_os = "macos")]
        {
            strict &= records.len() == before + items.len();
        }
        // 没有新增记录 = 服务端没有前进（重复页/忽略游标）：只能按部分历史收场
        // （`complete` 初始即 false，这里不再重复赋值）。
        if records.len() == before {
            retract.valid = false;
            break;
        }
        match next_cursor(&page) {
            PageCursor::End => {
                complete = true;
                break;
            }
            // 存在但畸形的游标（空串/数字/布尔/数组/`next` 非字符串）既不是「无游标」
            // 也不能证明读到尾部：保守按部分历史。
            PageCursor::Empty => break,
            PageCursor::Next(next) => {
                // 重复 token 立即停止：绝不靠翻页预算兜底。
                if !seen_cursors.insert(next.to_string()) {
                    retract.valid = false;
                    break;
                }
                if pages >= page_budget {
                    #[cfg(target_os = "macos")]
                    if _managed_window
                        && client.verified_peer().is_some()
                        && strict
                        && summary_valid
                        && retract.valid
                        && pages == MAX_MESSAGE_PAGES
                        && attempts == pages
                        && before == (MAX_MESSAGE_PAGES - 1) * MESSAGE_LIMIT
                    {
                        let suffix = read_strict_suffix(
                            client,
                            target,
                            &records,
                            next.to_owned(),
                            seen_cursors,
                            attempt_budget
                                .min(MAX_MESSAGE_PAGE_ATTEMPTS)
                                .saturating_sub(attempts),
                        );
                        match tokio::time::timeout(Duration::from_secs(2), suffix).await {
                            Ok(Ok(Some((rows, evidence)))) => {
                                records.extend(rows);
                                retract.delivered.extend(evidence.delivered);
                                retract.present.extend(evidence.present);
                                complete = true;
                                strict_tail = true;
                            }
                            Ok(Err(e)) if e.code == codes::OC_UNAUTHORIZED => return Err(e),
                            _ => retract.valid = false,
                        }
                    }
                    break;
                }
                cursor = Some(next.to_string());
                // 降档只修这一页：新 cursor 从默认 limit 重新开始。
                limit = MESSAGE_LIMIT;
            }
        }
    }
    // 分页边界也检查时间顺序。重复页的同一条重叠先按正式规则去重。
    summary_valid &= summary_ordered(&records, false);
    Ok((
        records,
        complete,
        oversize_stopped,
        ambiguous_first_ids,
        PageEvidence {
            #[cfg(target_os = "macos")]
            strict_tail,
            summary_valid,
        },
    ))
}

/// 仅沿已核验原窗的同一升序链补读。补段单独暂存，缺尾、冲突或耗尽预算均整段丢弃。
#[cfg(target_os = "macos")]
async fn read_strict_suffix(
    client: &NativeClient,
    target: &NativeTarget,
    prefix: &[Value],
    mut cursor: String,
    mut cursors: HashSet<String>,
    attempts_left: usize,
) -> Result<Option<(Vec<Value>, RetractRead)>, NativeError> {
    let mut ids = HashSet::new();
    let mut last = 0;
    let mut valid = |row: &Value| {
        let Some(id) = RetractRead::row_id(row, &target.session_id) else {
            return false;
        };
        let Some(created) = row.pointer("/time/created").and_then(Value::as_i64) else {
            return false;
        };
        if created <= 0 || created < last || !ids.insert(id.to_owned()) {
            return false;
        }
        last = created;
        true
    };
    if !prefix.iter().all(&mut valid) {
        return Ok(None);
    }
    let path = format!("/api/session/{}/message", segment(&target.session_id)?);
    let mut rows = Vec::new();
    let mut evidence = RetractRead {
        valid: true,
        ..Default::default()
    };
    let mut short = prefix.len() < MAX_MESSAGE_PAGES * MESSAGE_LIMIT;
    let mut remaining = 8 * 1024 * 1024;
    for _ in 0..attempts_left {
        let query = [
            ("limit".to_owned(), MESSAGE_LIMIT.to_string()),
            ("cursor".to_owned(), cursor),
        ];
        let mut page = client
            .read_json_charged(&path, &query, &mut remaining)
            .await?;
        evidence.observe_page(&page, &target.session_id);
        let Some(items) = page["data"].as_array() else {
            return Ok(None);
        };
        if !evidence.valid
            || !strict_message_cursor(&page, items.is_empty())
            || !summary_page_valid(&page, items, &target.session_id, MESSAGE_LIMIT, false)
        {
            return Ok(None);
        }
        if items.is_empty() {
            return Ok(Some((rows, evidence)));
        }
        if short || !items.iter().all(&mut valid) {
            return Ok(None);
        }
        short = items.len() < MESSAGE_LIMIT;
        let PageCursor::Next(next) = next_cursor(&page) else {
            return Ok(None);
        };
        if !cursors.insert(next.to_owned()) {
            return Ok(None);
        }
        cursor = next.to_owned();
        if let Value::Array(items) = page["data"].take() {
            rows.extend(items);
        }
    }
    Ok(None)
}

#[cfg(target_os = "macos")]
fn strict_message_cursor(page: &Value, empty: bool) -> bool {
    let cursor = &page["cursor"];
    cursor.as_object().is_some_and(|o| o.len() == 2)
        && ["previous", "next"].iter().all(|k| {
            cursor.get(*k).is_some_and(|v| {
                if empty {
                    v.is_null()
                } else {
                    v.as_str().is_some_and(|s| !s.trim().is_empty())
                }
            })
        })
}

/// 降档阶梯的下一档：`20→10→5→2→1`；已是 1（或不在阶梯上）⇒ 没有更小的档。
fn next_limit(current: usize) -> Option<usize> {
    MESSAGE_LIMIT_LADDER
        .iter()
        .copied()
        .find(|limit| *limit < current)
}

/// 一页回执给出的游标语义。
pub(in crate::services::opencode_native) enum PageCursor<'a> {
    /// 文档尾页形状：游标字段缺失、标量 `null`，或对象形态的权威尾页
    /// `{ "previous": null | "<non-empty>", "next": null }`（仅此两键）。本页即尾页。
    End,
    /// 有效 token：可继续翻页。
    Next(&'a str),
    /// 游标字段**存在但畸形**（空串/数字/布尔/数组，或对象缺 `previous`、
    /// `previous` 类型不合法、多出未知键、`next` 缺失/空串/非字符串等）：
    /// 既不是「无游标」也不能证明读到尾部，按未完成终止。
    Empty,
}

/// 一页回执的 next 游标：标量 `cursor`（Windows 2.2.2）或 `cursor.next`（Mac 2.0.22 / 2.6.x）。
///
/// 标量形态在 Windows 实测里是唯一被接受的参数；deepObject 形态只作为**回执**出现。
/// 两种形态归一为同一规则：
/// * 字段缺失、`cursor: null`，或恰好含 `previous`（`null` 或非空字符串）与
///   `next: null` 两键的对象 ⇒ [`PageCursor::End`]；
/// * 非空标量字符串 / 对象里非空字符串 `next` ⇒ [`PageCursor::Next`]；
/// * 其余**存在但畸形**的形态（空串、数字、布尔、数组、`{}`、`{"next": null}`、
///   `{"previous": "", "next": null}`、额外字段、`next` 非字符串等）
///   ⇒ [`PageCursor::Empty`]——不能证明读完，绝不当作尾页。
pub(in crate::services::opencode_native) fn next_cursor(page: &Value) -> PageCursor<'_> {
    match page.get("cursor") {
        None | Some(Value::Null) => PageCursor::End,
        Some(Value::String(token)) if !token.is_empty() => PageCursor::Next(token),
        Some(Value::Object(cursor)) => match cursor.get("next") {
            Some(Value::String(next)) if !next.is_empty() => PageCursor::Next(next),
            Some(Value::Null)
                if cursor.len() == 2
                    && (matches!(cursor.get("previous"), Some(Value::Null))
                        || matches!(cursor.get("previous"), Some(Value::String(prev)) if !prev.is_empty())) =>
            {
                PageCursor::End
            }
            _ => PageCursor::Empty,
        },
        _ => PageCursor::Empty,
    }
}

fn merge_record(records: &mut Vec<Value>, seen: &mut HashMap<String, usize>, item: &Value) {
    match item.get("id").and_then(Value::as_str) {
        Some(id) => match seen.get(id) {
            // 重叠页：同一 id 只保留一份（用后到的最新形态），位置保持首次出现处。
            Some(&index) => records[index] = item.clone(),
            None => {
                seen.insert(id.to_string(), records.len());
                records.push(item.clone());
            }
        },
        // 无 id 的记录无法去重，也不可作为身份证据：按序保留。
        None => records.push(item.clone()),
    }
}

fn is_session_binding_failure(error: &NativeError) -> bool {
    matches!(
        error.code.as_str(),
        codes::OC_UNAUTHORIZED | codes::OC_SESSION_MISMATCH | codes::OC_DIRECTORY_UNRESOLVED
    ) || (error.code == codes::OC_DIRECTORY_MISMATCH && error.message.contains("session binding"))
}

/// pending 表单：会话级端点优先，不可用时回退全局读（必须带绑定目录）。
async fn reread_pending_lists(
    snapshot: &DispatchSnapshot,
    source: &Source,
    native_scope: Option<&str>,
) -> Result<(), NativeError> {
    if !capability_allowed(&snapshot.capabilities, NativeOperationId::ReadPending) {
        return Err(NativeError::new(
            codes::OC_CONTRACT_MISSING,
            "pending lists unavailable",
        ));
    }
    let forms = read_forms(
        &snapshot.source_client,
        &snapshot.target,
        &snapshot.binding_token,
        native_scope,
    )
    .await;
    let permissions = read_permissions(
        &snapshot.source_client,
        &snapshot.target,
        &snapshot.binding_token,
        &source.capabilities,
        native_scope,
        snapshot.native_project_id.as_deref(),
    )
    .await;
    for result in [forms, permissions] {
        let (items, trusted) = result?;
        if !trusted {
            return Err(NativeError::new(
                codes::OC_DIRECTORY_MISMATCH,
                "pending native state has no trusted scope",
            ));
        }
        if !items.is_empty() {
            return Err(NativeError::new(
                super::actions::action_codes::STATE,
                "new pending item blocks dispatch",
            ));
        }
    }
    Ok(())
}

async fn read_forms(
    client: &NativeClient,
    target: &NativeTarget,
    binding_token: &str,
    native_scope: Option<&str>,
) -> Result<(Vec<PendingView>, bool), NativeError> {
    let session = format!("/api/session/{}", segment(&target.session_id)?);
    let (forms, trusted) = match client.read_json(&format!("{session}/form"), &[]).await {
        Ok(value) => forms_from(&value, &target.session_id)?,
        Err(err) if err.code == codes::OC_UNAUTHORIZED => return Err(err),
        Err(_) => forms_from(
            &scoped_read(client, target, GLOBAL_FORM_PATH, native_scope).await?,
            &target.session_id,
        )?,
    };
    Ok((
        forms
            .into_iter()
            .map(|form| PendingView::Form {
                context_token: context_token(binding_token, "form", &form.id, &form.content_hash),
                id: form.id,
                title: form.title,
                fields: form.fields,
                // 列表读没有权威状态（见 `forms_from` 注释）：不猜 pending，也不猜 answered。
                state: "unknown".to_string(),
            })
            .collect(),
        trusted,
    ))
}

/// pending 审批：会话级端点优先，不可用时回退全局读（必须带绑定目录）。
///
/// 可信列表只证明请求是否仍待处理。原生正式决定还必须来自本次审批的连续事件流。
async fn permission_document(
    client: &NativeClient,
    target: &NativeTarget,
    native_scope: Option<&str>,
) -> Result<Value, NativeError> {
    let path = format!("/api/session/{}/permission", segment(&target.session_id)?);
    match client.read_json(&path, &[]).await {
        Ok(value) => Ok(value),
        Err(err) if err.code == codes::OC_UNAUTHORIZED => Err(err),
        Err(_) => scoped_read(client, target, GLOBAL_PERMISSION_PATH, native_scope).await,
    }
}

/// 写前重读与视图共用全局回退、目录校验和唯一性规则，只返回当前会话的原始对象。
pub(super) async fn read_permission_entry(
    snapshot: &DispatchSnapshot,
    request_id: &str,
) -> Result<Option<Value>, NativeError> {
    let value = permission_document(
        &snapshot.source_client,
        &snapshot.target,
        snapshot.native_directory.as_deref(),
    )
    .await?;
    let (_, trusted) = permissions_from(&value, &snapshot.target.session_id)?;
    if !trusted {
        return Err(row_scope_unproven());
    }
    let mut rows = value["data"]
        .as_array()
        .ok_or_else(row_scope_unproven)?
        .iter()
        .filter(|item| item["id"] == request_id);
    let first = rows.next();
    if rows.next().is_some()
        || first.is_some_and(|item| {
            item["sessionID"] != snapshot.target.session_id
                || ["decision", "reply", "state"]
                    .iter()
                    .any(|field| item.get(field).is_some())
        })
    {
        return Err(row_scope_unproven());
    }
    Ok(first.cloned())
}

pub(super) async fn form_still_pending(
    snapshot: &DispatchSnapshot,
    form_id: &str,
    token: &str,
) -> Result<bool, NativeError> {
    let (forms, trusted) = read_forms(
        &snapshot.source_client,
        &snapshot.target,
        &snapshot.binding_token,
        snapshot.native_directory.as_deref(),
    )
    .await?;
    Ok(trusted && forms.iter().any(|f|matches!(f, PendingView::Form{id,context_token,..} if id==form_id && context_token==token)))
}

async fn read_permissions(
    client: &NativeClient,
    target: &NativeTarget,
    binding_token: &str,
    capabilities: &Capabilities,
    native_scope: Option<&str>,
    project_id: Option<&str>,
) -> Result<(Vec<PendingView>, bool), NativeError> {
    let value = permission_document(client, target, native_scope).await?;
    let (permissions, trusted) = permissions_from(&value, &target.session_id)?;
    let decisions = allowed_decisions(capabilities);
    let views = permissions
        .into_iter()
        .map(|permission| PendingView::Permission {
            context_token: permission_context_token(
                binding_token,
                project_id,
                &permission.id,
                &permission.scope,
            ),
            id: permission.id,
            title: permission.title,
            decisions: decisions.clone(),
            save_patterns: permission.save_patterns,
        })
        .collect();
    Ok((views, trusted))
}

/// 与公开 FormSpec 的兼容哈希分开。点击令牌还覆盖题组标题、完整题干和原始字段，
/// 只排除由 pending 到 answered 必然变化的 state。
pub(super) fn parse_bound_form(value: &Value) -> Result<FormSpec, NativeError> {
    let mut spec = parse_form(value)?;
    let root = value.get("data").filter(|v| v.is_object()).unwrap_or(value);
    let mut keys = std::collections::HashSet::new();
    if spec.fields.is_empty()
        || spec
            .fields
            .iter()
            .any(|f| f.key.is_empty() || !keys.insert(f.key.as_str()))
    {
        return Err(NativeError::new(
            codes::OC_FORM_INVALID,
            "ambiguous native form fields",
        ));
    }
    spec.content_hash = super::actions::sha256_text(
        &serde_json::json!([spec.content_hash, root.get("title"), root.get("fields")]).to_string(),
    );
    Ok(spec)
}

/// 表单详情（派发期权威读）：解析产物 + 权威状态。
///
/// 只有 detail 端点带 `state.status`（列表读没有，见 [`forms_from`] 注释）：这是「表单
/// 是否已定案」的**唯一**权威来源。`PendingView::Form.state` 恒为 `"unknown"`，
/// 绝不可拿它当派发依据。
pub(crate) struct FormDetail {
    #[cfg(any(windows, target_os = "macos"))]
    pub session_id: String,
    /// 解析产物（`id` + `content_hash` + 字段）：内容锚与投影同源。
    pub spec: FormSpec,
    /// 官方 `metadata.tool.{messageID,id}`：表单与提问位置的关联。两个字段都不可读时
    /// `None`——调用方不得用启发式补位（MCP 表单等没有该 metadata）。
    pub tool_link: Option<(String, String)>,
    /// `state.status` 原词：只有 `answered` / `cancelled` 是已支持终态；`pending` =
    /// 仍未定案；其它词或 `None` = 无法判定（R3：不得当作已定案）。
    pub status: Option<String>,
    /// `state.answer` 原值（官方答案；只有已答时才有意义）。保留原始 JSON 形态，
    /// 由 R5b 的结果映射决定可展示形状——不在这里猜字段类型。
    pub answer: Option<Value>,
}

/// 读表单 detail：派发前复核与回读都走它（权威状态 + 当前内容锚 + 官方答案）。
pub(crate) async fn read_form_detail(
    client: &NativeClient,
    target: &NativeTarget,
    form_id: &str,
) -> Result<FormDetail, NativeError> {
    let path = format!(
        "/api/session/{}/form/{}",
        segment(&target.session_id)?,
        segment(form_id)?
    );
    let value = client.read_json(&path, &[]).await?;
    #[cfg(any(windows, target_os = "macos"))]
    let session_id = value
        .get("data")
        .filter(|inner| inner.is_object())
        .unwrap_or(&value)
        .get("sessionID")
        .and_then(Value::as_str)
        .filter(|sid| *sid == target.session_id)
        .ok_or_else(row_scope_unproven)?
        .to_owned();
    let spec = parse_bound_form(&value)?;
    if spec.id != form_id {
        return Err(NativeError::new(
            codes::OC_FORM_INVALID,
            "form detail does not match the requested id",
        ));
    }
    let status = value
        .pointer("/data/state/status")
        .and_then(Value::as_str)
        .map(str::to_string);
    let answer = value
        .pointer("/data/state/answer")
        .filter(|answer| !answer.is_null())
        .cloned();
    Ok(FormDetail {
        #[cfg(any(windows, target_os = "macos"))]
        session_id,
        spec,
        tool_link: form_tool_link(&value)
            .map(|(message_id, call_id)| (message_id.to_string(), call_id.to_string())),
        status,
        answer,
    })
}

/// 表单 detail → 只读结果 DTO。
///
/// 状态只认四个词（`unknown` 兜底，不冒充已答/已取消）；**只有 `answered` 才携带**答案：
/// 未定案、已取消与未知状态下的 `state.answer` 都不是可展示的定案结果。
fn form_result_from(
    session_id: &str,
    form_id: &str,
    spec: &FormSpec,
    status: Option<&str>,
    answer: Option<&Value>,
    tool_link: Option<(&str, &str)>,
) -> NativeFormResult {
    let status = match status {
        Some("answered") => "answered",
        Some("cancelled") => "cancelled",
        Some("pending") => "pending",
        _ => "unknown",
    };
    let answers = if status == "answered" {
        answer
            .and_then(Value::as_object)
            .map(|answers| {
                answers
                    .iter()
                    .map(|(key, value)| (key.clone(), form_answer_value(value)))
                    .collect()
            })
            .unwrap_or_default()
    } else {
        BTreeMap::new()
    };
    let readable_answers = if status == "answered" {
        readable_answers_from(spec, answer)
    } else {
        Vec::new()
    };
    NativeFormResult {
        form_id: form_id.to_string(),
        session_id: session_id.to_string(),
        status: status.to_string(),
        answers,
        tool_message_id: tool_link.map(|(message_id, _)| message_id.to_string()),
        tool_call_id: tool_link.map(|(_, call_id)| call_id.to_string()),
        readable_answers,
    }
}

/// 官方答案 → 可读文本（题目 + 选项 label），按表单字段顺序。
///
/// 映射规则（每条都可证伪，不做启发式）：
/// * 字段有选项集且答案值命中某项 `value` ⇒ 显示该选项 `label`；
/// * 未命中（`custom:true` 的自由文本或旧值）⇒ 原样显示答案值；
/// * 多选 ⇒ 逐项按上面两条解析后以 `、` 并列；
/// * 字段顺序取表单规格，不在答案对象里猜顺序；
/// * 答案里有、规格里没有的键 ⇒ 忽略（内部键不上屏）。
fn readable_answers_from(spec: &FormSpec, answer: Option<&Value>) -> Vec<NativeFormAnswerView> {
    let Some(answers) = answer.and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for field in &spec.fields {
        let Some(value) = answers.get(&field.key) else {
            continue;
        };
        let title = if field.title.trim().is_empty() {
            continue; // 没有题目文本就不展示（避免退化成内部 key）
        } else {
            field.title.trim().chars().take(200).collect::<String>()
        };
        let labels: Vec<String> = match value {
            Value::String(text) => vec![option_label_or_value(field, text)],
            Value::Array(items) if items.iter().all(Value::is_string) => items
                .iter()
                .filter_map(Value::as_str)
                .map(|text| option_label_or_value(field, text))
                .collect(),
            other => vec![other.to_string()],
        }
        .into_iter()
        .filter(|text| !text.trim().is_empty())
        .collect();
        if labels.is_empty() {
            continue;
        }
        out.push(NativeFormAnswerView {
            title,
            answer: labels.join("、"),
        });
    }
    out
}

/// 选项值 → 展示 label（命中选项集才替换；自由文本原样保留）。
fn option_label_or_value(field: &FormField, value: &str) -> String {
    let options = match &field.kind {
        FieldKind::Text { options, .. } | FieldKind::Multi { options, .. } => options,
        FieldKind::Unsupported => return value.to_string(),
    };
    options
        .iter()
        .find(|option| option.value == value)
        .map(|option| option.label.clone())
        .unwrap_or_else(|| value.to_string())
}

/// 官方 `metadata.tool.{messageID,id}`：只有两个字段都是非空字符串才成立。
///
/// 生产提问路径写入的就是这对值（`questions` 工具创建表单时带 `kind:"question"` +
/// `tool:{messageID,id}`）；MCP 表单等其它形态可能完全没有或只有一部分——此时返回
/// `None`，调用方**不得**用「最近一条提问」之类的启发式补位。
fn form_tool_link(detail: &Value) -> Option<(&str, &str)> {
    let tool = detail.pointer("/data/metadata/tool")?;
    let message_id = tool.get("messageID").and_then(Value::as_str)?.trim();
    let call_id = tool.get("id").and_then(Value::as_str)?.trim();
    if message_id.is_empty() || call_id.is_empty() {
        return None;
    }
    Some((message_id, call_id))
}

/// 单个官方答案值：字符串 → 单值；全字符串数组 → 多选；其它 JSON 原样归 unknown。
fn form_answer_value(value: &Value) -> FormAnswerValue {
    match value {
        Value::String(text) => FormAnswerValue::Text(text.clone()),
        Value::Array(items) if items.iter().all(Value::is_string) => FormAnswerValue::Multi(
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
        ),
        other => FormAnswerValue::Unknown(other.clone()),
    }
}

/// 某个只读操作是否被契约放行（缺键 = 未判定 = 不放行）。
fn capability_allowed(capabilities: &Capabilities, operation: NativeOperationId) -> bool {
    capabilities
        .get(&operation)
        .is_some_and(|capability| capability.allowed)
}

/// 本端实际放行的决定词：只来自契约放行的 once/reject/always。
fn allowed_decisions(capabilities: &Capabilities) -> Vec<String> {
    let mut decisions = Vec::new();
    if capabilities
        .get(&NativeOperationId::PermissionOnce)
        .is_some_and(|capability| capability.allowed)
    {
        decisions.push("once".to_string());
    }
    if capabilities
        .get(&NativeOperationId::PermissionReject)
        .is_some_and(|capability| capability.allowed)
    {
        decisions.push("reject".to_string());
    }
    if capabilities
        .get(&NativeOperationId::PermissionAlways)
        .is_some_and(|capability| capability.allowed)
    {
        decisions.push("always".to_string());
    }
    decisions
}

/// 审批卡决定词与本次发布的能力表**同源**：只透出 `effective_capabilities`
/// 实际放行的 `once/reject/always`。
///
/// Windows 的 `effective_capabilities` 在 `/view` 发布前已按当前选中窗口的即时
/// 准入证据逐操作叠加（`windows_window_capabilities`），未绑定门控也在
/// `HubInner::publish_entry` 中整表收紧；因此决定词与能力表同窗、同代，绝不
/// 从服务级 `Source` 契约缓存单独推导（同服务多窗不会因处理顺序串窗，也不回写
/// 来源）。表单项没有决定词，原样保留。
fn pending_with_effective_decisions(
    pending: &[PendingView],
    capabilities: &Capabilities,
) -> Vec<PendingView> {
    let decisions = allowed_decisions(capabilities);
    pending
        .iter()
        .map(|item| match item {
            PendingView::Permission {
                id,
                title,
                context_token,
                save_patterns,
                ..
            } => PendingView::Permission {
                id: id.clone(),
                title: title.clone(),
                decisions: decisions
                    .iter()
                    .filter(|word| word.as_str() != "always" || !save_patterns.is_empty())
                    .cloned()
                    .collect(),
                context_token: context_token.clone(),
                save_patterns: save_patterns.clone(),
            },
            form @ PendingView::Form { .. } => form.clone(),
        })
        .collect()
}

fn build_operation_decisions(
    capabilities: &Capabilities,
    snapshot: &Snapshot,
) -> BTreeMap<String, super::types::OperationDecision> {
    use super::types::{Compatibility, OperationDecision};
    let mut decisions = BTreeMap::new();
    for id in NativeOperationId::ALL {
        let decision = match capabilities.get(&id) {
            Some(cap) => {
                // 待办读取失败是当前发送前提不满足，不能把仍兼容的文字契约报成不支持。
                let blocked_by_pending = id == NativeOperationId::Send
                    && snapshot.pending_unavailable.is_some()
                    && capability_allowed(&snapshot.capabilities, id);
                let compatibility = if cap.allowed || blocked_by_pending {
                    Compatibility::Supported
                } else {
                    match cap.reason_code.as_deref() {
                        Some(
                            codes::OC_CONTRACT_MISSING
                            | codes::OC_CONTRACT_ID_UNSUPPORTED
                            | codes::OC_COMMAND_UNSUPPORTED
                            | codes::OC_FORM_UNSUPPORTED
                            | codes::OC_ANSWER_UNSUPPORTED,
                        ) => Compatibility::Unsupported,
                        None => Compatibility::Unknown,
                        _ => Compatibility::Supported,
                    }
                };
                OperationDecision {
                    compatibility,
                    allowed: cap.allowed,
                    reason_code: cap.reason_code.clone(),
                }
            }
            None => OperationDecision {
                compatibility: Compatibility::Unknown,
                allowed: false,
                reason_code: Some(codes::OC_CONTRACT_MISSING.to_owned()),
            },
        };
        decisions.insert(id.as_str().to_owned(), decision);
    }

    // 纵深防御：授权规则回读未知时，不放行 permission_always。
    if !snapshot.permission_rules_known {
        if let Some(decision) = decisions.get_mut(NativeOperationId::PermissionAlways.as_str()) {
            if decision.allowed
                || decision.reason_code.as_deref() == Some(codes::OC_CONTRACT_MISSING)
            {
                decision.allowed = false;
                decision.compatibility = Compatibility::Unknown;
                decision.reason_code = Some(codes::OC_CONTRACT_MISSING.to_owned());
            }
        }
    }

    let send_decision = decisions.get(NativeOperationId::Send.as_str()).cloned();
    let pending_blocked = snapshot
        .forms_unavailable
        .clone()
        .or_else(|| snapshot.permissions_unavailable.clone());

    // attachments: 独立核验契约附件子能力与 Send 文字通道，不复制 Send 的契约支持结论。
    let (att_allowed, att_reason, att_compat) = if !snapshot.contract_attachments {
        (
            false,
            Some(codes::OC_CONTRACT_MISSING.to_owned()),
            Compatibility::Unsupported,
        )
    } else {
        match &send_decision {
            Some(send) => (send.allowed, send.reason_code.clone(), send.compatibility),
            None => (
                false,
                Some(codes::OC_CONTRACT_MISSING.to_owned()),
                Compatibility::Unknown,
            ),
        }
    };
    decisions.insert(
        "attachments".to_owned(),
        OperationDecision {
            compatibility: att_compat,
            allowed: att_allowed,
            reason_code: att_reason,
        },
    );

    // steer: 独立核验契约 steer 子能力、pending 守卫与（Windows）独立子登记。
    // 直接新稿 Send(Steer) 无原待发行仍由后端动作入口拒绝。
    let (steer_allowed, steer_reason, steer_compat) = if !snapshot.contract_steer {
        (
            false,
            Some(codes::OC_CONTRACT_MISSING.to_owned()),
            Compatibility::Unsupported,
        )
    } else if matches!(
        send_decision.as_ref().map(|d| d.compatibility),
        Some(Compatibility::Unsupported)
    ) {
        (
            false,
            send_decision.as_ref().and_then(|d| d.reason_code.clone()),
            Compatibility::Unsupported,
        )
    } else if let Some(ref code) = pending_blocked {
        (false, Some(code.clone()), Compatibility::Supported)
    } else {
        #[cfg(any(windows, target_os = "macos"))]
        {
            if cfg!(windows) || snapshot.source_client.verified_peer().is_some() {
                match &send_decision {
                    Some(send) if send.allowed => match snapshot.local_queue_admission {
                        Some(local) if local.steer_admitted => {
                            if super::NATIVE_STEER_SEMANTICS_PROVEN {
                                (true, None, Compatibility::Supported)
                            } else {
                                (
                                    false,
                                    Some(codes::OC_GATE_SEMANTICS_UNPROVEN.to_owned()),
                                    Compatibility::Unknown,
                                )
                            }
                        }
                        Some(_) => (
                            false,
                            Some(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED.to_owned()),
                            Compatibility::Supported,
                        ),
                        None => (
                            false,
                            Some(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED.to_owned()),
                            Compatibility::Unknown,
                        ),
                    },
                    Some(send) => (false, send.reason_code.clone(), send.compatibility),
                    None => (
                        false,
                        Some(codes::OC_CONTRACT_MISSING.to_owned()),
                        Compatibility::Unknown,
                    ),
                }
            } else {
                match &send_decision {
                    Some(send) => (send.allowed, send.reason_code.clone(), send.compatibility),
                    None => (
                        false,
                        Some(codes::OC_CONTRACT_MISSING.to_owned()),
                        Compatibility::Unknown,
                    ),
                }
            }
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            match &send_decision {
                Some(send) => (send.allowed, send.reason_code.clone(), send.compatibility),
                None => (
                    false,
                    Some(codes::OC_CONTRACT_MISSING.to_owned()),
                    Compatibility::Unknown,
                ),
            }
        }
    };
    decisions.insert(
        "steer".to_owned(),
        OperationDecision {
            compatibility: steer_compat,
            allowed: steer_allowed,
            reason_code: steer_reason,
        },
    );

    // prioritize_outbox: 实际以 DeliveryKind::Steer 重发原队列行，要求 contract_steer + Send + pending 就绪。
    let (prio_allowed, prio_reason, prio_compat) = if !snapshot.contract_steer {
        (
            false,
            Some(codes::OC_CONTRACT_MISSING.to_owned()),
            Compatibility::Unsupported,
        )
    } else if matches!(
        send_decision.as_ref().map(|d| d.compatibility),
        Some(Compatibility::Unsupported)
    ) {
        (
            false,
            send_decision.as_ref().and_then(|d| d.reason_code.clone()),
            Compatibility::Unsupported,
        )
    } else if let Some(ref code) = pending_blocked {
        (false, Some(code.clone()), Compatibility::Supported)
    } else {
        #[cfg(any(windows, target_os = "macos"))]
        {
            if cfg!(windows) || snapshot.source_client.verified_peer().is_some() {
                match &send_decision {
                    Some(send) if send.allowed => match snapshot.local_queue_admission {
                        Some(local) if local.prioritize_admitted => {
                            if super::NATIVE_STEER_SEMANTICS_PROVEN {
                                (true, None, Compatibility::Supported)
                            } else {
                                (
                                    false,
                                    Some(codes::OC_GATE_SEMANTICS_UNPROVEN.to_owned()),
                                    Compatibility::Unknown,
                                )
                            }
                        }
                        Some(_) => (
                            false,
                            Some(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED.to_owned()),
                            Compatibility::Supported,
                        ),
                        None => (
                            false,
                            Some(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED.to_owned()),
                            Compatibility::Unknown,
                        ),
                    },
                    Some(send) => (false, send.reason_code.clone(), send.compatibility),
                    None => (
                        false,
                        Some(codes::OC_CONTRACT_MISSING.to_owned()),
                        Compatibility::Unknown,
                    ),
                }
            } else {
                match &send_decision {
                    Some(send) => (send.allowed, send.reason_code.clone(), send.compatibility),
                    None => (
                        false,
                        Some(codes::OC_CONTRACT_MISSING.to_owned()),
                        Compatibility::Unknown,
                    ),
                }
            }
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            match &send_decision {
                Some(send) => (send.allowed, send.reason_code.clone(), send.compatibility),
                None => (
                    false,
                    Some(codes::OC_CONTRACT_MISSING.to_owned()),
                    Compatibility::Unknown,
                ),
            }
        }
    };
    decisions.insert(
        "prioritize_outbox".to_owned(),
        OperationDecision {
            compatibility: prio_compat,
            allowed: prio_allowed,
            reason_code: prio_reason,
        },
    );

    // rebind_outbox: 按原冻结行重新派发，要求 Send 契约支持 + pending 就绪 +（Windows）独立子登记。
    let (rebind_allowed, rebind_reason, rebind_compat) = if matches!(
        send_decision.as_ref().map(|d| d.compatibility),
        Some(Compatibility::Unsupported)
    ) {
        (
            false,
            send_decision.as_ref().and_then(|d| d.reason_code.clone()),
            Compatibility::Unsupported,
        )
    } else if let Some(ref code) = pending_blocked {
        (
            false,
            Some(code.clone()),
            send_decision
                .as_ref()
                .map_or(Compatibility::Unknown, |d| d.compatibility),
        )
    } else {
        #[cfg(any(windows, target_os = "macos"))]
        {
            if cfg!(windows) || snapshot.source_client.verified_peer().is_some() {
                match &send_decision {
                    Some(send) if send.allowed => match snapshot.local_queue_admission {
                        Some(local) if local.rebind_admitted => {
                            (true, None, Compatibility::Supported)
                        }
                        Some(_) => (
                            false,
                            Some(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED.to_owned()),
                            Compatibility::Supported,
                        ),
                        None => (
                            false,
                            Some(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED.to_owned()),
                            Compatibility::Unknown,
                        ),
                    },
                    Some(send) => (false, send.reason_code.clone(), send.compatibility),
                    None => (
                        false,
                        Some(codes::OC_CONTRACT_MISSING.to_owned()),
                        Compatibility::Unknown,
                    ),
                }
            } else {
                match &send_decision {
                    Some(send) => (send.allowed, send.reason_code.clone(), send.compatibility),
                    None => (
                        false,
                        Some(codes::OC_CONTRACT_MISSING.to_owned()),
                        Compatibility::Unknown,
                    ),
                }
            }
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            match &send_decision {
                Some(send) => (send.allowed, send.reason_code.clone(), send.compatibility),
                None => (
                    false,
                    Some(codes::OC_CONTRACT_MISSING.to_owned()),
                    Compatibility::Unknown,
                ),
            }
        }
    };
    decisions.insert(
        "rebind_outbox".to_owned(),
        OperationDecision {
            compatibility: rebind_compat,
            allowed: rebind_allowed,
            reason_code: rebind_reason,
        },
    );

    // D24（2026-12-25 用户裁决）：在未取得可靠、终端可见且真正生效的原生 steer
    // 语义证据前，promote_inbox / steer / prioritize_outbox 统一关闭且不得保持
    // Compatibility::Supported（前端映射为 hidden 而非 disabled）。
    if !super::NATIVE_STEER_SEMANTICS_PROVEN {
        for key in ["promote_inbox", "steer", "prioritize_outbox"] {
            if let Some(decision) = decisions.get_mut(key) {
                decision.allowed = false;
                if decision.compatibility == Compatibility::Supported {
                    decision.compatibility = Compatibility::Unknown;
                }
                if decision.reason_code.is_none() {
                    decision.reason_code = Some(codes::OC_GATE_SEMANTICS_UNPROVEN.to_owned());
                }
            }
        }
    }

    decisions
}

/// 会话级/全局 pending 列表项 → 可展示字段。
///
/// **列表项不携带权威 state**：任务 0 实测（`followup/fixtures/g4.scope.json`）会话级与全局
/// 列表都只有 `id / sessionID / title / fields`，只有 detail 端点才回 `state.status`。
/// 因此 `PendingView::Form.state` 恒为 `"unknown"`，含义是「本次读没有带回状态」——
/// 既不是 `pending` 也不是 `answered`：手机端**不得**把它当成可答，
/// 也不得据此判断「已被另一端答完」。写入前的权威状态只能由任务 7 在派发时读 detail
/// （`state.status`）并用 `forms::same_form_context_for`（带**当前** binding token
/// 重算）固化后再决定是否写出；
/// 本层刻意不做 N+1 的 detail 预读（只读视图不做扇出，也不拿一个自己无权担保的状态）。
fn forms_from(value: &Value, session_id: &str) -> Result<(Vec<PendingForm>, bool), NativeError> {
    let items = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| contract_missing("native pending forms have no data array"))?;
    let mut forms = Vec::with_capacity(items.len());
    let mut ids = HashSet::new();
    let mut trusted = true;
    for item in items {
        match ownership_of(item, session_id) {
            Ownership::Target => {}
            Ownership::OtherSession => continue,
            Ownership::Unassignable => {
                trusted = false;
                continue;
            }
        }
        let Ok(spec) = parse_bound_form(item) else {
            trusted = false;
            continue;
        };
        let title = item
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or(&spec.id)
            .to_string();
        if spec.id.trim().is_empty() || !ids.insert(spec.id.clone()) {
            trusted = false;
            continue;
        }
        forms.push(PendingForm {
            id: spec.id,
            title,
            fields: spec.fields,
            content_hash: spec.content_hash,
        });
    }
    Ok((forms, trusted))
}

/// 列表项归属：目标会话 / 已知其他会话 / 归属不可证。
///
/// 会话级与全局回退读共用本判定：全局集合里混着其他会话的条目是常态。三者语义不同：
/// * [`Ownership::Target`] 可展示、可派发；
/// * [`Ownership::OtherSession`] 过滤、不串写，但**可证不是目标会话**——不会污染
///   「目标请求不在列表里」这一负面证据；
/// * [`Ownership::Unassignable`]（`sessionID` 缺失或非字符串）归属不可证：不能猜成目标
///   会话，也不能用于「请求已消失」的终态推断（R3）。只留一条 debug 日志（含条目 `id`，
///   不含标题/正文），单条脏数据不得连坐整份视图。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ownership {
    Target,
    OtherSession,
    Unassignable,
}

fn ownership_of(item: &Value, session_id: &str) -> Ownership {
    match item.get("sessionID").and_then(Value::as_str) {
        Some(found) if found == session_id => Ownership::Target,
        Some(_) => Ownership::OtherSession,
        None => {
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("<missing id>");
            log::debug!("opencode native pending item {id} has no string sessionID; unowned");
            Ownership::Unassignable
        }
    }
}

pub(super) fn permission_context_token(
    binding: &str,
    project: Option<&str>,
    id: &str,
    scope: &str,
) -> String {
    context_token(
        binding,
        "permission",
        id,
        &serde_json::json!([project, scope]).to_string(),
    )
}

pub(super) fn permission_scope(item: &Value) -> String {
    serde_json::json!([
        item.get("sessionID"),
        item.get("projectID"),
        item.get("action"),
        item.get("resources"),
        item.get("save")
    ])
    .to_string()
}

struct PendingPermission {
    scope: String,
    id: String,
    title: String,
    /// 原生条目 `save` 须为完整的非空字符串数组，畸形时不提供永久授权。
    /// 它是「永久允许」真正落盘的规则模式来源；`resources` 只是本次请求的资源。
    save_patterns: Vec<String>,
}

/// 待处理审批列表 → 可展示字段 + **负面证据可信度**。
///
/// 可信度聚合规则：列表里只要有任一条目归属不可证（[`Ownership::Unassignable`]），整份
/// 列表就不能用于「目标 requestId 已不在 pending」的否定推断——那条不可证项可能正是
/// 目标请求，只是归属字段坏了。已知其他会话的条目可证不是目标请求，过滤它们**不**降低
/// 可信度；空列表（读成功、无不可证项）是可信的负面证据。
fn permissions_from(
    value: &Value,
    session_id: &str,
) -> Result<(Vec<PendingPermission>, bool), NativeError> {
    let items = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| contract_missing("native pending permissions have no data array"))?;
    let mut permissions = Vec::with_capacity(items.len());
    let mut ids = HashSet::new();
    let mut trusted = true;
    for item in items {
        match ownership_of(item, session_id) {
            Ownership::Target => {}
            Ownership::OtherSession => continue,
            Ownership::Unassignable => {
                trusted = false;
                continue;
            }
        }
        let Some(id) = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        else {
            trusted = false;
            continue;
        };
        let action = item.get("action").and_then(Value::as_str);
        let resources: Vec<&str> = item
            .get("resources")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        // 永久规则模式：缺失或任一条目畸形就不展示可保存范围，避免只展示部分模式。
        // 与 `resources` 分开保留——always 比对的是模式，不是本次请求的资源。
        let save_patterns = super::actions::save_patterns_of(item);
        let title = match (action, resources.is_empty()) {
            (Some(action), false) => format!("{action} {}", resources.join(", ")),
            (Some(action), true) => action.to_string(),
            (None, false) => resources.join(", "),
            (None, true) => id.to_string(),
        };
        if !ids.insert(id) {
            trusted = false;
            continue;
        }
        permissions.push(PendingPermission {
            scope: permission_scope(item),
            id: id.to_string(),
            title,
            save_patterns,
        });
    }
    Ok((permissions, trusted))
}

/// 全局 pending 读：必须带绑定目录的 deepObject scope，并核对回执的
/// `location.directory`——错目录的空列表不是「无待处理请求」的证据。
async fn scoped_read(
    client: &NativeClient,
    target: &NativeTarget,
    path: &str,
    native_scope: Option<&str>,
) -> Result<Value, NativeError> {
    // Windows 同一文件对象可能对应不同 OpenCode location；不要把 realpath 发回协议层。
    let directory = native_scope.map_or_else(
        || target.directory.to_string_lossy().into_owned(),
        str::to_owned,
    );
    let value = client
        .read_json(path, &[(SCOPE_QUERY_KEY.to_string(), directory)])
        .await?;
    // 阶段 (b)：回执缺 `location` 回显 ⇒ 无法证明本次读落在绑定作用域上。
    let echoed = value
        .pointer("/location/directory")
        .and_then(Value::as_str)
        .ok_or_else(pending_scope_mismatch)?;
    if native_scope.is_some_and(|scope| scope != echoed) {
        return Err(pending_scope_mismatch());
    }
    // 阶段 (c)：回执行必须能证明属于原会话目录（归一失败 = 不可能是已绑定目录）。
    let echoed = Path::new(echoed)
        .canonicalize()
        .map_err(|_| row_scope_unproven())?;
    if echoed != target.directory {
        return Err(row_scope_unproven());
    }
    Ok(value)
}

/// 当前运行回合（busy turn）的标识：仅在 `running` 态取最后一条消息 ID。
/// 另由正式 time.busy 防止消息滞留期间旧点击命中新回合，不使用轮询时间。
fn busy_turn_id(snapshot: &Snapshot) -> Option<&str> {
    if snapshot.runtime_state != "running" {
        return None;
    }
    snapshot
        .message_ids
        .values()
        .next_back()
        .map(String::as_str)
}

/// 用原生会话时间、位置与项目锁定回合。消息页可能截断，不能把当前页最后一条当作回合。
/// 只有创建时间而未开始回合时，额外要求同会话单页已证空。
fn inbox_turn_revision(native: &Value, sid: &str, empty: bool) -> Option<String> {
    let root = native.get("data").unwrap_or(native);
    // 200 也可能明确拒读，不能用同时返回的旧会话对象签署撤回。
    if [native, root]
        .iter()
        .any(|v| v.get("error").is_some_and(|error| !error.is_null()))
    {
        return None;
    }
    let running = match super::actions::session_activity_for_write(native, sid) {
        Ok(running) => running,
        Err(_) if empty && super::actions::is_session_time_unstarted(native, sid) => false,
        Err(_) => return None,
    };
    let time = &root["time"];
    Some(super::types::revision_digest(
        "oc-inbox-turn-v2",
        &[
            sid,
            if running { "running" } else { "idle" },
            &root["projectID"].to_string(),
            &root["location"]["directory"].to_string(),
            &time["created"].to_string(),
            &time["busy"].to_string(),
            &time["idle"].to_string(),
        ],
    ))
}

/// 仅检查 Prompt.FileAttachment 的事实。既不打开来源 URI，也不保留附件副本。
fn valid_inbox_file(file: &Value) -> bool {
    use base64::Engine as _;
    let Some(source) = file.get("source").and_then(Value::as_object) else {
        return false;
    };
    let source_valid = match source.get("type").and_then(Value::as_str) {
        Some("inline") => source.len() == 1,
        Some("uri") => {
            source.len() == 2
                && source
                    .get("uri")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty())
        }
        _ => false,
    };
    source_valid
        && file
            .get("mime")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        && file
            .get("data")
            .and_then(Value::as_str)
            .is_some_and(|s| base64::engine::general_purpose::STANDARD.decode(s).is_ok())
        && ["name", "description"]
            .iter()
            .all(|key| file.get(*key).is_none_or(Value::is_string))
        && file
            .get("mention")
            .is_none_or(|m| m["text"].is_string() && m["start"].is_number() && m["end"].is_number())
}

/// 旧形态顶层文字、新形态 payload 共享校验。重复字段必须同值，缺失和 null 分开处理。
fn inbox_user_fields(item: &Value) -> Option<(&str, usize)> {
    if item.get("payload").is_some_and(|p| !p.is_object()) {
        return None;
    }
    let field = |key: &str| {
        let top = item.get(key);
        let nested = item["payload"].get(key);
        if top.is_some() && nested.is_some() && top != nested {
            return None;
        }
        Some(top.or(nested))
    };
    let text = field("text")??.as_str()?;
    let count = match field("files")? {
        None => 0,
        Some(value) => {
            let files = value.as_array()?;
            if !files.iter().all(valid_inbox_file) {
                return None;
            }
            files.len()
        }
    };
    (!text.trim().is_empty() || count > 0).then_some((text, count))
}

async fn read_inbox(
    client: &NativeClient,
    target: &NativeTarget,
    records: &[Value],
    turn: Option<&str>,
    retract: &mut RetractRead,
) -> Result<Vec<InboxView>, NativeError> {
    let value = client
        .read_json(
            &format!("/api/session/{}/inbox", segment(&target.session_id)?),
            &[],
        )
        .await?;
    retract.observe_inbox(&value, &target.session_id);
    project_inbox(value, target, records, turn)
}

pub(super) fn project_inbox(
    mut value: Value,
    target: &NativeTarget,
    records: &[Value],
    turn: Option<&str>,
) -> Result<Vec<InboxView>, NativeError> {
    // serde_json 启用了 preserve_order。只规范对象键，不改变文件数组顺序。
    value.sort_all_objects();
    let items = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| contract_missing("native inbox has no data array"))?;
    if value
        .get("sessionID")
        .is_some_and(|sid| sid != &target.session_id)
        || value.get("error").is_some_and(|error| !error.is_null())
    {
        return Err(contract_missing("native inbox response is ambiguous"));
    }
    let recorded: HashSet<_> = records
        .iter()
        .flat_map(|record| [record.get("id"), record.pointer("/info/id")])
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut ids = HashSet::new();
    let mut inbox = Vec::with_capacity(items.len());
    for item in items {
        // DELETE 只按 ID 定位，系统项与用户项重号也有歧义。
        if let Some(id) = item.get("id").and_then(Value::as_str) {
            if !ids.insert(id) {
                return Err(contract_missing("native inbox item is ambiguous"));
            }
        }
        if item["type"] != "user" {
            continue;
        }
        let id = item["id"]
            .as_str()
            .filter(|id| segment(id).is_ok())
            .ok_or_else(|| contract_missing("native inbox item has no valid id"))?;
        if item
            .get("sessionID")
            .is_some_and(|sid| sid != &target.session_id)
            || item
                .pointer("/payload/sessionID")
                .is_some_and(|sid| sid != &target.session_id)
            || item.pointer("/payload/id").is_some_and(|other| other != id)
            || item
                .pointer("/payload/delivery")
                .is_some_and(|other| other != &item["delivery"])
            || item
                .get("time")
                .is_some_and(|time| !time["created"].is_number())
        {
            return Err(contract_missing("native inbox item identity is invalid"));
        }
        let (text, attachment_count) = inbox_user_fields(item)
            .ok_or_else(|| contract_missing("native inbox payload is ambiguous"))?;
        let delivery = match item.get("delivery").and_then(Value::as_str) {
            Some("queue") => DeliveryKind::Queue,
            Some("steer") => DeliveryKind::Steer,
            _ => return Err(contract_missing("native inbox delivery word is not known")),
        };
        let object_revision = turn.filter(|_| !recorded.contains(id)).map(|turn| {
            super::types::compute_inbox_object_revision(&target.session_id, item, turn)
        });
        inbox.push(InboxView {
            retract_block: None,
            retract_receipt_available: None,
            id: id.to_string(),
            text: text.to_string(),
            attachment_count,
            delivery,
            state: inbox_state_word(delivery).into(),
            object_revision,
        });
    }
    Ok(inbox)
}

/// 展示会合并跨页记录并隐藏系统项。撤回需在丢弃原始包之前分别留下
/// 可独立证明的消费、仍在原队列的 ID，以及本次是否读错。缺证与反证不能互换。
#[derive(Default)]
pub(super) struct RetractRead {
    pub(super) valid: bool,
    pub(super) delivered: HashSet<String>,
    pub(super) present: HashSet<String>,
}

impl RetractRead {
    fn envelope<'a>(page: &'a Value, sid: &str) -> Option<&'a Vec<Value>> {
        if !page["error"].is_null() || page.get("sessionID").is_some_and(|id| id != sid) {
            return None;
        }
        page["data"].as_array()
    }

    fn row_id<'a>(row: &'a Value, sid: &str) -> Option<&'a str> {
        let id = row["id"].as_str().filter(|id| segment(id).is_ok())?;
        (row.get("sessionID").is_none_or(|s| s == sid)
            && row.pointer("/info/sessionID").is_none_or(|s| s == sid)
            && row.pointer("/info/id").is_none_or(|other| other == id))
        .then_some(id)
    }

    pub(super) fn observe_page(&mut self, page: &Value, sid: &str) {
        let Some(rows) = Self::envelope(page, sid) else {
            self.valid = false;
            return;
        };
        self.valid &= !matches!(next_cursor(page), PageCursor::Empty);
        for row in rows {
            let Some(id) = Self::row_id(row, sid) else {
                self.valid = false;
                continue;
            };
            if !Self::message_valid(row) {
                self.valid = false;
                continue;
            }
            if row["type"] == "user" {
                self.delivered.insert(id.to_owned());
            } else {
                // 同 ID 但不是用户消息也与取消冲突，不能说已经投递。
                self.present.insert(id.to_owned());
            }
        }
    }

    // 2.6.6 的会话内失败属于消息内容。只有三种消息声明了 Session.StructuredError。
    fn message_valid(row: &Value) -> bool {
        let Some(kind) = row["type"].as_str().filter(|s| !s.is_empty()) else {
            return false;
        };
        let error = &row["error"];
        if error.is_null() {
            return match kind {
                "user" => row["text"].is_string(),
                "compaction" => row["status"] != "failed",
                _ => true,
            };
        }
        if !row["time"]["created"].is_number()
            || !error["type"].is_string()
            || !error["message"].is_string()
            || !error.as_object().is_some_and(|o| {
                o.keys().all(|k| {
                    matches!(
                        k.as_str(),
                        "type" | "message" | "status" | "response" | "retryAfterMs"
                    )
                })
            })
            || error
                .get("status")
                .is_some_and(|v| !v.as_u64().is_some_and(|n| (100..=599).contains(&n)))
            || error
                .get("retryAfterMs")
                .is_some_and(|v| !v.as_u64().is_some_and(|n| n <= 9_007_199_254_740_991))
            || error.get("response").is_some_and(|v| {
                !v["body"].is_string() || !v.as_object().is_some_and(|o| o.len() == 1)
            })
        {
            return false;
        }
        match kind {
            "idle" => matches!(
                row["outcome"].as_str(),
                Some("succeeded" | "interrupted" | "failed")
            ),
            "assistant" => {
                row["agent"].is_string()
                    && row["model"]["id"].is_string()
                    && row["model"]["providerID"].is_string()
                    && row["content"].is_array()
            }
            "compaction" => {
                row["status"] == "failed"
                    && matches!(row["reason"].as_str(), Some("auto" | "manual"))
            }
            _ => false,
        }
    }

    pub(super) fn observe_inbox(&mut self, value: &Value, sid: &str) {
        let Some(rows) = Self::envelope(value, sid) else {
            self.valid = false;
            return;
        };
        for row in rows {
            let Some(id) = Self::row_id(row, sid) else {
                self.valid = false;
                continue;
            };
            if !row["error"].is_null()
                || !matches!(
                    row["type"].as_str(),
                    Some("user" | "synthetic" | "compaction" | "move")
                )
            {
                self.valid = false;
                continue;
            }
            self.present.insert(id.to_owned());
        }
    }
}

/// 从原会话 GET 只保留回合与作用域摘要。只有创建时间时，临写前还须同连接严格证空。
pub(super) struct InboxCheck {
    turn: String,
    requires_empty: bool,
    pub(super) read_messages: bool,
}

impl InboxCheck {
    pub(super) fn new(
        native: &Value,
        sid: &str,
        capabilities: &Capabilities,
    ) -> Result<Self, NativeError> {
        let read_messages = capability_allowed(capabilities, NativeOperationId::ReadMessages);
        let requires_empty = super::actions::is_session_time_unstarted(native, sid);
        let turn = inbox_turn_revision(native, sid, read_messages)
            .ok_or_else(|| contract_missing("native inbox turn is not established"))?;
        Ok(Self {
            turn,
            requires_empty,
            read_messages,
        })
    }

    pub(super) fn message_query() -> [(String, String); 2] {
        [
            ("limit".into(), MESSAGE_LIMIT.to_string()),
            ("order".into(), "desc".into()),
        ]
    }

    /// 历史只作已消费反证，不能从未命中推断未投递。缺契约时不探消息接口。
    pub(super) fn current_revision(
        &self,
        target: &NativeTarget,
        item_id: &str,
        page: Option<Value>,
        inbox: Value,
    ) -> Result<Option<String>, NativeError> {
        if self.read_messages != page.is_some() {
            return Err(contract_missing(
                "native inbox message check is unavailable",
            ));
        }
        let (records, empty) = if let Some(page) = page.as_ref() {
            let records = page
                .get("data")
                .and_then(Value::as_array)
                .ok_or_else(|| contract_missing("native message page has no data array"))?;
            let mut read = RetractRead {
                valid: true,
                ..Default::default()
            };
            read.observe_page(page, &target.session_id);
            if !read.valid {
                return Err(contract_missing("native message page is ambiguous"));
            }
            let empty = records.is_empty()
                && matches!(next_cursor(page), PageCursor::End)
                && page.pointer("/cursor/previous").is_none_or(Value::is_null);
            (records.as_slice(), empty)
        } else {
            (&[][..], false)
        };
        if self.requires_empty && !empty {
            return Ok(None);
        }
        Ok(project_inbox(inbox, target, records, Some(&self.turn))?
            .into_iter()
            .find(|item| item.id == item_id)
            .and_then(|item| item.object_revision))
    }
}

/// 预留后、以及旧单槽路径认领前，始终按原目标复读。逐窗末次核对由封存连接执行。
pub(super) async fn current_inbox_revision(
    snapshot: &DispatchSnapshot,
    native: &Value,
    item_id: &str,
) -> Result<Option<String>, NativeError> {
    let client = &snapshot.source_client;
    let target = &snapshot.target;
    let check = InboxCheck::new(native, &target.session_id, &snapshot.capabilities)?;
    let path = format!("/api/session/{}", segment(&target.session_id)?);
    let page = if check.read_messages {
        Some(
            client
                .read_json(&format!("{path}/message"), &InboxCheck::message_query())
                .await?,
        )
    } else {
        None
    };
    let inbox = client.read_json(&format!("{path}/inbox"), &[]).await?;
    check.current_revision(target, item_id, page, inbox)
}

/// inbox 项的状态词（前端文案的唯一分派依据）。
///
/// 用户现场教训（2026-11-22）：`steer` 项已被受理、正在交给当前回合，却被统一写成
/// 「排队中（agent 空闲后处理）」，看起来像消息没发出去。两种投递方式必须给不同的词：
/// `queue` 才是在排队等待，`steer` 是已受理并在当前回合交付。
fn inbox_state_word(delivery: DeliveryKind) -> &'static str {
    match delivery {
        DeliveryKind::Queue => "waiting",
        DeliveryKind::Steer => "steering",
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use serde_json::{json, Value};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::broadcast;

    use super::*;
    use crate::remote::pairing::DeviceStore;
    use crate::services::opencode_native::types::{codes, DiscoveryInput, PendingView};
    use crate::session::{AgentType, ProcessForm, Session, SessionStatus};
    use std::collections::HashMap;
    use tokio::sync::Notify;

    mod route_race_tests {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/services/opencode_native/projection_route_race_tests.rs"
        ));
    }

    #[cfg(windows)]
    mod windows_projection_tests {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/services/opencode_native/windows_projection_tests.rs"
        ));
    }

    #[test]
    fn desktop_binding_requires_server_and_session_argv() {
        let args = vec![
            "/Users/me/.opencode/bin/opencode".to_string(),
            "--server".to_string(),
            "http://127.0.0.1:49374/".to_string(),
            "--session".to_string(),
            "ses_test".to_string(),
            "/Users/me".to_string(),
        ];
        assert!(desktop_argv_matches(
            &args,
            "ses_test",
            "http://127.0.0.1:49374"
        ));
        assert!(!desktop_argv_matches(
            &args,
            "ses_other",
            "http://127.0.0.1:49374"
        ));
        assert!(!desktop_argv_matches(
            &args,
            "ses_test",
            "http://127.0.0.1:49375"
        ));
        let mut stdio = args.clone();
        stdio.retain(|arg| arg != "--server" && arg != "http://127.0.0.1:49374/");
        assert!(!desktop_argv_matches(
            &stdio,
            "ses_test",
            "http://127.0.0.1:49374"
        ));
        let wrong_exe = vec![
            "/usr/bin/sleep".to_string(),
            "--server".to_string(),
            "http://127.0.0.1:49374".to_string(),
            "--session".to_string(),
            "ses_test".to_string(),
        ];
        assert!(!desktop_argv_matches(
            &wrong_exe,
            "ses_test",
            "http://127.0.0.1:49374"
        ));
    }

    #[test]
    fn r3_joint8_unknown_effect() {
        for rules in [
            json!([{"action":"read","resource":"*","effect":"unknown"}]),
            json!(null),
        ] {
            assert!(!permission_rules_from(&json!({"permissions":rules})).1);
        }
    }

    #[test]
    fn r3_joint8_invisible_bad_rule() {
        let mut items = vec![json!({"action":"read","resource":"file","effect":"ask"}); 100];
        assert!(permission_rules_from(&json!({"permissions":items})).1);
        items.push(json!({"action":"read"}));
        assert!(!permission_rules_from(&json!({"data":{"permissions":items}})).1);
    }

    #[test]
    fn permission_rules_are_raw_and_unknown_shape_is_not_inferred() {
        let native = json!({
            "data": {
                "permissions": [
                    { "action": "read", "resource": "*.env", "effect": "ask" },
                    { "action": "edit", "resource": "*", "effect": "deny" }
                ]
            }
        });
        let (rules, known) = permission_rules_from(&native);
        assert!(known);
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].action, "read");
        assert_eq!(rules[0].effect, "ask");
        assert_eq!(rules[1].resource, "*");

        let (empty, known) = permission_rules_from(&json!({ "data": {} }));
        assert!(known && empty.is_empty());
        let (bad, known) =
            permission_rules_from(&json!({ "data": { "permissions": [{"action": "read"}] } }));
        assert!(!known);
        assert!(bad.is_empty());
    }

    #[test]
    fn running_service_count_blocks_cross_directory_multi_instance() {
        let cmd = |parts: &[&str]| {
            parts
                .iter()
                .map(|part| (*part).to_string())
                .collect::<Vec<_>>()
        };
        let one = vec![
            (
                "opencode".to_string(),
                cmd(&["opencode", "serve", "--service"]),
            ),
            (
                "opencode".to_string(),
                cmd(&["opencode", "serve", "--stdio", "--port", "0"]),
            ),
        ];
        assert_eq!(running_service_count(one.into_iter()), 1);
        let second_image = if cfg!(windows) {
            "OpenCode.EXE"
        } else {
            "opencode"
        };
        let two_dirs = vec![
            (
                "opencode".to_string(),
                cmd(&["opencode", "serve", "--service"]),
            ),
            (
                second_image.to_string(),
                cmd(&["opencode", "serve", "--port", "59991"]),
            ),
        ];
        assert_eq!(running_service_count(two_dirs.into_iter()), 2);
    }

    #[test]
    fn scope_fixture_modes_do_not_pollute_running_service_counts() {
        use super::scope_fixture_modes::{SCOPE_REPLACE_MODE, SCOPE_SERVE_MODE};
        let cmd = |parts: &[&str]| {
            parts
                .iter()
                .map(|part| (*part).to_owned())
                .collect::<Vec<_>>()
        };
        let actual = cmd(&["opencode", "serve", "--service"]);
        let fixture = cmd(&["opencode", SCOPE_SERVE_MODE]);
        let replacement = cmd(&["opencode", SCOPE_REPLACE_MODE, "different"]);
        assert!(is_running_service(&actual));
        assert!(!is_running_service(&fixture));
        assert!(!is_running_service(&replacement));
        let records = [actual, fixture, replacement];
        assert_eq!(
            running_service_count(
                records
                    .iter()
                    .cloned()
                    .map(|args| ("opencode".to_owned(), args))
            ),
            1
        );
        let project = std::env::temp_dir();
        assert_eq!(
            conflicting_service_count(
                records.into_iter().map(|args| (
                    "opencode".to_owned(),
                    args,
                    Some(project.clone())
                )),
                &project
            ),
            1
        );
    }

    #[test]
    fn service_conflict_counts_only_serve_processes_in_same_directory() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let project = project.canonicalize().unwrap();
        let other = temp.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        let other = other.canonicalize().unwrap();
        let cmd = |parts: &[&str]| {
            parts
                .iter()
                .map(|part| (*part).to_string())
                .collect::<Vec<_>>()
        };
        let one = vec![
            (
                "opencode".to_string(),
                cmd(&["opencode", "serve", "--service"]),
                Some(project.clone()),
            ),
            (
                "opencode".to_string(),
                cmd(&["opencode", "serve", "--stdio", "--port", "0"]),
                Some(project.clone()),
            ),
        ];
        assert_eq!(conflicting_service_count(one.into_iter(), &project), 1);
        let two = vec![
            (
                "opencode".to_string(),
                cmd(&["opencode", "serve", "--service"]),
                Some(project.clone()),
            ),
            (
                "opencode".to_string(),
                cmd(&["opencode", "serve", "--port", "0"]),
                Some(project.clone()),
            ),
            (
                "opencode".to_string(),
                cmd(&["opencode", "serve", "--service"]),
                Some(other.clone()),
            ),
        ];
        assert_eq!(conflicting_service_count(two.into_iter(), &project), 2);
    }

    /// 单次请求阻塞闸：把一次 inbox 读按在「已开始、未应答」之间，用来制造
    /// 「旧监听的在途投影跨过 pause」的确定性交错（测试专用，不进生产路径）。
    pub(super) struct Hold {
        armed: AtomicBool,
        started: Notify,
        release: Notify,
    }

    impl Hold {
        fn new() -> Self {
            Self {
                armed: AtomicBool::new(true),
                started: Notify::new(),
                release: Notify::new(),
            }
        }

        pub(super) async fn pass(&self) {
            if self.armed.swap(false, Ordering::SeqCst) {
                self.started.notify_one();
                self.release.notified().await;
            }
        }
    }

    #[derive(Default)]
    pub(super) struct PumpRetireHold {
        pub(super) started: Notify,
        pub(super) release: Notify,
        pub(super) finished: Notify,
    }

    /// 认领与发布之间的同步闸，可在持有同步锁时使用。
    pub(super) struct ThreadHold {
        started: Notify,
        released: Mutex<bool>,
        wake: std::sync::Condvar,
    }

    impl ThreadHold {
        fn new() -> Self {
            Self {
                started: Notify::new(),
                released: Mutex::new(false),
                wake: std::sync::Condvar::new(),
            }
        }

        pub(super) fn pass(&self) {
            let released = self.released.lock().unwrap();
            self.started.notify_one();
            let (released, timeout) = self
                .wake
                .wait_timeout_while(released, Duration::from_secs(15), |released| !*released)
                .unwrap();
            assert!(*released && !timeout.timed_out(), "测试同步闸未被放行");
        }

        fn release(&self) {
            *self.released.lock().unwrap() = true;
            self.wake.notify_one();
        }
    }

    /// 测试专用凭据：任何错误文案/日志里出现即失败。
    const PASSWORD: &str = "s3cret-credential-value";
    const SERVICE_ID: &str = "87bd7e45-27bf-490d-bced-58d79c108910";
    const PID: u32 = 60541;
    const STARTED_AT_MS: i64 = 1_793_289_345_000;
    const SESSION_ID: &str = "ses_fixture_0001";
    const SSE_HEAD: &str =
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: keep-alive\r\n\r\n";
    /// 等待后台（SSE 建连、重建、释放）完成的窗口：只用来等真实网络事件，不缩短实现预算。
    const WAIT: Duration = Duration::from_secs(5);

    fn process_fact() -> Arc<dyn Fn(u32) -> Option<i64> + Send + Sync> {
        Arc::new(|pid: u32| {
            Some(if pid == PID {
                STARTED_AT_MS
            } else {
                STARTED_AT_MS + 60_000
            })
        })
    }

    /// 一次已解析的请求：断言方法与目标都以线上真实请求为准（不看返回值自证）。
    #[derive(Clone, Debug)]
    struct Request {
        method: String,
        target: String,
        /// 请求体（keep-alive 正确性本就要求读尽；F12 探针回声用例需要标题内容）。
        body: String,
    }

    impl Request {
        fn path(&self) -> &str {
            self.target.split('?').next().unwrap_or("")
        }
    }

    /// T3 真服务纯附件的正式记录与未知状态，均走生产读取函数。
    #[test]
    fn product_real_attachment_record_and_unknown_runtime_are_not_guessed() {
        let raw: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/opencode-native/product-messages.json"
        ))
        .unwrap();
        let mut records = raw["data"].as_array().unwrap().clone();
        // API 默认倒序；生产状态函数消费时间正序。
        records.reverse();
        assert_eq!(runtime_state(&records), "idle:failed");
        let user = records.iter().find(|v| v["type"] == "user").unwrap();
        assert_eq!(text_of(user), Some(""));
        assert_eq!(user["files"][0]["mime"], "text/plain");
        assert_eq!(
            runtime_state(&[serde_json::json!({"type":"future-state"})]),
            "unknown"
        );
        assert_eq!(
            runtime_state(&[serde_json::json!({"type":"idle","outcome":"future-outcome"})]),
            "idle:future-outcome"
        );
    }

    /// 服务端计数：写入次数用来证明只读，事件连接数用来证明「每代际最多一个上游」。
    #[derive(Default)]
    struct Counters {
        total: AtomicUsize,
        non_get: AtomicUsize,
        event_conns: AtomicUsize,
        event_closed: AtomicUsize,
    }

    /// 消息分页的游标回执形态（两种真实形态都要支持）。
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum CursorShape {
        /// Windows 2.2.2 实测：`"cursor": "<token>"` 标量。
        Scalar,
        /// Mac 2.0.22 证据：`"cursor": { "previous": ..., "next": ... }`。
        DeepObject,
    }

    /// 假 peer 的可变剧本：每个用例按相位改这里的字段。
    struct Script {
        session_id: String,
        directory: String,
        global_directory: String,
        pid: u32,
        openapi: String,
        /// 消息分页：下标即 cursor 序号（0 = 首页）。
        pages: Vec<Vec<Value>>,
        /// 游标回执形态（缺省 deepObject：既有夹具都是这个形状）。
        cursor_shape: CursorShape,
        /// 服务端**忽略** cursor、永远回默认页（「无进展」陷阱的线上形态）。
        cursor_stuck: bool,
        /// 指定下标页的 `next` 游标覆盖（造「重复 token」剧本）。
        cursor_override: HashMap<usize, Value>,
        /// 指定下标页的原始 `cursor` JSON 覆盖（不经 `CursorShape` 包装，测试畸形与多页对象形态）。
        raw_cursor_override: HashMap<usize, Value>,
        /// 该下标页返回 500（用于「部分历史」）。
        page_failure: Option<usize>,
        /// 该下标页返回 401（凭据代际消失，必须上抛）。
        page_unauthorized: Option<usize>,
        /// 模拟「单页体超限」：请求 `limit` ≥ 该值时，响应 JSON 追加
        /// `oversize_padding_bytes` 字节填充（只在 cursor 下标 ≥ `oversize_from_cursor`
        /// 的页生效）。用于在小夹具上触发客户端 `OC_RESPONSE_TOO_LARGE`。
        oversize_trigger_limit: Option<usize>,
        /// 超限剧本从哪个 cursor 下标开始生效（缺省 0 = 首页也超限）。
        oversize_from_cursor: usize,
        /// 超限剧本追加的填充字节数（测试预算比它小即可触发）。
        oversize_padding_bytes: usize,
        oversized_message_content_length: bool,
        /// `/api/info` 的状态码：非 200 用来制造一次真实的 401 作废。
        info_status: u16,
        event_status: u16,
        /// 会话级 form 列表的状态码：200 = 用 `forms`，其它 = 触发全局回退。
        session_forms_status: u16,
        forms: Vec<Value>,
        /// 全局 `/api/form` 的回执；None = 500。
        global_forms: Option<Value>,
        /// 会话级 permission 列表的状态码：200 = 用 `permissions`，其它 = 触发全局回退。
        session_permissions_status: u16,
        permissions: Vec<Value>,
        /// 全局 `/api/permission/request` 的 data（回执目录恒用 `global_directory`）。
        global_permissions: Vec<Value>,
        inbox: Vec<Value>,
        /// 测试闸：当下一次 inbox 读到达时先挂起，直到测试显式放行（其余阶段照常）。
        hold_inbox: Option<Arc<Hold>>,
        hold_openapi: Option<Arc<Hold>>,
        hold_detail: Option<Arc<Hold>>,
        form_metadata: Option<Value>,
        session_model: Option<Value>,
        hold_agent: Option<Arc<Hold>>,
        agent_response: Option<Value>,
        session_gets: usize,
        second_session_id: Option<String>,
        second_session_directory: Option<String>,
        /// 第 N 次（1-based）`/api/info` GET 到达时挂起一次（F12 回声窗口用例：
        /// 在「最后一次通道终验」与提交之间翻转新鲜观察）。
        hold_info: Option<(Arc<Hold>, usize)>,
        info_gets: usize,
        /// 写门探针会话（F12）：`POST /api/session`（title=probe:tuvis）创建；
        /// GET 回标题；PATCH 覆盖写标题，`auto_ack` 时把 challenge 翻转为合法 ack。
        probe: Option<ProbeSlot>,
    }

    /// 探针会话槽位（F12 测试面）。
    #[derive(Clone)]
    struct ProbeSlot {
        id: String,
        title: String,
        /// 自动 ack 的锁定 TUI pid（challenge → ack 的翻转依据）。
        ack_pid: u32,
        auto_ack: bool,
    }

    impl Script {
        fn with_agent_read_contract(mut self) -> Self {
            let product: Value = serde_json::from_str(
                &std::fs::read_to_string(format!(
                    "{}/tests/fixtures/opencode-native/product-openapi-2.2.5.json",
                    env!("CARGO_MANIFEST_DIR")
                ))
                .expect("读取真实 OpenAPI 夹具"),
            )
            .expect("解析真实 OpenAPI 夹具");
            let mut doc: Value = serde_json::from_str(&self.openapi).expect("解析 OpenAPI 夹具");
            doc["paths"]["/api/session/{sessionID}"]["get"] =
                product["paths"]["/api/session/{sessionID}"]["get"].clone();
            doc["paths"]["/api/agent"] = product["paths"]["/api/agent"].clone();
            for name in [
                "Session.Info",
                "Session.ID",
                "Location.PublicRef",
                "AbsolutePath",
                "Agent.Info",
                "Agent.ID",
            ] {
                doc["components"]["schemas"][name] = product["components"]["schemas"][name].clone();
            }
            self.openapi = doc.to_string();
            self
        }

        fn new(directory: &Path) -> Self {
            let directory = directory.to_string_lossy().to_string();
            Self {
                session_id: SESSION_ID.to_string(),
                global_directory: directory.clone(),
                directory,
                pid: PID,
                openapi: std::fs::read_to_string(format!(
                    "{}/tests/fixtures/opencode-native/openapi.contract.json",
                    env!("CARGO_MANIFEST_DIR")
                ))
                .expect("读取 openapi 夹具"),
                pages: vec![Vec::new()],
                cursor_shape: CursorShape::DeepObject,
                cursor_stuck: false,
                cursor_override: HashMap::new(),
                raw_cursor_override: HashMap::new(),
                page_failure: None,
                page_unauthorized: None,
                oversize_trigger_limit: None,
                oversize_from_cursor: 0,
                oversize_padding_bytes: 0,
                oversized_message_content_length: false,
                info_status: 200,
                event_status: 200,
                session_forms_status: 200,
                forms: Vec::new(),
                global_forms: None,
                session_permissions_status: 200,
                permissions: Vec::new(),
                global_permissions: Vec::new(),
                inbox: Vec::new(),
                hold_inbox: None,
                hold_openapi: None,
                hold_detail: None,
                form_metadata: None,
                session_model: None,
                hold_agent: None,
                agent_response: None,
                session_gets: 0,
                second_session_id: None,
                second_session_directory: None,
                hold_info: None,
                info_gets: 0,
                probe: None,
            }
        }
    }

    struct Shared {
        script: Mutex<Script>,
        counters: Counters,
        log: Mutex<Vec<Request>>,
        events: broadcast::Sender<()>,
        endpoint: String,
    }

    /// 手写回环假 peer：手写 HTTP/1.1 应答，支持 keep-alive 与一条长连 SSE。
    struct Peer {
        shared: Arc<Shared>,
        port: u16,
    }

    impl Peer {
        async fn start(script: Script) -> Self {
            let listener = TcpListener::bind(("127.0.0.1", 0))
                .await
                .expect("bind peer");
            let port = listener.local_addr().expect("local addr").port();
            let (events, _) = broadcast::channel(16);
            let shared = Arc::new(Shared {
                script: Mutex::new(script),
                counters: Counters::default(),
                log: Mutex::new(Vec::new()),
                events,
                endpoint: format!("http://127.0.0.1:{port}"),
            });
            let accepted = Arc::clone(&shared);
            tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let shared = Arc::clone(&accepted);
                    tokio::spawn(async move { serve_connection(&mut stream, shared).await });
                }
            });
            Self { shared, port }
        }

        fn set(&self, edit: impl FnOnce(&mut Script)) {
            edit(&mut self.shared.script.lock().unwrap());
        }

        fn log(&self) -> Vec<Request> {
            self.shared.log.lock().unwrap().clone()
        }

        fn total(&self) -> usize {
            self.shared.counters.total.load(Ordering::SeqCst)
        }

        fn non_get(&self) -> usize {
            self.shared.counters.non_get.load(Ordering::SeqCst)
        }

        fn event_conns(&self) -> usize {
            self.shared.counters.event_conns.load(Ordering::SeqCst)
        }

        fn event_closed(&self) -> usize {
            self.shared.counters.event_closed.load(Ordering::SeqCst)
        }

        /// 向已建立的事件流推一帧（触发一次只读重建）。
        fn push_event(&self) {
            let _ = self.shared.events.send(());
        }

        /// F12：武装「从现在起第 `delta` 次 `/api/info` GET」挂起闸（一次性）。
        fn arm_info_hold_after(&self, delta: usize) -> Arc<Hold> {
            let hold = Arc::new(Hold::new());
            let mut script = self.shared.script.lock().unwrap();
            script.hold_info = Some((Arc::clone(&hold), script.info_gets + delta));
            hold
        }

        /// F12：开探针面（创建/读/写端点可用），`ack_pid` = 自动 ack 的锁定 TUI pid。
        fn arm_probe(&self, ack_pid: u32) {
            self.shared.script.lock().unwrap().probe = Some(ProbeSlot {
                id: "ses_probe_tuvis".to_string(),
                title: "probe:tuvis".to_string(),
                ack_pid,
                auto_ack: true,
            });
        }
    }

    async fn serve_connection(stream: &mut TcpStream, shared: Arc<Shared>) {
        loop {
            let Some(request) = read_request(stream).await else {
                return;
            };
            shared.counters.total.fetch_add(1, Ordering::SeqCst);
            if request.method != "GET" {
                shared.counters.non_get.fetch_add(1, Ordering::SeqCst);
            }
            let path = request.path().to_string();
            let query = request
                .target
                .split_once('?')
                .map(|(_, query)| query.to_string())
                .unwrap_or_default();
            // F12 探针回声面（写门传输的三条端点）：POST /api/session 建探针；
            // GET 探针回标题；PATCH 覆盖写标题（auto_ack 时 challenge → 合法 ack）。
            // 在日志登记之前分诊（request 随后被 move 进日志）。
            let probe_hit = probe_reply(&shared, &request);
            shared.log.lock().unwrap().push(request);
            if let Some(reply) = probe_hit {
                if write_json(stream, reply.0, &reply.1).await.is_err() {
                    return;
                }
                continue;
            }
            if path == "/api/event" {
                shared.counters.event_conns.fetch_add(1, Ordering::SeqCst);
                let status = shared.script.lock().unwrap().event_status;
                if status != 200 {
                    let _ = write_json(stream, status, "{}").await;
                    return;
                }
                serve_events(stream, &shared.events).await;
                shared.counters.event_closed.fetch_add(1, Ordering::SeqCst);
                return;
            }
            // 测试闸只拦「最后一次读」（inbox）：旧 view 读完消息后才被按在这里，
            // 放行后它会直接走到 commit——正是代际检查必须拦住的窗口。
            let hold = {
                let script = shared.script.lock().unwrap();
                if path == format!("/api/session/{}/inbox", script.session_id) {
                    script.hold_inbox.clone()
                } else if path == OPENAPI_PATH {
                    script.hold_openapi.clone()
                } else if path == format!("/api/session/{}/form/frm-test", script.session_id) {
                    script.hold_detail.clone()
                } else if path == "/api/agent" {
                    script.hold_agent.clone()
                } else {
                    None
                }
            };
            if let Some(hold) = hold {
                hold.pass().await;
            }
            // /api/info 的第 N 次 GET 挂起一次（先计数再按需取闸，未到序号装回）。
            if path == "/api/info" {
                let hold = {
                    let mut script = shared.script.lock().unwrap();
                    script.info_gets += 1;
                    let armed = script.hold_info.take();
                    match armed {
                        Some((hold, nth)) if script.info_gets == nth => Some(hold),
                        Some((hold, nth)) => {
                            script.hold_info = Some((hold, nth));
                            None
                        }
                        None => None,
                    }
                };
                if let Some(hold) = hold {
                    hold.pass().await;
                }
            }
            let oversized_message = {
                let script = shared.script.lock().unwrap();
                script.oversized_message_content_length
                    && path == format!("/api/session/{}/message", script.session_id)
            };
            if oversized_message {
                // The client must stop at the production length cap without reading the body.
                let length = MAX_RESPONSE_BYTES + 1;
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(header.as_bytes()).await;
                return;
            }
            let (status, body) = reply(&shared, &path, &query);
            if write_json(stream, status, &body).await.is_err() {
                return;
            }
        }
    }

    /// F12 写门探针回声面：生产门传输打的三条端点的假服务实现。
    ///
    /// * `POST /api/session`（title=`probe:tuvis`）→ 建探针会话，回 `{"data":{"id":…}}`；
    /// * `GET /api/session/{probe}` → `{"data":{"id","title"}}`（既有会话读同形）；
    /// * `PATCH /api/session/{probe}` → 覆盖标题；`auto_ack` 时把 challenge 翻转为
    ///   `ack:{nonce}:{ack_pid}:{acktime}`（模拟插件读到 challenge 后的槽位翻转）。
    ///
    /// 仅当请求命中探针槽位（或建探针）时返回 `Some`，其余请求交回主 `reply`。
    fn probe_reply(shared: &Shared, request: &Request) -> Option<(u16, String)> {
        const PROBE_TITLE: &str = "probe:tuvis";
        let mut script = shared.script.lock().unwrap();
        if request.method == "POST" && request.path() == "/api/session" {
            if !request.body.contains(PROBE_TITLE) {
                return None;
            }
            let slot = script
                .probe
                .get_or_insert_with(|| ProbeSlot {
                    id: "ses_probe_tuvis".to_string(),
                    title: PROBE_TITLE.to_string(),
                    ack_pid: 0,
                    auto_ack: false,
                })
                .clone();
            return Some((200, json!({ "data": { "id": slot.id } }).to_string()));
        }
        let slot_id = script.probe.as_ref().map(|slot| slot.id.clone())?;
        let slot_path = format!("/api/session/{slot_id}");
        if request.path() != slot_path {
            return None;
        }
        let slot = script.probe.as_mut().expect("probe slot 在场");
        match request.method.as_str() {
            "GET" => Some((
                200,
                json!({ "data": { "id": slot.id, "title": slot.title } }).to_string(),
            )),
            "PATCH" => {
                let title = serde_json::from_str::<Value>(&request.body)
                    .ok()
                    .and_then(|body| body.get("title").and_then(Value::as_str).map(str::to_owned))
                    .unwrap_or_default();
                if slot.auto_ack {
                    if let crate::services::opencode_native::binding_gate::ProbeTitle::Challenge {
                        nonce,
                        ..
                    } = crate::services::opencode_native::binding_gate::parse_probe_title(&title)
                    {
                        let acktime = chrono::Utc::now().timestamp_millis();
                        slot.title = format!("ack:{nonce}:{}:{acktime}", slot.ack_pid);
                        return Some((204, String::new()));
                    }
                }
                slot.title = title;
                Some((204, String::new()))
            }
            _ => None,
        }
    }

    fn reply(shared: &Shared, path: &str, query: &str) -> (u16, String) {
        let mut script = shared.script.lock().unwrap();
        let session = format!("/api/session/{}", script.session_id);
        if path == "/openapi.json" {
            return (200, script.openapi.clone());
        }
        if path == "/api/info" {
            let body = json!({
                "version": "2.0.22",
                "pid": script.pid,
                "urls": [shared.endpoint.clone()],
            });
            return (script.info_status, body.to_string());
        }
        if path == "/api/form" {
            return match &script.global_forms {
                Some(body) => (200, body.to_string()),
                None => (500, "{}".to_string()),
            };
        }
        if path == "/api/permission/request" {
            let body = json!({
                "location": { "directory": script.global_directory },
                "data": script.global_permissions,
            });
            return (200, body.to_string());
        }
        if path == session {
            script.session_gets += 1;
            let response_id = if script.session_gets == 2 {
                script
                    .second_session_id
                    .as_deref()
                    .unwrap_or(&script.session_id)
            } else {
                &script.session_id
            };
            let response_directory = if script.session_gets == 2 {
                script
                    .second_session_directory
                    .as_deref()
                    .unwrap_or(&script.directory)
            } else {
                &script.directory
            };
            let body =
                json!({ "id": response_id, "location": { "directory": response_directory } });
            let body = if let Some(model) = &script.session_model {
                let mut data = body;
                data["model"] = model.clone();
                json!({"data": data})
            } else {
                body
            };
            return (200, body.to_string());
        }
        if path == "/api/agent" {
            return (
                200,
                script.agent_response.clone().unwrap_or_else(||
                    json!({"location":{"directory":script.directory},"data":[{"id":"agent-a","name":"A","mode":"primary","hidden":false}]})
                ).to_string(),
            );
        }
        if path == format!("{session}/form/frm-test") {
            let mut body = json!({"data":{"id":"frm-test","sessionID":script.session_id,"title":"Questions","fields":[{"key":"q0","title":"Color","type":"string","required":true,"options":[{"value":"blue","label":"blue"}],"custom":true}],"state":{"status":"answered","answer":{"q0":"blue"}}}});
            if let Some(metadata) = &script.form_metadata {
                body["data"]["metadata"] = metadata.clone();
            }
            return (200, body.to_string());
        }
        if path == format!("{session}/message") {
            return message_page(&script, query);
        }
        if path == format!("{session}/form") {
            if script.session_forms_status == 200 {
                return (200, json!({ "data": script.forms }).to_string());
            }
            return (script.session_forms_status, "{}".to_string());
        }
        if path == format!("{session}/permission") {
            if script.session_permissions_status == 200 {
                return (200, json!({ "data": script.permissions }).to_string());
            }
            return (script.session_permissions_status, "{}".to_string());
        }
        if path == format!("{session}/inbox") {
            return (200, json!({ "data": script.inbox }).to_string());
        }
        (404, "{}".to_string())
    }

    fn message_page(script: &Script, query: &str) -> (u16, String) {
        // 线上陷阱：服务端静默忽略游标（尤其 deepObject）时总是回默认页，永不前进。
        let index = if script.cursor_stuck {
            0
        } else {
            cursor_index(query)
        };
        if script.page_unauthorized == Some(index) {
            return (401, "{}".to_string());
        }
        if script.page_failure == Some(index) {
            return (500, "{}".to_string());
        }
        let Some(page) = script.pages.get(index) else {
            return (500, "{}".to_string());
        };
        let mut body = if let Some(raw_cursor) = script.raw_cursor_override.get(&index) {
            json!({ "data": page, "cursor": raw_cursor.clone() })
        } else {
            let next = match script.cursor_override.get(&index) {
                Some(value) => value.clone(),
                None if index + 1 < script.pages.len() => Value::String(format!("c{}", index + 1)),
                None => Value::Null,
            };
            match script.cursor_shape {
                CursorShape::Scalar => json!({ "data": page, "cursor": next }),
                CursorShape::DeepObject => json!({
                    "data": page,
                    "cursor": { "previous": Value::Null, "next": next },
                }),
            }
        };
        // 超限剧本：只靠填充把响应体撑过测试预算，不伪造畸形 JSON。
        let padding = index >= script.oversize_from_cursor
            && script
                .oversize_trigger_limit
                .is_some_and(|trigger| query_limit(query).is_some_and(|limit| limit >= trigger));
        if padding {
            body["padding"] = Value::String("p".repeat(script.oversize_padding_bytes));
        }
        (200, body.to_string())
    }

    fn query_limit(query: &str) -> Option<usize> {
        for pair in query.split('&') {
            if let Some(value) = pair.strip_prefix("limit=") {
                return value.parse().ok();
            }
        }
        None
    }

    fn cursor_index(query: &str) -> usize {
        for pair in query.split('&') {
            if let Some(value) = pair.strip_prefix("cursor=") {
                return value.trim_start_matches('c').parse().unwrap_or(0);
            }
        }
        0
    }

    async fn serve_events(stream: &mut TcpStream, events: &broadcast::Sender<()>) {
        let mut pushed = events.subscribe();
        let (mut reader, mut writer) = stream.split();
        if writer.write_all(SSE_HEAD.as_bytes()).await.is_err() {
            return;
        }
        let _ = writer.flush().await;
        let mut probe = [0u8; 64];
        loop {
            tokio::select! {
                frame = pushed.recv() => {
                    if frame.is_err() {
                        return;
                    }
                    if writer
                        .write_all(b"data: {\"type\":\"session.updated\"}\n\n")
                        .await
                        .is_err()
                    {
                        return;
                    }
                    if writer.flush().await.is_err() {
                        return;
                    }
                }
                // 客户端关闭（读 0）即本次事件连接结束。
                probe_result = reader.read(&mut probe) => {
                    let _ = probe_result;
                    return;
                }
            }
        }
    }

    async fn write_raw(stream: &mut TcpStream, raw: &str) -> std::io::Result<()> {
        stream.write_all(raw.as_bytes()).await?;
        stream.flush().await
    }

    async fn write_json(stream: &mut TcpStream, status: u16, body: &str) -> std::io::Result<()> {
        let raw = format!(
            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        write_raw(stream, &raw).await
    }

    fn head_end(buffer: &[u8]) -> Option<usize> {
        buffer.windows(4).position(|window| window == b"\r\n\r\n")
    }

    async fn read_request(stream: &mut TcpStream) -> Option<Request> {
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            if let Some(end) = head_end(&buffer) {
                let head = String::from_utf8_lossy(&buffer[..end]).into_owned();
                let mut lines = head.split("\r\n");
                let mut request_line = lines.next()?.split_whitespace();
                let method = request_line.next()?.to_string();
                let target = request_line.next()?.to_string();
                let mut declared = 0usize;
                for line in lines {
                    let (name, value) = line.split_once(':')?;
                    if name.trim().eq_ignore_ascii_case("content-length") {
                        declared = value.trim().parse().ok()?;
                    }
                }
                let mut body = buffer[end + 4..].len();
                while body < declared {
                    let read = stream.read(&mut chunk).await.ok()?;
                    if read == 0 {
                        break;
                    }
                    body += read;
                }
                let body =
                    String::from_utf8_lossy(&buffer[end + 4..end + 4 + declared]).into_owned();
                return Some(Request {
                    method,
                    target,
                    body,
                });
            }
            let read = stream.read(&mut chunk).await.ok()?;
            if read == 0 {
                return None;
            }
            buffer.extend_from_slice(&chunk[..read]);
        }
    }

    /// 一个隔离夹具：临时目录里的项目目录 + 临时 state_file（绝不碰真实 HOME）。
    struct Fixture {
        _tmp: tempfile::TempDir,
        project: PathBuf,
        home: PathBuf,
        state_file: PathBuf,
        card: Session,
    }

    fn fixture() -> Fixture {
        let tmp = tempfile::tempdir().expect("tempdir");
        let project = tmp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let state_file = tmp.path().join("state/opencode/service.json");
        let card = Session {
            turn_termination: crate::session::TurnTermination::Unknown,

            dsh_instance_id: None,
            dsh_subagent: None,
            id: SESSION_ID.to_string(),
            agent_type: AgentType::OpenCode,
            project_name: "project".to_string(),
            project_path: project.to_string_lossy().into_owned(),
            title: Some("fixture".to_string()),
            git_branch: None,
            github_url: None,
            status: SessionStatus::Idle,
            last_message: None,
            last_message_role: None,
            last_message_subagent_report: false,
            flap_from_subagent_activity: false,
            last_activity_at: "2026-10-30T00:00:00Z".to_string(),
            pid: 12345,
            cpu_usage: 0.0,
            active_subagent_count: 0,
            form: ProcessForm::Cli,
            jump_supported: true,
            unread: false,
            unread_turned_green_at_ms: None,
        };
        Fixture {
            _tmp: tmp,
            project,
            home,
            state_file,
            card,
        }
    }

    fn write_registration(state_file: &Path, port: u16, pid: u32) {
        if let Some(parent) = state_file.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let raw = format!(
            r#"{{"id":"{SERVICE_ID}","version":"2.0.22","url":"http://127.0.0.1:{port}","pid":{pid},"password":"{PASSWORD}"}}"#
        );
        std::fs::write(state_file, raw).unwrap();
    }

    fn hub(fixture: &Fixture, port: u16) -> NativeHub {
        write_registration(&fixture.state_file, port, PID);
        NativeHub::with_coordinator_sources(
            DeviceStore::memory(),
            DiscoveryInput {
                state_file: fixture.state_file.clone(),
                home: fixture.home.clone(),
            },
            process_fact(),
        )
    }

    #[cfg(any(windows, target_os = "macos"))]
    async fn start_s8_worker(hub: &Arc<NativeHub>, listener: u64) {
        hub.start_outbox_for_listener(Arc::new(Vec::new), listener);
        tokio::time::timeout(Duration::from_secs(3), async {
            while hub.outbox_runtime().ready_token.load(Ordering::SeqCst) != listener {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn s8_read_count(hub: &NativeHub) -> usize {
        hub.inner.last_s8_stages.lock().unwrap().reads.len()
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[tokio::test]
    async fn s8_f3_pause_and_shutdown_retire_without_another_tick() {
        for shutdown in [false, true] {
            let fixture = fixture();
            let hub = Arc::new(hub(&fixture, 9999));
            let token = hub.reserve_http_bound_token();
            assert!(hub.publish_http_listener_once(token));
            start_s8_worker(&hub, token).await;
            let generation = hub.s8_generation(None);
            hub.defer_s8_read(S8Read::new(generation, "owner", "action", None));
            assert_eq!(s8_read_count(&hub), 1);
            if shutdown {
                hub.shutdown();
            } else {
                hub.pause();
            }
            assert_eq!(s8_read_count(&hub), 0);
            hub.defer_s8_read(S8Read::new(generation, "owner", "late", None));
            hub.defer_s8_read(S8Read::new(
                hub.s8_generation(None),
                "owner",
                "inactive",
                None,
            ));
            assert_eq!(s8_read_count(&hub), 0);
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[tokio::test]
    async fn s8_f3_worker_stop_and_late_release_are_scoped() {
        let fixture = fixture();
        let hub = Arc::new(hub(&fixture, 9999));
        let old = hub.reserve_http_bound_token();
        assert!(hub.publish_http_listener_once(old));
        start_s8_worker(&hub, old).await;
        let previous = hub.s8_generation(None);
        hub.defer_s8_read(S8Read::new(previous, "owner", "old", None));
        assert_eq!(s8_read_count(&hub), 1);
        hub.stop_outbox_for_listener(old);
        assert_eq!(s8_read_count(&hub), 0);
        hub.wait_outbox_listener_stopped(old, Duration::from_secs(3))
            .await
            .unwrap();
        let next = hub.reserve_http_bound_token();
        assert!(hub.publish_http_listener_once(next));
        start_s8_worker(&hub, next).await;
        hub.defer_s8_read(S8Read::new(hub.s8_generation(None), "owner", "new", None));
        assert_eq!(s8_read_count(&hub), 1);
        hub.stop_outbox_for_listener(old);
        hub.revoke_http_bound_token(old);
        hub.defer_s8_read(S8Read::new(previous, "owner", "late", None));
        assert_eq!(s8_read_count(&hub), 1);
        hub.clear_http_bound(next);
        assert_eq!(s8_read_count(&hub), 0);
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[tokio::test]
    async fn s8_f3_replaced_listener_cannot_retain_or_accept_old_reads() {
        let fixture = fixture();
        let hub = Arc::new(hub(&fixture, 9999));
        let old = hub.reserve_http_bound_token();
        assert!(hub.publish_http_listener_once(old));
        start_s8_worker(&hub, old).await;
        let previous = hub.s8_generation(None);
        hub.defer_s8_read(S8Read::new(previous, "owner", "old", None));
        assert_eq!(s8_read_count(&hub), 1);
        let next = hub.reserve_http_bound_token();
        assert!(hub.publish_http_listener_once(next));
        assert_eq!(s8_read_count(&hub), 0);
        hub.defer_s8_read(S8Read::new(
            hub.s8_generation(None),
            "owner",
            "not_ready",
            None,
        ));
        assert_eq!(s8_read_count(&hub), 0);
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[tokio::test]
    async fn s8_f3_unstarted_listener_rejects_deferred_keys() {
        let fixture = fixture();
        let hub = hub(&fixture, 9999);
        let token = hub.reserve_http_bound_token();
        assert!(hub.publish_http_listener_once(token));
        hub.defer_s8_read(S8Read::new(
            hub.s8_generation(None),
            "owner",
            "inactive",
            None,
        ));
        assert_eq!(s8_read_count(&hub), 0);
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[tokio::test]
    async fn s8_f2_deferred_reads_are_bounded_and_retired() {
        let fixture = fixture();
        let hub = Arc::new(hub(&fixture, 9999));
        let listener = hub.reserve_http_bound_token();
        assert!(hub.publish_http_listener_once(listener));
        start_s8_worker(&hub, listener).await;
        let generation = hub.s8_generation(None);
        let read = |id: &str| S8Read::new(generation, "owner", id, None);
        for index in 0..520 {
            let action = format!("act_{index}");
            hub.defer_s8_read(read(&action));
            hub.defer_s8_read(read(&action));
        }
        assert_eq!(hub.inner.last_s8_stages.lock().unwrap().reads.len(), 512);
        let first = hub.take_s8_reads();
        assert_eq!(first.len(), 8);
        assert_eq!(first[0].action, "act_0");
        for item in first {
            hub.defer_s8_read(item);
        }
        assert_eq!(hub.take_s8_reads()[0].action, "act_8");
        hub.revoke_http_bound_token(listener);
        assert_eq!(s8_read_count(&hub), 0);
        assert!(hub.take_s8_reads().is_empty());
        hub.defer_s8_read(read("expired"));
        assert!(hub.take_s8_reads().is_empty());
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[tokio::test]
    async fn s8_f1_capacity_preserves_new_window_order() {
        use crate::services::opencode_native::connectivity::ConnectivityStage;
        let pending = ConnectivityStage {
            id: "S8",
            key: "action_pipeline",
            status: "pending",
            reason_code: Some("queued_busy"),
        };
        let failed = ConnectivityStage {
            id: "S8",
            key: "action_pipeline",
            status: "fail",
            reason_code: Some("claim_conflict"),
        };
        for reverse in [false, true] {
            let fixture = fixture();
            let hub = Arc::new(hub(&fixture, 9999));
            let listener = hub.reserve_http_bound_token();
            assert!(hub.publish_http_listener_once(listener));
            start_s8_worker(&hub, listener).await;
            let sign = |window: &str| {
                hub.s8_ticket(hub.s8_generation(None), "sid", Some(window), "binding")
                    .unwrap()
            };
            let read = |window: &str| hub.last_s8_stage("sid", Some(window), Some("binding"));
            for i in 0..512 {
                hub.record_s8_stage(sign(&format!("old{i}")), pending);
            }
            assert_eq!(read("old0"), pending);
            assert_eq!(hub.inner.last_s8_stages.lock().unwrap().entries.len(), 512);
            let first = sign("new");
            let second = sign("new");
            assert_eq!((first.order, second.order), (513, 514));
            let late = sign("old0");
            let _read_only = sign("new");
            hub.defer_s8_read(S8Read::new(
                hub.s8_generation(None),
                "owner",
                "action",
                Some((late, false)),
            ));
            assert_eq!(hub.inner.last_s8_stages.lock().unwrap().reads.len(), 1);
            if reverse {
                hub.record_s8_stage(second, failed);
                hub.record_s8_stage(first, pending);
            } else {
                hub.record_s8_stage(first, pending);
                assert_eq!(read("new"), pending);
                hub.record_s8_stage(second, failed);
            }
            assert_eq!(read("new"), failed);
            assert!(hub.take_s8_reads().is_empty());
            hub.record_s8_stage(late, failed);
            assert_eq!(read("old0"), ConnectivityStage::s8_idle());
            assert_eq!(hub.inner.last_s8_stages.lock().unwrap().entries.len(), 1);
            hub.revoke_http_bound_token(listener);
        }
    }

    /// Fix-round-3 负例：argv 回环端点返回 302 指向「外部目标」替身 ⇒ 身份读
    /// 必须禁随重定向：受控 HTTP 状态错误 + 对替身零外联（Basic 头不可外带）。
    #[test]
    fn explicit_identity_read_forbids_redirects_to_outer_targets() {
        use std::io::{Read, Write};
        // 「外部目标」替身：仍是回环端口（测试不许出网），只作外联计数器。
        let outer = std::net::TcpListener::bind("127.0.0.1:0").expect("bind outer");
        let outer_port = outer.local_addr().expect("outer addr").port();
        outer.set_nonblocking(true).expect("outer nonblocking");
        // argv 端点：一次请求后回 302 → Location 指向替身。
        let inner = std::net::TcpListener::bind("127.0.0.1:0").expect("bind inner");
        let inner_port = inner.local_addr().expect("inner addr").port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = inner.accept().expect("inner accept");
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer);
            let redirect = format!(
                "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{outer_port}/api/info\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(redirect.as_bytes());
        });
        let endpoint =
            reqwest::Url::parse(&format!("http://127.0.0.1:{inner_port}")).expect("endpoint");
        let error = production_explicit_info_fetch(endpoint, PASSWORD.to_string())
            .expect_err("重定向必须被拒绝");
        server.join().expect("inner server");
        assert_eq!(
            error.code,
            codes::OC_HTTP_STATUS,
            "3xx 必须走受控 HTTP 状态错误，不得跟随重定向"
        );
        // 「外部目标」零外联：无任何挂起连接。
        assert!(outer.accept().is_err(), "重定向目标必须收到零请求");
    }

    /// Fix-round-3 负例：身份响应声明长度超预算 ⇒ 不读体、立即 `OC_RESPONSE_TOO_LARGE`
    /// （与 `NativeClient` 同一响应预算语义；5 秒超时管不住接收/分配/解析量）。
    #[test]
    fn explicit_identity_read_bounds_response_size() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer);
            let declared = crate::services::opencode_native::client::MAX_RESPONSE_BYTES as u64 + 1;
            let oversized = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {declared}\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(oversized.as_bytes());
            // 不发送体：预算检查必须在声明长度处先失败。
        });
        let endpoint = reqwest::Url::parse(&format!("http://127.0.0.1:{port}")).expect("endpoint");
        let error = production_explicit_info_fetch(endpoint, PASSWORD.to_string())
            .expect_err("超限响应必须被拒");
        server.join().expect("server");
        assert_eq!(error.code, codes::OC_RESPONSE_TOO_LARGE);
    }

    /// New-Important 焦点测试：显式启用 environ 刷新后，生产读取必须能取到本进程
    /// 环境。sysinfo 默认刷新集合不含 environ（macOS 仅 `with_environ` 才填充）——
    /// 刷新配置漏写时本测试必红（真实 sysinfo 刷新路径，非注入桩）。
    #[test]
    fn production_process_env_reads_live_process_environ() {
        let value = production_process_env(std::process::id(), "PATH")
            .expect("本进程 PATH 必须经显式 environ 刷新可读");
        assert!(!value.is_empty());
        assert!(
            production_process_env(std::process::id(), "TUVIS_DEFINITELY_NOT_SET").is_none(),
            "不存在的键必须返回 None（fail-closed 语义不变）"
        );
    }

    /// 默认 cargo test 也执行生产服务身份门；不借底层协调器构造伪造证明。
    /// R2 语义：构造本身零放行依据——放行只发生在操作时证据链核验通过；登记缺失
    /// 即「服务不可用」，读/写/核对路径统一给出受控拒绝，绝不猜端口接私有 TUI。
    #[tokio::test]
    async fn b1_unregistered_constructor_refuses_with_chain_error() {
        let fixture = fixture();
        let hub = NativeHub::with_sources(
            DeviceStore::memory(),
            DiscoveryInput {
                state_file: fixture.state_file.clone(),
                home: fixture.home.clone(),
            },
            Arc::new(|_| panic!("登记缺失时不得靠服务进程猜测放行")),
            Some(Arc::new(|_| false)),
            None,
        );
        assert_eq!(
            hub.view(&fixture.card).await.unwrap_err().code,
            codes::OC_SERVICE_NOT_REGISTERED
        );
        assert_eq!(
            hub.verify_target_identity(&crate::services::opencode_native::NativeTarget {
                runtime: RuntimeKey {
                    service_id: "svc-x".into(),
                    pid: 1,
                    started_at_ms: 1,
                },
                session_id: fixture.card.id.clone(),
                directory: fixture.project.clone(),
            })
            .await
            .unwrap_err()
            .code,
            codes::OC_SERVICE_NOT_REGISTERED
        );
        assert!(!fixture.state_file.exists());
    }

    fn user_message(id: &str, text: &str, created: i64) -> Value {
        json!({ "id": id, "type": "user", "time": { "created": created }, "text": text })
    }

    /// 任务 0 实测的 pending 列表形态（`g4.scope.json`）：只有 id/sessionID/title/fields，
    /// **没有** `state`。任何给列表项塞 `state` 的夹具都是自造形状。
    fn pending_form(fields: Value) -> Value {
        json!({
            "id": "frm_fixture",
            "sessionID": SESSION_ID,
            "title": "Questions",
            "fields": fields,
        })
    }

    /// 待处理表单列表项：`session: None` = 真实服务端可能缺失的 `sessionID`。
    fn form_item(id: &str, session: Option<&str>, fields: Value) -> Value {
        let mut item = json!({ "id": id, "title": "Questions", "fields": fields });
        if let Some(session) = session {
            item["sessionID"] = json!(session);
        }
        item
    }

    /// 待处理审批列表项：`session: None` = 缺失 `sessionID`（必须丢弃，不得猜归属）。
    fn permission_item(id: &str, session: Option<&str>) -> Value {
        let mut item = json!({ "id": id, "action": "read", "resources": [".env"] });
        if let Some(session) = session {
            item["sessionID"] = json!(session);
        }
        item
    }

    fn message_requests(peer: &Peer) -> Vec<Request> {
        peer.log()
            .into_iter()
            .filter(|request| request.path() == format!("/api/session/{SESSION_ID}/message"))
            .collect()
    }

    fn query_param(target: &str, key: &str) -> Option<String> {
        let query = target.split_once('?').map(|(_, query)| query)?;
        query.split('&').find_map(|pair| {
            let (name, value) = pair.split_once('=')?;
            (name == key).then(|| value.to_string())
        })
    }

    /// 直达分页读的测试装配：不经过 hub，方便注入更小的响应预算做降档 seam。
    fn native_target(project: &Path) -> NativeTarget {
        NativeTarget {
            runtime: RuntimeKey {
                service_id: SERVICE_ID.to_string(),
                pid: PID,
                started_at_ms: STARTED_AT_MS,
            },
            session_id: SESSION_ID.to_string(),
            directory: project.canonicalize().expect("归一项目目录"),
        }
    }

    fn native_client(port: u16) -> NativeClient {
        NativeClient::new(ServiceDescriptor {
            runtime: RuntimeKey {
                service_id: SERVICE_ID.to_string(),
                pid: PID,
                started_at_ms: STARTED_AT_MS,
            },
            endpoint: reqwest::Url::parse(&format!("http://127.0.0.1:{port}")).expect("loopback"),
            password: PASSWORD.to_string(),
            version: "2.0.22".to_string(),
            explicit: false,
        })
        .expect("回环描述符")
    }

    /// 把 delivery 枚举改成三种词：任务 1 的契约判定会据此关掉 `ReadInbox`。
    fn openapi_with_foreign_delivery_word() -> String {
        let mut doc: Value = serde_json::from_str(
            &std::fs::read_to_string(format!(
                "{}/tests/fixtures/opencode-native/openapi.contract.json",
                env!("CARGO_MANIFEST_DIR")
            ))
            .expect("读取 openapi 夹具"),
        )
        .expect("解析 openapi 夹具");
        doc["components"]["schemas"]["Session.Inbox.Delivery"]["enum"] =
            json!(["queue", "steer", "broadcast"]);
        doc.to_string()
    }

    fn form_token(view: &crate::services::opencode_native::types::PublicNativeView) -> String {
        match &view.pending[0] {
            PendingView::Form { context_token, .. } => context_token.clone(),
            other => panic!("期望表单分支，实际 {other:?}"),
        }
    }

    async fn wait_for(mut check: impl FnMut() -> bool, what: &str) {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            if check() {
                return;
            }
            assert!(tokio::time::Instant::now() < deadline, "等待超时：{what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// R5a：工具终态 output 必须进入生产投影的 tool-result 消息；running 不产出，
    /// 对象 output 以 JSON 文本保留，空/缺失不伪造结果。
    #[test]
    fn native_tool_output_reaches_projected_message() {
        let page = json!({
            "data": [{
                "id": "msg_tool_output",
                "type": "assistant",
                "content": [
                    {"type": "tool", "name": "shell",
                     "state": {"status": "completed", "input": {"cmd": "echo hi"},
                               "output": "hi\n"}},
                    {"type": "tool", "name": "read",
                     "state": {"status": "completed", "input": {},
                               "content": [{"type": "text", "text": "file body"}]}},
                    {"type": "tool", "name": "obj",
                     "state": {"status": "completed", "input": {},
                               "output": {"ok": true}}},
                    {"type": "tool", "name": "running",
                     "state": {"status": "running", "input": {}}}
                ]
            }]
        });
        let messages = project_messages(&page).expect("tool 投影不得失败");
        let calls: Vec<&str> = messages
            .iter()
            .filter(|m| m.kind == "tool-call")
            .map(|m| m.content.as_str())
            .collect();
        assert_eq!(calls.len(), 4, "每个 tool 块都保留 tool-call");

        let results: Vec<&str> = messages
            .iter()
            .filter(|m| m.kind == "tool-result")
            .map(|m| m.content.as_str())
            .collect();
        assert_eq!(
            results,
            vec![
                "hi\n",
                "[{\"type\":\"text\",\"text\":\"file body\"}]",
                "{\"ok\":true}"
            ]
        );
        assert!(
            !messages
                .iter()
                .any(|m| m.kind == "tool-result" && m.content.contains("running")),
            "running 没有终态结果，不能伪造"
        );
    }

    /// H06 D1 回归：tool-result 的 wire 折叠态必须遵守 content.rs 的 SessionMessage
    /// 契约（collapsed：thinking 与 tool-call 默认折叠）——tool-result 一等消息默认
    /// **展开**（运行态的「过程折叠」由前端叠加层收口，wire 层不得整体折叠）。
    /// tool-call / thinking 两类维持默认折叠，一并锁定防止矫枉过正。
    #[test]
    fn tool_result_wire_collapsed_follows_content_contract() {
        let page = json!({
            "data": [{
                "id": "msg_fold",
                "type": "assistant",
                "content": [
                    {"type": "tool", "name": "shell",
                     "state": {"status": "completed", "input": {"cmd": "echo hi"},
                               "output": "hi\n"}},
                    {"type": "reasoning", "text": "想一想"},
                ]
            }]
        });
        let messages = project_messages(&page).expect("投影不得失败");
        let result = messages
            .iter()
            .find(|m| m.kind == "tool-result")
            .expect("终态工具结果必须挂回消息流");
        assert!(
            !result.collapsed,
            "tool-result 按契约默认展开（折叠只归 thinking/tool-call）"
        );
        assert!(
            messages
                .iter()
                .any(|m| m.kind == "tool-call" && m.collapsed),
            "tool-call 维持默认折叠"
        );
        assert!(
            messages.iter().any(|m| m.kind == "thinking" && m.collapsed),
            "thinking 维持默认折叠"
        );
    }

    /// user 消息存在两种形态：顶层 `text` 与 `payload.text`，两者都必须保留。
    #[test]
    fn top_level_and_payload_user_text_are_preserved() {
        let page = json!({
            "data": [
                { "id": "msg_top", "type": "user", "time": { "created": 11 }, "text": "顶层文本" },
                {
                    "id": "msg_payload",
                    "type": "user",
                    "time": { "created": 12 },
                    "payload": { "text": "负载文本" },
                    "delivery": "queue",
                },
            ],
            "cursor": { "previous": null, "next": null },
        });

        let messages = project_messages(&page).expect("两种 user 形态都必须可投影");
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].role, "user");
        assert_eq!(messages[0].kind, "user");
        assert_eq!(messages[0].content, "顶层文本");
        assert_eq!(messages[0].ts, Some(11));
        assert_eq!(messages[1].content, "负载文本");
        assert_eq!(messages[1].ts, Some(12));
        assert!(!messages[0].collapsed && !messages[1].collapsed);
        // seq 是数组内稳定序号，最后生成。
        assert_eq!(messages[0].seq, 0);
        assert_eq!(messages[1].seq, 1);

        // 读不了的页形态是受控错误，不是空消息列表。
        let err = project_messages(&json!({ "data": {} })).expect_err("非法页必须失败");
        assert_eq!(err.code, codes::OC_CONTRACT_MISSING);
    }

    /// 实机回归（2026-11-22，任务 A）：`type:"synthetic"` 的系统提醒记录
    /// （切 agent 时注入的 `<system-reminder> You are in Plan mode … </system-reminder>`）
    /// 必须留在**正文区**，作为默认折叠的过程消息（`kind="system-note"`）出现，
    /// 且 XML 包裹标签**不得**原样显示给用户。
    ///
    /// 现场记录形态：`{id, time.created, type:"synthetic",
    /// text:"<system-reminder>\nYou are in Plan mode. …\n</system-reminder>"}`。
    #[test]
    fn system_note_projection_strips_reminder_tags_and_collapses() {
        let page = json!({
            "data": [
                { "id": "msg_user", "type": "user", "time": { "created": 1 }, "text": "hi" },
                {
                    "id": "msg_plan",
                    "type": "synthetic",
                    "time": { "created": 2 },
                    "text": "<system-reminder>\nYou are in Plan mode. Discuss the plan with the user directly.\n</system-reminder>",
                },
                { "id": "msg_switch", "type": "agent-switched", "time": { "created": 3 },
                  "agent": "plan", "previous": "build" },
                { "id": "msg_idle", "type": "idle", "time": { "created": 4 } },
            ],
            "cursor": null,
        });

        let records = page["data"].as_array().expect("夹具 data 是数组");
        let projection = project_records_with_seq(records).expect("synthetic 记录不得让投影失败");
        let notes: Vec<&SessionMessage> = projection
            .messages
            .iter()
            .filter(|m| m.kind == "system-note")
            .collect();
        assert_eq!(
            notes.len(),
            1,
            "synthetic 记录产出一条系统提醒：{:?}",
            notes
        );
        let note = notes[0];
        assert_eq!(
            note.role, "assistant",
            "系统提醒归 assistant 侧（非用户气泡）"
        );
        assert!(note.collapsed, "系统提醒默认折叠");
        assert_eq!(note.ts, Some(2), "保留原生 created 时间");
        assert_eq!(
            note.content, "You are in Plan mode. Discuss the plan with the user directly.",
            "只保留提醒内部正文"
        );
        assert!(
            !note.content.contains("system-reminder"),
            "XML 标签不得原样显示给用户"
        );
        // 既有消息不受影响：user 仍在，agent-switched / idle 不产消息。
        assert_eq!(projection.messages.len(), 2);
        assert_eq!(projection.messages[0].kind, "user");
        // 记录 → 消息的 id 映射照旧（synthetic 也落进 message_ids）。
        assert_eq!(
            projection.message_ids.get(&1).map(String::as_str),
            Some("msg_plan")
        );
    }

    /// `synthetic` 记录没有可读 `text`（缺失/非字符串/标签内为空）→ 不产出空消息；
    /// `payload.text` 形态同样接受（与 user 侧 `text_of` 同一条读法）。
    #[test]
    fn system_note_projection_skips_textless_synthetic_records() {
        let page = json!({
            "data": [
                { "id": "msg_none", "type": "synthetic", "time": { "created": 1 } },
                { "id": "msg_num", "type": "synthetic", "time": { "created": 2 }, "text": 42 },
                { "id": "msg_empty", "type": "synthetic", "time": { "created": 3 },
                  "text": "<system-reminder>   </system-reminder>" },
                { "id": "msg_payload", "type": "synthetic", "time": { "created": 4 },
                  "payload": { "text": "<system-reminder>Payload 形态提醒</system-reminder>" } },
            ],
            "cursor": null,
        });

        let messages = project_messages(&page).expect("无正文的 synthetic 不得让投影失败");
        assert_eq!(
            messages.len(),
            1,
            "只有带正文的那条产出消息：{:?}",
            messages
        );
        assert_eq!(messages[0].kind, "system-note");
        assert_eq!(messages[0].content, "Payload 形态提醒");
        assert!(messages[0].collapsed);
    }

    /// Windows OpenCode 2.2.2 消息读回是**顶层** `{text,files}`、没有 `payload`
    /// （写应答才是 `payload{text,files}`）：带 `files` 的用户消息不得让投影失败，
    /// 正文照常保留（附件本身不要求展示）。
    #[test]
    fn top_level_files_readback_does_not_break_projection() {
        let page = json!({
            "data": [{
                "id": "msg_files",
                "type": "user",
                "time": { "created": 13 },
                "text": "看这个附件",
                "files": [{ "uri": "file:///tmp/note.txt", "name": "note.txt" }],
            }],
            "cursor": null,
        });

        let messages = project_messages(&page).expect("顶层 files 回读不得让投影失败");
        assert_eq!(messages.len(), 1, "带附件的用户消息仍是一条消息");
        assert_eq!(messages[0].role, "user");
        assert_eq!(messages[0].content, "看这个附件");
        assert_eq!(messages[0].ts, Some(13));
    }

    /// R5c：顶层 `files` 与 `payload.files` 都要按消息 seq 关联；名字保真
    /// （中文/空格）、多附件不丢、非 user 记录不产生附件映射。
    #[test]
    fn native_user_files_are_associated_with_their_message_seq() {
        let records = vec![
            json!({
                "id": "msg_top",
                "type": "user",
                "text": "顶层附件",
                "files": [
                    {
                        "name": "中文 space 报告.txt",
                        "mime": "text/plain",
                        "data": "aGVsbG8=",
                    },
                    { "name": "second.bin", "mime": "application/octet-stream" },
                ],
            }),
            json!({
                "id": "msg_payload",
                "type": "user",
                "payload": {
                    "text": "负载附件",
                    "files": [{
                        "name": "payload.txt",
                        "mime": "text/plain",
                        "source": { "type": "uri", "uri": "file:///tmp/payload.txt" },
                    }],
                },
            }),
            json!({
                "id": "msg_assistant",
                "type": "assistant",
                "content": [
                    { "type": "text", "text": "ok" },
                    { "type": "tool", "name": "shell", "state": { "status": "running" } },
                ],
            }),
            json!({ "id": "msg_no_files", "type": "user", "text": "没有附件", "files": [] }),
        ];

        let projection = project_records_with_seq(&records).expect("消息投影");
        assert_eq!(
            projection
                .messages
                .iter()
                .map(|message| message.seq)
                .collect::<Vec<_>>(),
            vec![0, 1, 2, 3, 4],
            "assistant 两个分块占两条消息"
        );
        let files = project_attachments(&records, &projection, None);
        assert_eq!(
            files.keys().copied().collect::<Vec<_>>(),
            vec![0, 1],
            "只有带附件的 user 消息有键，assistant/空 files 不伪造条目"
        );
        let top = &files[&0];
        assert_eq!(top.len(), 2, "多附件一条不丢");
        assert_eq!(top[0].name, "中文 space 报告.txt");
        assert_eq!(top[0].mime.as_deref(), Some("text/plain"));
        assert_eq!(top[0].size, Some(5), "8 字符 base64（含 1 个 =）≈ 5 字节");
        assert_eq!(top[0].preview_path, None, "没有会话作用域就不给预览路径");
        assert_eq!(top[1].name, "second.bin");
        assert_eq!(top[1].size, None, "没有 data 不编造大小");
        assert_eq!(files[&1][0].name, "payload.txt");
        assert_eq!(files[&1][0].preview_path, None);
    }

    /// R5c：`data` 只换成近似大小；DTO 里不得出现任何 base64 内容。
    #[test]
    fn native_file_data_only_becomes_approximate_size() {
        let records = vec![json!({
            "id": "msg_data",
            "type": "user",
            "text": "base64",
            "files": [
                { "name": "hello.txt", "mime": "text/plain", "data": "aGVsbG8=" },
                { "name": "empty.txt", "data": "" },
                { "name": "bad.txt", "data": 42 },
            ],
        })];
        let projection = project_records_with_seq(&records).expect("消息投影");
        let files = project_attachments(&records, &projection, None);
        let views = &files[&0];
        assert_eq!(views[0].size, Some(5));
        assert_eq!(views[1].size, None, "空 data 不冒充 0 字节");
        assert_eq!(views[2].size, None, "非字符串 data 不猜大小");
        let wire = serde_json::to_value(&views[0]).expect("序列化附件");
        assert!(wire.get("data").is_none(), "base64 绝不下发：{wire}");
        assert!(
            !wire.to_string().contains("aGVsbG8="),
            "内容不得泄漏：{wire}"
        );
    }

    /// R5c：只有 canonical 后仍在 `<cwd>/.tuvis-attachments/<session_id>/` 内的
    /// `file://` 才给 `previewPath`；越界/符号链接逃逸/非 file scheme 一律只给元数据。
    #[test]
    fn native_file_preview_only_for_controlled_file_uri() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = temp.path().canonicalize().expect("项目 realpath");
        let controlled = project.join(".tuvis-attachments").join(SESSION_ID);
        std::fs::create_dir_all(&controlled).expect("受控目录");
        let inside = controlled.join("中文 space 报告.txt");
        std::fs::write(&inside, "hello attachment").expect("受控文件");
        let outside = project.join("stray.txt");
        std::fs::write(&outside, "outside").expect("越界文件");

        let inside_uri = reqwest::Url::from_file_path(&inside)
            .expect("file url")
            .to_string();
        let outside_uri = reqwest::Url::from_file_path(&outside)
            .expect("file url")
            .to_string();
        let files = vec![
            json!({ "name": "inside.txt", "uri": inside_uri }),
            json!({ "name": "outside.txt", "uri": outside_uri }),
            json!({ "name": "remote.txt", "uri": "https://example.com/remote.txt" }),
            json!({ "name": "data.txt", "uri": "data:text/plain;base64,aGVsbG8=" }),
            json!({ "name": "bare.txt", "uri": "/tmp/bare.txt" }),
        ];
        // Windows 没有 `std::os::unix::fs::symlink` 的同一逃逸样本：只在 unix 追加，
        // 期望条数随之变化（否则非 unix 测试目标会 unused_mut/条数错）。
        #[cfg(unix)]
        let files = {
            let mut files = files;
            let escape = controlled.join("escape.txt");
            std::os::unix::fs::symlink(&outside, &escape).expect("符号链接");
            let escape_uri = reqwest::Url::from_file_path(&escape)
                .expect("file url")
                .to_string();
            files.push(json!({ "name": "escape.txt", "uri": escape_uri }));
            files
        };
        let expected = if cfg!(unix) { 6 } else { 5 };
        let records = vec![json!({
            "id": "msg_files",
            "type": "user",
            "text": "附件",
            "files": files,
        })];
        let projection = project_records_with_seq(&records).expect("消息投影");
        let target = native_target(&project);
        let projected = project_attachments(&records, &projection, Some(&target));

        let views = &projected[&0];
        assert_eq!(views.len(), expected, "每个条目都保留（含只读元数据）");
        assert_eq!(
            views[0].preview_path.as_deref(),
            Some(
                inside
                    .canonicalize()
                    .expect("归一受控文件")
                    .to_string_lossy()
                    .as_ref()
            ),
            "受控目录内文件给 canonical previewPath"
        );
        for view in &views[1..] {
            assert_eq!(
                view.preview_path, None,
                "越界/远程/data/裸路径/符号链接逃逸不给预览：{}",
                view.name
            );
        }
    }

    /// R5c：异常 files 形态只丢该条，不让整份投影失败；缺名给受控占位。
    #[test]
    fn native_malformed_files_do_not_fail_projection() {
        let records = vec![
            json!({ "id": "m1", "type": "user", "text": "坏形状", "files": "not-an-array" }),
            json!({
                "id": "m2",
                "type": "user",
                "text": "混合条目",
                "files": [null, "x", 42, {}, { "name": 42, "data": [] }],
            }),
        ];
        let projection = project_records_with_seq(&records).expect("异常 files 不得让投影失败");
        assert_eq!(projection.messages.len(), 2);
        let files = project_attachments(&records, &projection, None);
        assert_eq!(
            files.keys().copied().collect::<Vec<_>>(),
            vec![1],
            "非数组 files 静默忽略；非对象条目跳过"
        );
        let views = &files[&1];
        assert_eq!(views.len(), 2, "两个对象条目都保留");
        assert_eq!(views[0].name, ATTACHMENT_PLACEHOLDER);
        assert_eq!(views[1].name, ATTACHMENT_PLACEHOLDER);
        assert_eq!(views[1].mime, None);
        assert_eq!(views[1].size, None);
        assert_eq!(views[1].preview_path, None);
    }

    /// assistant 的 content[] 分块映射：text → assistant、reasoning → 折叠 thinking、
    /// tool → 折叠 tool-call；idle 是回合终态记录，不是消息。
    #[test]
    fn assistant_blocks_and_idle_are_projected_by_kind() {
        let page = json!({
            "data": [
                {
                    "id": "msg_asst",
                    "type": "assistant",
                    "time": { "created": 20 },
                    "content": [
                        { "type": "reasoning", "text": "想一想" },
                        { "type": "text", "text": "好的" },
                        { "type": "tool", "name": "shell", "state": { "status": "completed", "input": { "command": "ls" } } },
                    ],
                },
                { "id": "msg_idle", "type": "idle", "time": { "created": 21 }, "outcome": "succeeded" },
            ],
        });

        let messages = project_messages(&page).expect("assistant 分块必须可投影");
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0].kind, "thinking");
        assert!(messages[0].collapsed, "思考块默认折叠");
        assert_eq!(messages[1].kind, "assistant");
        assert!(!messages[1].collapsed);
        assert_eq!(messages[1].content, "好的");
        assert_eq!(messages[2].kind, "tool-call");
        assert_eq!(messages[2].tool_name.as_deref(), Some("shell"));
        assert_eq!(
            messages[2].tool_args.as_deref(),
            Some(r#"{"command":"ls"}"#),
            "工具参数原样作为 JSON 字符串"
        );
        assert!(messages[2].collapsed, "工具行默认折叠");
        assert!(messages.iter().all(|message| message.role == "assistant"));
        assert!(
            messages.iter().all(|message| message.ts == Some(20)),
            "idle 记录不得混进消息流"
        );
    }

    /// 错目录的空 pending 与 HTTP 500 都不是「无待处理请求」：待处理块标记为
    /// unavailable（错误码分别透出），可信正文与独立审批照常发布，每次降级都发布
    /// 与 watch 一致的新修订；两次全局回退都带原绑定目录；恢复后原表单 token 不变。
    #[tokio::test]
    async fn wrong_location_empty_pending_does_not_clear_requests() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| {
            script.pages = vec![vec![user_message("msg_body", "可信正文", 1)]];
            script.forms = vec![pending_form(
                json!([{ "key": "q0", "title": "COLOR", "type": "string" }]),
            )];
            script.permissions = vec![permission_item("per_target", Some(SESSION_ID))];
        });
        let hub = hub(&fixture, peer.port);
        let mut rx = hub.watch(SESSION_ID);

        let first = hub.view(&fixture.card).await.expect("首次投影");
        assert_eq!(first.pending.len(), 2, "首次投影：一张表单 + 一条审批");
        let token = form_token(&first);
        let body = first.messages.clone();
        let body_ids = first.message_ids.clone();
        let first_revision = first.revision;
        let _ = rx.borrow_and_update();

        // 会话级端点不可用 → 全局回退；回执 location 是**另一个真实目录**（不是本会话），
        // 因此这份空列表不是证据（用一个真实目录，避免被「目录归一失败」提前拒绝）。
        let elsewhere = tempfile::tempdir().expect("另一个真实目录");
        let elsewhere = elsewhere.path().to_string_lossy().to_string();
        peer.set(|script| {
            script.session_forms_status = 404;
            script.global_forms = Some(json!({
                "location": { "directory": elsewhere },
                "data": [],
            }));
        });
        let wrong_location = hub
            .view(&fixture.card)
            .await
            .expect("错目录的空 pending 只让待处理块不可用，不整包失败");
        assert_eq!(
            wrong_location.forms_unavailable.as_deref(),
            Some(codes::OC_DIRECTORY_MISMATCH),
            "错目录的空列表必须以 unavailable 标记，不得被当成空成功"
        );
        assert_eq!(
            wrong_location.pending_unavailable.as_deref(),
            Some(codes::OC_DIRECTORY_MISMATCH),
            "待处理块整体必须如实标记不可用"
        );
        assert_eq!(
            wrong_location.permissions_unavailable, None,
            "审批列表独立读取，不得被表单块失败连坐"
        );
        assert!(
            wrong_location
                .pending
                .iter()
                .all(|item| !matches!(item, PendingView::Form { .. })),
            "错目录的空列表不得冒充「没有待处理表单」"
        );
        assert!(
            wrong_location.pending.iter().any(|item| matches!(
                item,
                PendingView::Permission { id, .. } if id == "per_target"
            )),
            "审批必须保留"
        );
        assert_eq!(wrong_location.messages, body, "可信正文必须保留");
        assert_eq!(wrong_location.message_ids, body_ids);
        assert_eq!(
            wrong_location.revision,
            first_revision + 1,
            "降级快照内容变化必须发布新修订"
        );
        assert!(rx.has_changed().unwrap(), "不可用标记的变化必须通知订阅者");
        assert_eq!(
            *rx.borrow_and_update(),
            wrong_location.revision,
            "watch 收到的修订必须与视图一致"
        );

        // 全局读本身失败同样不得吞成空列表。
        peer.set(|script| script.global_forms = None);
        let http_failure = hub
            .view(&fixture.card)
            .await
            .expect("全局 pending 读失败只让待处理块不可用，不整包失败");
        assert_eq!(
            http_failure.forms_unavailable.as_deref(),
            Some(codes::OC_HTTP_STATUS),
            "HTTP 500 必须原样透出，不得吞成空列表"
        );
        assert_eq!(
            http_failure.pending_unavailable.as_deref(),
            Some(codes::OC_HTTP_STATUS)
        );
        assert_eq!(
            http_failure.permissions_unavailable, None,
            "审批列表独立读取，不得被表单块失败连坐"
        );
        assert!(
            http_failure
                .pending
                .iter()
                .all(|item| !matches!(item, PendingView::Form { .. })),
            "HTTP 失败不得冒充「没有待处理表单」"
        );
        assert!(
            http_failure.pending.iter().any(|item| matches!(
                item,
                PendingView::Permission { id, .. } if id == "per_target"
            )),
            "审批必须保留"
        );
        assert_eq!(http_failure.messages, body, "可信正文必须保留");
        assert_eq!(
            http_failure.revision,
            wrong_location.revision + 1,
            "两次降级的原因不同，各自都要发布新修订"
        );
        assert!(rx.has_changed().unwrap());
        assert_eq!(
            *rx.borrow_and_update(),
            http_failure.revision,
            "watch 收到的修订必须与视图一致"
        );

        // 恢复会话级端点：原表单仍在，内容未变则 token 未变。
        peer.set(|script| script.session_forms_status = 200);
        let again = hub.view(&fixture.card).await.expect("恢复后投影");
        assert_eq!(again.forms_unavailable, None);
        assert_eq!(again.pending_unavailable, None);
        assert_eq!(again.pending.len(), 2);
        assert_eq!(
            form_token(&again),
            token,
            "内容未变时 context token 不得轮换"
        );
        assert_eq!(again.messages, body, "恢复后正文仍与首次投影一致");

        // 全局回退必须带绑定目录的 deepObject scope（任务 0 回填第 6 条）。
        let global: Vec<Request> = peer
            .log()
            .into_iter()
            .filter(|request| request.path() == "/api/form")
            .collect();
        assert_eq!(global.len(), 2, "两次回退各一次全局读");
        for request in &global {
            let url = reqwest::Url::parse(&format!("http://127.0.0.1{}", request.target)).unwrap();
            assert_eq!(
                url.query_pairs().into_owned().collect::<Vec<_>>(),
                [(
                    SCOPE_QUERY_KEY.to_owned(),
                    project.to_string_lossy().into_owned()
                )],
                "全局 pending 读必须带同一目录的 deepObject scope"
            );
        }
    }

    /// G2：会话级读失败回退全局读时，只保留本会话的表单（其他会话不得进入 pending）。
    #[tokio::test]
    async fn global_fallback_filters_other_session_forms() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        let fields = json!([{ "key": "q0", "title": "COLOR", "type": "string" }]);
        peer.set(|script| {
            script.session_forms_status = 404;
            script.global_forms = Some(json!({
                "location": { "directory": script.global_directory },
                "data": [
                    form_item("frm_foreign", Some("ses_other"), fields.clone()),
                    form_item("frm_target", Some(SESSION_ID), fields.clone()),
                ],
            }));
        });
        let hub = hub(&fixture, peer.port);

        let view = hub.view(&fixture.card).await.expect("全局回退投影");
        let ids: Vec<&str> = view
            .pending
            .iter()
            .map(|item| match item {
                PendingView::Form { id, .. } => id.as_str(),
                other => panic!("期望表单分支，实际 {other:?}"),
            })
            .collect();
        assert_eq!(
            ids,
            vec!["frm_target"],
            "全局回退只保留 sessionID == 目标会话的表单"
        );
    }

    /// G2：缺失 `sessionID` 的全局表单归属不可证，必须丢弃（且不得让整份视图失败）。
    #[tokio::test]
    async fn global_fallback_drops_missing_session() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        let fields = json!([{ "key": "q0", "title": "COLOR", "type": "string" }]);
        peer.set(|script| {
            script.session_forms_status = 404;
            script.global_forms = Some(json!({
                "location": { "directory": script.global_directory },
                "data": [
                    form_item("frm_orphan", None, fields.clone()),
                    form_item("frm_target", Some(SESSION_ID), fields.clone()),
                ],
            }));
        });
        let hub = hub(&fixture, peer.port);

        let view = hub
            .view(&fixture.card)
            .await
            .expect("缺失 sessionID 只丢该项，不得失败整份视图");
        let ids: Vec<&str> = view
            .pending
            .iter()
            .map(|item| match item {
                PendingView::Form { id, .. } => id.as_str(),
                other => panic!("期望表单分支，实际 {other:?}"),
            })
            .collect();
        assert_eq!(
            ids,
            vec!["frm_target"],
            "缺失 sessionID 的表单不得生成 token 或进入 pending"
        );
    }

    /// G2：审批的全局回退同样按 `sessionID` 过滤（缺失字段丢弃）。
    #[tokio::test]
    async fn permissions_fallback_filters_other_session() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| {
            script.session_permissions_status = 404;
            script.global_permissions = vec![
                permission_item("per_foreign", Some("ses_other")),
                permission_item("per_orphan", None),
                permission_item("per_target", Some(SESSION_ID)),
            ];
        });
        let hub = hub(&fixture, peer.port);

        let view = hub.view(&fixture.card).await.expect("全局回退投影");
        let ids: Vec<&str> = view
            .pending
            .iter()
            .map(|item| match item {
                PendingView::Permission { id, .. } => id.as_str(),
                other => panic!("期望审批分支，实际 {other:?}"),
            })
            .collect();
        assert_eq!(
            ids,
            vec!["per_target"],
            "全局回退只保留 sessionID == 目标会话的审批"
        );
    }

    /// R3：审批列表的负面证据可信度按三态归属聚合——任一项归属不可证（缺失/非字符串
    /// `sessionID`）⇒ 整份列表不可用于「请求已消失」；已知其他会话可证「不是目标会话」，
    /// 过滤它们不降低可信度。
    #[test]
    fn permissions_trust_tracks_unassignable_ownership() {
        let (kept, trusted) = permissions_from(
            &json!({ "data": [permission_item("per_1", Some(SESSION_ID))] }),
            SESSION_ID,
        )
        .expect("解析目标会话审批");
        assert_eq!(kept.len(), 1);
        assert!(trusted, "全部可证为目标会话");

        let (kept, trusted) = permissions_from(
            &json!({ "data": [permission_item("per_2", Some("ses_other"))] }),
            SESSION_ID,
        )
        .expect("解析其他会话审批");
        assert!(kept.is_empty(), "已知其他会话仍过滤、不串写");
        assert!(trusted, "已知其他会话不污染负面证据");

        let (_, trusted) = permissions_from(
            &json!({ "data": [
                permission_item("per_3", Some(SESSION_ID)),
                permission_item("per_4", None),
            ] }),
            SESSION_ID,
        )
        .expect("解析混入缺失归属的列表");
        assert!(!trusted, "缺失 sessionID 的条目使整份列表不可作负面证据");

        let (kept, trusted) = permissions_from(
            &json!({ "data": [{ "id": "per_5", "sessionID": 42 }] }),
            SESSION_ID,
        )
        .expect("解析非字符串归属");
        assert!(kept.is_empty(), "非字符串 sessionID 同样不生成待处理项");
        assert!(!trusted, "非字符串 sessionID 同样归属不可证");

        let (kept, trusted) =
            permissions_from(&json!({ "data": [] }), SESSION_ID).expect("解析空列表");
        assert!(kept.is_empty());
        assert!(trusted, "读成功且无不可证项的空列表是可信负面证据");
    }

    /// G2：会话级列表同样过滤（正常情况下不该混入其他会话，但脏数据不得进 pending）。
    #[tokio::test]
    async fn session_level_forms_filter_foreign_and_missing_session() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        let fields = json!([{ "key": "q0", "title": "COLOR", "type": "string" }]);
        peer.set(|script| {
            script.session_forms_status = 200;
            script.forms = vec![
                form_item("frm_foreign", Some("ses_other"), fields.clone()),
                form_item("frm_orphan", None, fields.clone()),
                form_item("frm_target", Some(SESSION_ID), fields.clone()),
            ];
        });
        let hub = hub(&fixture, peer.port);

        let view = hub
            .view(&fixture.card)
            .await
            .expect("会话级脏数据只丢该项，不得失败整份视图");
        let ids: Vec<&str> = view
            .pending
            .iter()
            .map(|item| match item {
                PendingView::Form { id, .. } => id.as_str(),
                other => panic!("期望表单分支，实际 {other:?}"),
            })
            .collect();
        assert_eq!(
            ids,
            vec!["frm_target"],
            "会话级列表也必须只保留 sessionID == 目标会话的条目"
        );
    }

    /// 部分历史只能给出「已知消息」，永远不能作为投递证据。
    #[tokio::test]
    async fn partial_history_never_confirms_delivery() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| {
            script.pages = vec![
                vec![
                    user_message("msg_a", "第一句", 1),
                    user_message("msg_b", "第二句", 2),
                ],
                vec![user_message("msg_c", "第三句", 3)],
            ];
            // 尾页用标量 `cursor:null`（文档形状）；对象形态尾页须恰好含 `previous` 与 `next:null`。
            script.cursor_shape = CursorShape::Scalar;
            script.page_failure = Some(1);
        });
        let hub = hub(&fixture, peer.port);

        let partial = hub.view(&fixture.card).await.expect("部分页仍给出已知消息");
        assert_eq!(partial.messages.len(), 2);
        assert!(
            !hub.delivery_evidence(SESSION_ID),
            "只读到部分页时不得声称消息列表缺席某 id 可作为投递证据"
        );

        peer.set(|script| script.page_failure = None);
        let full = hub.view(&fixture.card).await.expect("完整读");
        assert_eq!(full.messages.len(), 3);
        assert!(hub.delivery_evidence(SESSION_ID), "完整读才可作投递证据");
        assert_eq!(
            full.messages
                .iter()
                .map(|message| message.seq)
                .collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[tokio::test]
    async fn r3_board_snapshot_summary_view_uses_raw_page_before_projection() {
        use windows_projection::display_metadata_from_snapshot;
        use OpenCodeSummaryState::*;
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        let hub = hub(&fixture, peer.port);
        let message = user_message("m1", "内容", 2);
        for (pages, expected) in [
            (vec![vec![]], Empty),
            (vec![vec![json!({"type":"idle"})]], NoText),
            (vec![vec![json!({"type":"agent-switched"})]], NoText),
            (
                vec![vec![
                    json!({"type":"assistant","content":[{"type":"tool","id":"call","name":"task"}]}),
                ]],
                NoText,
            ),
            (
                vec![vec![json!({"type":"user","files":[{"name":"file"}]})]],
                NoText,
            ),
            (vec![vec![message.clone()]], Text),
            (vec![vec![message.clone()], vec![message.clone()]], Text),
            (
                vec![vec![message.clone()], vec![user_message("m1", "冲突", 2)]],
                Unknown,
            ),
            (
                vec![vec![message.clone(), user_message("m2", "倒序", 1)]],
                Unknown,
            ),
            (
                vec![
                    vec![message.clone()],
                    vec![user_message("m2", "跨页倒序", 1)],
                ],
                Unknown,
            ),
            (
                vec![vec![
                    json!({"type":"user","sessionID":"foreign","text":"异窗"}),
                ]],
                Unknown,
            ),
            (vec![vec![], vec![message.clone()]], Unknown),
        ] {
            peer.set(|script| script.pages = pages);
            let snapshot = hub.inner.refresh(&fixture.card).await.unwrap();
            let metadata = display_metadata_from_snapshot(&snapshot, "project", None);
            assert_eq!(metadata.summary_state, expected);
            assert_eq!(
                metadata.last_message.as_deref(),
                (expected == Text).then_some("内容")
            );
        }
        peer.set(|script| {
            script.pages = vec![vec![]];
            script.page_failure = Some(0);
        });
        let failed = hub.inner.refresh(&fixture.card).await.unwrap();
        assert_eq!(failed.summary_state, Unknown);
        assert!(failed.messages_unavailable.is_some());
        peer.set(|script| script.page_failure = None);
        let mut raw = hub.inner.refresh_raw(&fixture.card).await.unwrap();
        assert!(raw.complete && raw.records.is_empty() && raw.messages_unavailable.is_none());
        raw.capabilities.remove(&NativeOperationId::ReadMessages);
        assert_eq!(HubInner::snapshot_from_raw(raw).summary_state, Unknown);
        let mut raw = hub.inner.refresh_raw(&fixture.card).await.unwrap();
        raw.complete = false;
        assert_eq!(HubInner::snapshot_from_raw(raw).summary_state, Unknown);
        assert_eq!(peer.non_get(), 0);
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[tokio::test]
    async fn r3_board_snapshot_summary_display_denial_does_not_change_regular_read_status() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        let client = native_client(peer.port);
        for (status, code) in [
            (403, codes::OC_UNAUTHORIZED),
            (500, codes::OC_TRANSPORT_FAILED),
            (401, codes::OC_UNAUTHORIZED),
        ] {
            peer.set(|script| script.info_status = status);
            let before = peer.total();
            let err =
                windows_projection::read_display_json(&client, INFO_PATH, &[], MAX_RESPONSE_BYTES)
                    .await
                    .unwrap_err();
            assert_eq!(err.code, code);
            assert_eq!(peer.total(), before + 1);
            assert_eq!(client.is_invalidated(), status == 401);
            if status != 401 {
                assert_eq!(
                    client.read_json(INFO_PATH, &[]).await.unwrap_err().code,
                    codes::OC_HTTP_STATUS
                );
                assert_eq!(peer.total(), before + 2);
            }
        }
        assert_eq!(peer.non_get(), 0);
    }

    /// G6：空页即使还带着 cursor 也是终止信号（不能继续追 token）。
    #[tokio::test]
    async fn empty_page_with_cursor_terminates_complete() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| {
            script.pages = vec![
                vec![user_message("msg_a", "a", 1)],
                Vec::new(),
                vec![user_message("msg_b", "b", 2)],
            ];
        });
        let hub = hub(&fixture, peer.port);

        let view = hub.view(&fixture.card).await.expect("投影");
        assert_eq!(view.messages.len(), 1, "空页必须立即终止：其后的页不得再读");
        assert_eq!(
            message_requests(&peer).len(),
            2,
            "首页 + 空页 = 两次请求；空页携带的 cursor 不得被继续消费"
        );
        assert!(view.complete, "空页是权威终止：必须标记为完整");
    }

    /// G6：重复 token 立即停止（不得进入「同一页读到预算耗尽」的死循环）。
    #[tokio::test]
    async fn repeated_cursor_stops_incomplete() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| {
            script.pages = vec![
                vec![user_message("msg_a", "a", 1)],
                vec![user_message("msg_b", "b", 2)],
            ];
            // 第二页回同一个 token c1：重复游标必须立即停止。
            script.cursor_override.insert(1, json!("c1"));
        });
        let hub = hub(&fixture, peer.port);

        let view = hub.view(&fixture.card).await.expect("投影");
        assert_eq!(view.messages.len(), 2, "重复 token 之前的记录都保留");
        assert_eq!(
            message_requests(&peer).len(),
            2,
            "重复 token 必须立即停止，不得反复重读同一页"
        );
        assert!(!view.complete, "重复 token 停止 = 不完整");
        assert!(
            !hub.delivery_evidence(SESSION_ID),
            "重复 token 停止 = 不完整，不得作投递证据"
        );
    }

    /// G6：标量 `cursor`（Windows 2.2.2）必须被消费；首页 order=asc，后续只带 limit+cursor。
    #[tokio::test]
    async fn scalar_cursor_is_consumed() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| {
            script.cursor_shape = CursorShape::Scalar;
            script.pages = vec![
                vec![user_message("msg_a", "a", 1)],
                vec![user_message("msg_b", "b", 2)],
            ];
        });
        let hub = hub(&fixture, peer.port);

        let view = hub.view(&fixture.card).await.expect("投影");
        assert_eq!(view.messages.len(), 2, "标量 cursor 必须读到第二页");
        let requests = message_requests(&peer);
        assert_eq!(requests.len(), 2);
        assert!(
            requests[0].target.contains("order=asc") && !requests[0].target.contains("cursor="),
            "首页必须 order=asc 且不带 cursor：{}",
            requests[0].target
        );
        assert!(
            requests[1].target.contains("cursor=c1") && !requests[1].target.contains("order="),
            "后续页只带 limit+cursor（不得再带 order）：{}",
            requests[1].target
        );
        assert!(view.complete, "游标耗尽必须标记为完整");
        assert!(hub.delivery_evidence(SESSION_ID), "读完整页才可作投递证据");
    }

    /// G6：服务端忽略 cursor（deepObject 陷阱）时只回默认页 —— 必须靠「无进展」停下。
    #[tokio::test]
    async fn deepobject_cursor_page_repeat_stops() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| {
            script.pages = vec![
                vec![user_message("msg_a", "a", 1)],
                vec![user_message("msg_b", "b", 2)],
            ];
            // 服务端静默忽略游标：每次请求都回首页（线上陷阱）。
            script.cursor_stuck = true;
        });
        let hub = hub(&fixture, peer.port);

        let view = hub.view(&fixture.card).await.expect("投影");
        assert_eq!(view.messages.len(), 1, "同一页重复读不得重复记录");
        let requests = message_requests(&peer);
        assert_eq!(requests.len(), 2, "无进展必须第二页就停下，不得烧满预算");
        assert!(
            requests[1].target.contains("cursor=c1") && !requests[1].target.contains("cursor%5B"),
            "后续页必须用标量 cursor，而不是被服务端静默忽略的 deepObject：{}",
            requests[1].target
        );
        assert!(!view.complete, "无进展停止 = 不完整");
        assert!(
            !hub.delivery_evidence(SESSION_ID),
            "无进展停止 = 不完整，不得作投递证据"
        );
    }

    /// G6：空字符串 token 不是尾页（两种回执形态归一）：无法证明读完 ⇒ 不完整。
    #[tokio::test]
    async fn empty_string_cursor_stops_incomplete() {
        for shape in [CursorShape::Scalar, CursorShape::DeepObject] {
            let fixture = fixture();
            let project = fixture.project.canonicalize().unwrap();
            let peer = Peer::start(Script::new(&project)).await;
            peer.set(|script| {
                script.cursor_shape = shape;
                script.pages = vec![
                    vec![user_message("msg_a", "a", 1)],
                    vec![user_message("msg_b", "b", 2)],
                ];
                // 首页回空串 token：既不是「没有游标」，也不能当作读完了。
                script.cursor_override.insert(0, json!(""));
            });
            let hub = hub(&fixture, peer.port);

            let view = hub.view(&fixture.card).await.expect("投影");
            assert_eq!(
                message_requests(&peer).len(),
                1,
                "空串 token 必须原地终止，不得发 `cursor=` 再读一遍"
            );
            assert_eq!(view.messages.len(), 1);
            assert!(!view.complete, "空串 token 不能声明完整");
            assert!(
                !hub.delivery_evidence(SESSION_ID),
                "空串 token 终止不得作投递证据"
            );
        }
    }

    /// 构造一页合法记录 + 一个**存在但畸形**的游标回执：读路径必须原地停止、
    /// 保留已读记录、`complete=false`，且不得作投递证据。
    async fn assert_malformed_cursor_stops_incomplete(cursor: Value, shape: CursorShape) {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| {
            script.cursor_shape = shape;
            script.pages = vec![
                vec![user_message("msg_a", "a", 1)],
                vec![user_message("msg_b", "b", 2)],
            ];
            script.cursor_override.insert(0, cursor);
        });
        let hub = hub(&fixture, peer.port);

        let view = hub.view(&fixture.card).await.expect("投影");
        assert_eq!(view.messages.len(), 1, "畸形游标之前的记录必须保留");
        assert_eq!(
            message_requests(&peer).len(),
            1,
            "畸形游标必须原地终止，不得拿它再发一轮"
        );
        assert!(!view.complete, "畸形游标不能证明读到尾页");
        assert!(
            !hub.delivery_evidence(SESSION_ID),
            "畸形游标终止不得作投递证据"
        );
    }

    /// G6：数字游标是「存在但畸形」⇒ 不完整终止（旧实现会当成尾页）。
    #[tokio::test]
    async fn numeric_cursor_stops_incomplete() {
        assert_malformed_cursor_stops_incomplete(json!(42), CursorShape::Scalar).await;
    }

    /// G6：布尔游标同样是「存在但畸形」⇒ 不完整终止。
    #[tokio::test]
    async fn boolean_cursor_stops_incomplete() {
        assert_malformed_cursor_stops_incomplete(json!(false), CursorShape::Scalar).await;
    }

    /// G6：数组游标不能被当成「没有游标」⇒ 不完整终止。
    #[tokio::test]
    async fn array_cursor_stops_incomplete() {
        assert_malformed_cursor_stops_incomplete(json!(["c1"]), CursorShape::Scalar).await;
    }

    /// G6：`cursor.next` 是数字（非字符串）⇒ 对象存在但畸形 ⇒ 不完整终止。
    #[tokio::test]
    async fn object_cursor_with_numeric_next_stops_incomplete() {
        assert_malformed_cursor_stops_incomplete(json!(42), CursorShape::DeepObject).await;
    }

    /// 构造一页合法记录 + 一个**原始畸形**的 `cursor` JSON 回执：读路径必须原地停止、
    /// 保留已读记录、`complete=false`，且不得作投递证据。
    async fn assert_raw_malformed_cursor_stops_incomplete(raw_cursor: Value) {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| {
            script.pages = vec![
                vec![user_message("msg_a", "a", 1)],
                vec![user_message("msg_b", "b", 2)],
            ];
            script.raw_cursor_override.insert(0, raw_cursor);
        });
        let hub = hub(&fixture, peer.port);

        let view = hub.view(&fixture.card).await.expect("投影");
        assert_eq!(view.messages.len(), 1, "畸形游标之前的记录必须保留");
        assert_eq!(
            message_requests(&peer).len(),
            1,
            "畸形游标必须原地终止，不得拿它再发一轮"
        );
        assert!(!view.complete, "畸形游标不能证明读到尾页");
        assert!(
            !hub.delivery_evidence(SESSION_ID),
            "畸形游标终止不得作投递证据"
        );
    }

    /// G6：缺少 `previous` 的 `{"next": null}` 及其他畸形对象游标都必须停在未完成状态；
    /// 只有恰好含 `previous`（`null` 或非空字符串）与 `next: null` 的对象才是权威尾页。
    #[tokio::test]
    async fn object_cursor_with_null_next_stops_incomplete() {
        for raw_cursor in [
            json!({ "next": null }),
            json!({}),
            json!({ "previous": "", "next": null }),
            json!({ "previous": 123, "next": null }),
            json!({ "previous": null, "next": null, "extra": true }),
            json!({ "previous": null, "next": "" }),
        ] {
            assert_raw_malformed_cursor_stops_incomplete(raw_cursor).await;
        }
    }

    /// G6：单页非空且对象尾页为 `{"previous": null, "next": null}` ⇒ `complete=true`
    /// 且可作投递证据。
    #[tokio::test]
    async fn deepobject_single_page_tail_cursor_is_complete() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| {
            script.cursor_shape = CursorShape::DeepObject;
            script.pages = vec![vec![user_message("msg_only", "only", 1)]];
            script
                .raw_cursor_override
                .insert(0, json!({ "previous": null, "next": null }));
        });
        let hub = hub(&fixture, peer.port);

        let view = hub.view(&fixture.card).await.expect("投影");
        assert_eq!(view.messages.len(), 1);
        assert_eq!(message_requests(&peer).len(), 1);
        assert!(view.complete, "权威对象尾页必须标记为完整");
        assert!(
            hub.delivery_evidence(SESSION_ID),
            "权威对象尾页完整读必须可作投递证据"
        );
    }

    /// G6：多页非空对象游标（3 页，尾页 `{"previous": "c2", "next": null}`）⇒
    /// 全部记录合并、`complete=true`、可作投递证据。
    #[tokio::test]
    async fn deepobject_multi_page_tail_cursor_merges_all_and_completes() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| {
            script.cursor_shape = CursorShape::DeepObject;
            script.pages = vec![
                vec![user_message("msg_1", "one", 1)],
                vec![user_message("msg_2", "two", 2)],
                vec![user_message("msg_3", "three", 3)],
            ];
            script
                .raw_cursor_override
                .insert(0, json!({ "previous": null, "next": "c1" }));
            script
                .raw_cursor_override
                .insert(1, json!({ "previous": "c1", "next": "c2" }));
            script
                .raw_cursor_override
                .insert(2, json!({ "previous": "c2", "next": null }));
        });
        let hub = hub(&fixture, peer.port);

        let view = hub.view(&fixture.card).await.expect("投影");
        assert_eq!(view.messages.len(), 3, "三页记录必须全部合并");
        assert_eq!(
            view.messages
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>(),
            vec!["one", "two", "three"]
        );
        assert_eq!(message_requests(&peer).len(), 3);
        assert!(view.complete, "三页权威对象尾页必须标记为完整");
        assert!(
            hub.delivery_evidence(SESSION_ID),
            "三页完整读必须可作投递证据"
        );
    }

    #[test]
    fn r3_operation_evidence_duplicate_pending_ids_are_not_trusted() {
        let permission = json!({"sessionID":SESSION_ID,"id":"p","action":"read","resources":["fixture"],"save":["fixture"]});
        let form = json!({"sessionID":SESSION_ID,"id":"f","title":"Group","fields":[{"key":"q","type":"string","title":"Color"}]});
        assert!(
            permissions_from(&json!({"data":[permission]}), SESSION_ID)
                .unwrap()
                .1
        );
        assert!(
            !permissions_from(&json!({"data":[permission,permission]}), SESSION_ID)
                .unwrap()
                .1
        );
        assert!(forms_from(&json!({"data":[form]}), SESSION_ID).unwrap().1);
        assert!(
            !forms_from(&json!({"data":[form,form]}), SESSION_ID)
                .unwrap()
                .1
        );
    }

    /// G6：游标分类矩阵——只有真正的尾页形状才是 `End`；存在但畸形一律 `Empty`。
    #[test]
    fn next_cursor_classifies_tail_and_malformed_shapes() {
        assert!(matches!(next_cursor(&json!({})), PageCursor::End));
        assert!(matches!(
            next_cursor(&json!({ "cursor": null })),
            PageCursor::End
        ));
        assert!(matches!(
            next_cursor(&json!({ "cursor": { "previous": null, "next": null } })),
            PageCursor::End
        ));
        assert!(matches!(
            next_cursor(&json!({ "cursor": { "previous": "prev_1", "next": null } })),
            PageCursor::End
        ));
        assert!(matches!(
            next_cursor(&json!({ "cursor": "c1" })),
            PageCursor::Next("c1")
        ));
        assert!(matches!(
            next_cursor(&json!({ "cursor": { "next": "c2" } })),
            PageCursor::Next("c2")
        ));
        for page in [
            json!({ "cursor": "" }),
            json!({ "cursor": 1 }),
            json!({ "cursor": true }),
            json!({ "cursor": ["c1"] }),
            json!({ "cursor": {} }),
            json!({ "cursor": { "next": null } }),
            json!({ "cursor": { "previous": "", "next": null } }),
            json!({ "cursor": { "previous": 123, "next": null } }),
            json!({ "cursor": { "previous": null, "next": null, "extra": 1 } }),
            json!({ "cursor": { "next": 7 } }),
            json!({ "cursor": { "next": "" } }),
            json!({ "cursor": { "previous": null, "next": "" } }),
        ] {
            assert!(
                matches!(next_cursor(&page), PageCursor::Empty),
                "存在但畸形的游标必须按 Empty 处理：{page}"
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn r3_create_restore_cf1_view_permit_switch_never_reads_second_service() {
        use crate::services::opencode_native::platform_target::{process_creation, VerifiedPeer};
        let f = fixture();
        let a = Peer::start(Script::new(&f.project)).await;
        let b = Peer::start(Script::new(&f.project)).await;
        let hub = hub(&f, a.port);
        let pid = std::process::id();
        let creation = process_creation(pid).unwrap();
        let descriptor = |port| ServiceDescriptor {
            runtime: RuntimeKey {
                service_id: SERVICE_ID.into(),
                pid,
                started_at_ms: (creation / 1_000_000 * 1000) as i64,
            },
            endpoint: reqwest::Url::parse(&format!("http://127.0.0.1:{port}")).unwrap(),
            password: PASSWORD.into(),
            version: "2.0.22".into(),
            explicit: false,
        };
        let key = WindowsWindowKey {
            session_id: SESSION_ID.into(),
            pid,
            started_at_ms: STARTED_AT_MS,
            boot: "same".into(),
        };
        let hold = Arc::new(BridgeStartHold::new());
        windows_projection::WINDOWS_VIEW_PERMIT_HOLDS
            .lock()
            .unwrap()
            .insert(key.clone(), Arc::downgrade(&hold));
        let registered = std::sync::atomic::AtomicU16::new(a.port);
        let original = descriptor(a.port);
        let read = async {
            let (_guard, _revision) = hub.inner.acquire_view_permit(&key).await;
            let current = registered.load(Ordering::SeqCst);
            let peer = VerifiedPeer {
                address: ([127, 0, 0, 1], current).into(),
                pid,
                creation,
            };
            HubInner::read_discovered_info(&descriptor(current), peer, Some((&original, creation)))
                .await
        };
        let change = async {
            hold.started.notified().await;
            registered.store(b.port, Ordering::SeqCst);
            hold.release.notify_one();
        };
        let (result, ()) = tokio::join!(read, change);
        assert_eq!(b.total(), 0, "wrong service was contacted");
        assert_eq!(result.unwrap_err().code, codes::OC_GENERATION_MISMATCH);
        let peer = VerifiedPeer {
            address: ([127, 0, 0, 1], a.port).into(),
            pid,
            creation,
        };
        assert!(
            HubInner::read_discovered_info(&original, peer, Some((&original, creation + 1)))
                .await
                .is_err()
        );
        assert_eq!(a.total(), 0);
        HubInner::read_discovered_info(&original, peer, Some((&original, creation)))
            .await
            .unwrap();
        assert_eq!(a.total(), 1);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn r3_create_restore_cf1_cross_page_overlap_preserves_only_consistent_first_ids() {
        let f = fixture();
        let project = f.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        let id = "msg_act_create_overlap";
        for conflict in [false, true] {
            let mut first = user_message(id, "a", 1);
            first["ambiguous_first_ids"] = json!(false);
            let mut second = first.clone();
            if conflict {
                second["text"] = json!("different");
            }
            peer.set(|script| {
                script.pages = vec![vec![first], vec![second, user_message("msg_b", "b", 2)]]
            });
            let (rows, complete, _, ambiguous, _) = read_records_with(
                &native_client(peer.port),
                &native_target(&project),
                2,
                10,
                1024 * 1024,
                &mut Default::default(),
                false,
            )
            .await
            .unwrap();
            assert_eq!(rows.len(), 2);
            assert!(complete);
            assert_eq!(ambiguous.contains(id), conflict);
        }
    }

    /// G6：同一页里重复的原生 id 只能保留一条（merge_record 去重）。
    #[tokio::test]
    async fn duplicate_ids_within_one_page_are_merged() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| {
            script.pages = vec![vec![
                user_message("msg_a", "a", 1),
                user_message("msg_a", "a-latest", 2),
            ]];
            // 单页即尾页：使用标量 `cursor:null` 形态（对象权威尾页见 `deepobject_single_page_tail_cursor_is_complete`）。
            script.cursor_shape = CursorShape::Scalar;
        });
        let hub = hub(&fixture, peer.port);

        let view = hub.view(&fixture.card).await.expect("投影");
        assert_eq!(view.messages.len(), 1, "同页重复 id 只能出现一次");
        assert!(view.complete, "单页且无游标是权威尾页");
        assert!(hub.delivery_evidence(SESSION_ID));
        assert_eq!(message_requests(&peer).len(), 1);
    }

    /// G6：单页没有新增记录 id（全是重复）同样是无进展，必须停下且不完整。
    #[tokio::test]
    async fn no_new_ids_stops_incomplete() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| {
            script.pages = vec![
                vec![user_message("msg_a", "a", 1)],
                vec![user_message("msg_a", "a", 1)],
            ];
        });
        let hub = hub(&fixture, peer.port);

        let view = hub.view(&fixture.card).await.expect("投影");
        assert_eq!(view.messages.len(), 1, "重复 id 不得重复记录");
        assert_eq!(message_requests(&peer).len(), 2, "无新 id 的那一页即终止");
        assert!(!view.complete, "无新 id 不是「读完了」");
        assert!(
            !hub.delivery_evidence(SESSION_ID),
            "无新 id 不是「读完了」，不得作投递证据"
        );
    }

    /// G6：最多 20 页；预算耗尽停止 = 不完整。
    #[tokio::test]
    async fn page_budget_stops_incomplete() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| {
            script.pages = (0..MAX_MESSAGE_PAGES + 1)
                .map(|index| {
                    vec![user_message(
                        &format!("msg_{index}"),
                        &format!("m{index}"),
                        index as i64,
                    )]
                })
                .collect();
        });
        let hub = hub(&fixture, peer.port);

        let view = hub.view(&fixture.card).await.expect("投影");
        assert_eq!(view.messages.len(), MAX_MESSAGE_PAGES);
        assert_eq!(message_requests(&peer).len(), MAX_MESSAGE_PAGES);
        assert!(!view.complete, "预算耗尽停止 = 不完整");
        assert!(
            !hub.delivery_evidence(SESSION_ID),
            "预算耗尽停止 = 不完整，不得作投递证据"
        );
    }

    /// R3：`OC_RESPONSE_TOO_LARGE` 时对**同一 cursor** 折半重试 limit（20→10→5→2→1）。
    ///
    /// 用 1 MiB 的测试预算 + 2 MiB 的假页把降档变成小夹具可证；同时断言重试不消耗
    /// 页预算（页预算 2 仍读到两个成功页）、降档只作用于当前页（换 cursor 后回到 20）。
    #[tokio::test]
    async fn oversized_message_page_downshifts_limit() {
        assert_eq!(MESSAGE_LIMIT, 20, "R3：单页 limit 必须是 20");
        assert_eq!(MESSAGE_LIMIT_LADDER, [20, 10, 5, 2, 1], "降档阶梯固定");
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| {
            script.pages = vec![
                vec![user_message("msg_a", "a", 1)],
                vec![user_message("msg_b", "b", 2)],
                vec![user_message("msg_c", "c", 3)],
            ];
            // limit ≥ 10 的页超过 1 MiB 测试预算；limit 5 正常（2 MiB 填充）。
            script.oversize_trigger_limit = Some(10);
            script.oversize_padding_bytes = 2 * 1024 * 1024;
        });
        let client = native_client(peer.port);
        let target = native_target(&project);

        let (records, complete, _oversize, _, _) = read_records_with(
            &client,
            &target,
            2,
            10,
            1024 * 1024,
            &mut Default::default(),
            false,
        )
        .await
        .expect("降档后必须读成功");

        assert_eq!(records.len(), 2, "页预算 2：两个成功页各一条记录");
        assert!(!complete, "页预算耗尽停止 = 不完整");
        let requests = message_requests(&peer);
        let limits: Vec<String> = requests
            .iter()
            .map(|request| query_param(&request.target, "limit").expect("每页都带 limit"))
            .collect();
        assert_eq!(
            limits,
            vec!["20", "10", "5", "20", "10", "5"],
            "每页各自的同一 cursor 折半 20→10→5；换页后从默认 20 重新开始"
        );
        assert!(
            requests[..3].iter().all(|request| {
                request.target.contains("order=asc") && !request.target.contains("cursor=")
            }),
            "首页的**每一次**降档重试都必须 order=asc 且不带 cursor：{:?}",
            requests[..3]
                .iter()
                .map(|request| request.target.as_str())
                .collect::<Vec<_>>()
        );
        assert!(
            requests[3..]
                .iter()
                .all(|request| query_param(&request.target, "cursor").as_deref() == Some("c1")),
            "第二页的三次尝试必须落在同一个 cursor c1 上"
        );
        assert!(
            requests[3..]
                .iter()
                .all(|request| !request.target.contains("order=")),
            "后续页（含降档重试）只带 limit+cursor，不得带 order：{:?}",
            requests[3..]
                .iter()
                .map(|request| request.target.as_str())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            requests.len(),
            6,
            "四次降档重试不得消耗 2 页预算（2 个成功页 + 4 次重试）"
        );
    }

    /// R3：limit=1 仍超限 ⇒ 停止、保留已读记录、`complete=false`，绝不冒充完整；
    /// 不得在 limit=1 上继续重试（总尝试 1 + 5 次即止）。
    #[tokio::test]
    async fn oversize_at_limit_one_marks_incomplete() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| {
            script.pages = vec![
                vec![user_message("msg_a", "a", 1)],
                vec![user_message("msg_b", "b", 2)],
            ];
            // 第二页起、任何 limit 都超预算（2 MiB 填充 > 1 MiB 预算）。
            script.oversize_trigger_limit = Some(1);
            script.oversize_from_cursor = 1;
            script.oversize_padding_bytes = 2 * 1024 * 1024;
        });
        let client = native_client(peer.port);
        let target = native_target(&project);

        let (records, complete, _oversize, _, _) = read_records_with(
            &client,
            &target,
            MAX_MESSAGE_PAGES,
            MAX_MESSAGE_PAGE_ATTEMPTS,
            1024 * 1024,
            &mut Default::default(),
            false,
        )
        .await
        .expect("limit=1 仍超限只停止，不上抛错误");

        assert_eq!(records.len(), 1, "已读记录必须保留");
        assert!(!complete, "limit=1 仍超限停止 = 不完整");
        let requests = message_requests(&peer);
        let limits: Vec<String> = requests
            .iter()
            .map(|request| query_param(&request.target, "limit").expect("每页都带 limit"))
            .collect();
        assert_eq!(
            limits,
            vec!["20", "20", "10", "5", "2", "1"],
            "首页一次 + 超限页阶梯 20→10→5→2→1 后停止"
        );
        assert_eq!(requests.len(), 6, "limit=1 之后不得再重试");
        assert!(
            requests[1..]
                .iter()
                .all(|request| query_param(&request.target, "cursor").as_deref() == Some("c1")),
            "阶梯上的每次重试都必须带同一个 cursor"
        );
    }

    /// G5 回归：单条 16 MiB 附件的 22.4 MB 级读回在旧 4 MiB 上限下直接
    /// `OC_RESPONSE_TOO_LARGE`。这里用 >4 MiB（5 MiB）消息页证明真实 32 MiB 预算下
    /// 能完整解析且 `complete` 正确；不提交大文件，正文在内存里生成。
    #[tokio::test]
    async fn large_message_page_over_four_mib_reads_under_real_budget() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        // 5 MiB 正文 → JSON 体 > 4 MiB（旧上限），但远小于 32 MiB。
        let text = "x".repeat(5 * 1024 * 1024);
        peer.set(|script| {
            script.pages = vec![vec![user_message("msg_big", &text, 1)]];
            script.cursor_shape = CursorShape::Scalar; // 标量尾页 `cursor:null`
        });
        let hub = hub(&fixture, peer.port);

        let view = hub
            .view(&fixture.card)
            .await
            .expect(">4 MiB 的消息页在 32 MiB 预算内必须读回");
        assert_eq!(view.messages.len(), 1);
        assert_eq!(view.messages[0].content.len(), text.len());
        assert!(view.complete, "单页无游标 = 权威尾页");
        assert!(hub.delivery_evidence(SESSION_ID));
        assert_eq!(message_requests(&peer).len(), 1, "5 MiB 不需要降档重试");
    }

    /// G5：22.4 MB 附件读回在真实 32 MiB 整包预算内必须解析成功。
    ///
    /// 旧 4 MiB 上限会把合法的 16 MiB 附件（base64 后约 22.4 MB）直接判成
    /// `OC_RESPONSE_TOO_LARGE`。这里用生产常量 [`MAX_RESPONSE_BYTES`] 作为注入预算
    /// （不是更小的测试预算），让假 peer 回一页带 `files[0].data` 的记录：
    /// 请求一次、记录可投影、页尾无游标 ⇒ `complete=true`。正文在内存生成，不提交夹具。
    #[tokio::test]
    async fn large_attachment_readback_parses_under_real_32_mib_budget() {
        // 22.4 MB（十进制）= 22_400_000 B；16 B 一段，正好整除。
        let data = "QUJDREVGR0gAAAA=".repeat(22_400_000 / 16);
        let data_len = data.len();
        assert_eq!(data_len, 22_400_000);
        assert!(
            data_len + 1024 < MAX_RESPONSE_BYTES,
            "22.4 MB 附件必须落在 32 MiB 预算内：{data_len} vs {MAX_RESPONSE_BYTES}"
        );
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        let mut record = user_message("msg_big_attachment", "看这个大附件", 1);
        record["files"] = json!([{ "name": "big.bin", "data": data }]);
        peer.set(|script| {
            script.pages = vec![vec![record]];
            script.cursor_shape = CursorShape::Scalar; // 标量尾页 `cursor:null`
        });
        let client = native_client(peer.port);
        let target = native_target(&project);

        let (records, complete, _oversize, _, _) = read_records_with(
            &client,
            &target,
            MAX_MESSAGE_PAGES,
            MAX_MESSAGE_PAGE_ATTEMPTS,
            MAX_RESPONSE_BYTES,
            &mut Default::default(),
            false,
        )
        .await
        .expect("合法 22.4 MB 附件必须在真实 32 MiB 预算内读回");

        assert_eq!(records.len(), 1, "一页一条记录");
        assert!(complete, "单页且无游标 = 权威尾页");
        assert_eq!(message_requests(&peer).len(), 1, "合法大页不需要降档重读");
        assert_eq!(
            records[0]
                .pointer("/files/0/data")
                .and_then(Value::as_str)
                .map(str::len),
            Some(data_len),
            "附件正文必须完整保留（不得截断）"
        );
        let messages = project_messages(&json!({ "data": records })).expect("消息必须可投影");
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].content, "看这个大附件");
    }

    /// D-N5-4（恰 20 MiB 合计附件形态：单条记录超真实 32 MiB 预算）：**读面整体不得 409**。
    ///
    /// 视图必须优雅降级（200 形状：可达内容保留 + `complete=false`），且终止原因
    /// 如实标注为超限（`partialReason=OC_RESPONSE_TOO_LARGE`），不与预算耗尽等其它
    /// 部分原因混同；超限记录的数量与内容保持未知（不冒充读过）。回归钉住：
    /// 任何把超限读面重新变成整体错误的改动都会在本用例变红。
    #[tokio::test]
    async fn oversize_message_page_degrades_view_with_honest_annotation() {
        // 每个档位由真实 HTTP 长度头触发生产限制，避免模拟服务反复序列化数十 MiB。
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| script.oversized_message_content_length = true);
        let hub = hub(&fixture, peer.port);
        let view = hub
            .view(&fixture.card)
            .await
            .expect("超限会话的视图必须 200 形状可用（读写面保留），不得整体 409");
        assert_eq!(view.messages.len(), 0, "超限页不可达：零记录（不冒充读过）");
        assert!(!view.complete, "从未读到权威终止：不得声明完整");
        assert_eq!(
            view.partial_reason.as_deref(),
            Some(codes::OC_RESPONSE_TOO_LARGE),
            "终止原因必须如实标注为超限（D-N5-4）"
        );
        // 降档阶梯走满后停止（预算有界），不再有任何一次成功消息页。
        let limits: Vec<String> = message_requests(&peer)
            .iter()
            .filter_map(|request| query_param(&request.target, "limit"))
            .collect();
        assert_eq!(
            limits,
            vec!["20", "10", "5", "2", "1"],
            "视图链路同样走完整降档阶梯后如实停止"
        );
    }

    /// R3：**首页**每一档 limit 都超预算，limit=1 仍超限 ⇒ 零记录 + 不完整，
    /// 尝试次数受阶梯约束（不是无限降档/重试）。区别于既有「第二页才超限」用例。
    #[tokio::test]
    async fn first_page_all_oversize_stops_with_zero_records() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| {
            script.pages = vec![vec![user_message("msg_a", "a", 1)]];
            // 首页任何 limit 都超 1 MiB 测试预算（2 MiB 填充）。
            script.oversize_trigger_limit = Some(1);
            script.oversize_from_cursor = 0;
            script.oversize_padding_bytes = 2 * 1024 * 1024;
        });
        let client = native_client(peer.port);
        let target = native_target(&project);

        let (records, complete, _oversize, _, _) = read_records_with(
            &client,
            &target,
            MAX_MESSAGE_PAGES,
            MAX_MESSAGE_PAGE_ATTEMPTS,
            1024 * 1024,
            &mut Default::default(),
            false,
        )
        .await
        .expect("首页超限只降档，不上抛错误");

        assert!(records.is_empty(), "首页从未读成功：零记录");
        assert!(!complete, "首页都没读到，不能声明完整");
        // D-N5-4：降档到 1 仍超限的终止必须带超限标注（区别于预算耗尽等其它部分原因）。
        assert!(_oversize, "首页超限终止必须如实标注 oversize_stopped");
        let requests = message_requests(&peer);
        let limits: Vec<String> = requests
            .iter()
            .map(|request| query_param(&request.target, "limit").expect("每页都带 limit"))
            .collect();
        assert_eq!(
            limits,
            vec!["20", "10", "5", "2", "1"],
            "首页也必须走完整降档阶梯后停在 1"
        );
        assert!(
            requests.len() <= MESSAGE_LIMIT_LADDER.len() + 1,
            "尝试次数必须有界（阶梯长度 + 1），实际 {}",
            requests.len()
        );
        assert!(
            requests.iter().all(|request| {
                request.target.contains("order=asc") && !request.target.contains("cursor=")
            }),
            "首页（含降档重试）必须始终 order=asc 且不带 cursor：{:?}",
            requests
                .iter()
                .map(|request| request.target.as_str())
                .collect::<Vec<_>>()
        );
    }

    /// 重连后的重建会读到重叠页：按原生消息 id 去重，seq 在去重之后生成。
    #[tokio::test]
    async fn reconnect_rebuild_deduplicates_message_ids() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| {
            script.pages = vec![vec![
                user_message("msg_a", "a", 1),
                user_message("msg_b", "b", 2),
            ]];
        });
        let hub = hub(&fixture, peer.port);
        let mut rx = hub.watch(SESSION_ID);

        let first = hub.view(&fixture.card).await.expect("首次投影");
        assert_eq!(first.messages.len(), 2);
        let _ = rx.borrow_and_update();

        // 断线重连后补读：第二页与第一页有重叠 id。
        peer.set(|script| {
            script.pages = vec![
                vec![user_message("msg_a", "a", 1), user_message("msg_b", "b", 2)],
                vec![user_message("msg_b", "b", 2), user_message("msg_c", "c", 3)],
            ];
        });
        wait_for(|| peer.event_conns() >= 1, "事件流建连").await;
        peer.push_event();
        tokio::time::timeout(WAIT, rx.changed())
            .await
            .expect("事件必须触发只读重建并发布修订")
            .expect("watch 未关闭");

        let rebuilt = hub.view(&fixture.card).await.expect("重建后投影");
        let contents: Vec<&str> = rebuilt
            .messages
            .iter()
            .map(|m| m.content.as_str())
            .collect();
        assert_eq!(contents, vec!["a", "b", "c"], "重叠 id 不得重复出现");
        assert_eq!(
            rebuilt.messages.iter().map(|m| m.seq).collect::<Vec<_>>(),
            vec![0, 1, 2],
            "seq 在去重之后生成"
        );
        assert_eq!(peer.event_conns(), 1, "重建不得另开事件流");
    }

    #[tokio::test]
    async fn public_message_identity_survives_reordering_and_revision() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|s| s.pages = vec![vec![user_message("native_a", "first", 1)]]);
        let hub = hub(&fixture, peer.port);
        let first = serde_json::to_value(hub.view(&fixture.card).await.unwrap()).unwrap();
        assert_eq!(first["messageIds"]["0"], "native_a");
        peer.set(|s| {
            s.pages = vec![vec![
                user_message("native_b", "earlier", 0),
                user_message("native_a", "revised", 1),
            ]]
        });
        let next = serde_json::to_value(hub.view(&fixture.card).await.unwrap()).unwrap();
        assert_eq!(next["messageIds"]["1"], "native_a");
        assert_eq!(next["messages"][1]["content"], "revised");
    }

    #[tokio::test]
    async fn unchanged_client_reads_do_not_publish_read_feedback() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        let hub = hub(&fixture, peer.port);
        let mut a = hub.watch(SESSION_ID);
        let mut b = hub.watch(SESSION_ID);
        let first = hub.view(&fixture.card).await.unwrap();
        a.borrow_and_update();
        b.borrow_and_update();
        let second = hub.view(&fixture.card).await.unwrap();
        assert_eq!(second.messages, first.messages);
        assert_eq!(second.revision, first.revision);
        assert!(!a.has_changed().unwrap(), "无内容变化不应唤醒客户端 A");
        assert!(!b.has_changed().unwrap(), "无内容变化不应唤醒客户端 B");
        assert_eq!(
            hub.view(&fixture.card).await.unwrap().revision,
            first.revision
        );
    }

    /// 两个订阅者共享同一个 SSE 上游：假 peer 只看到一条事件连接。
    #[tokio::test]
    async fn two_watchers_share_one_upstream_stream() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| {
            script.pages = vec![vec![user_message("msg_a", "a", 1)]];
        });
        let hub = hub(&fixture, peer.port);
        let mut first = hub.watch(SESSION_ID);
        hub.view(&fixture.card).await.expect("投影");
        wait_for(|| peer.event_conns() >= 1, "事件流建连").await;
        // 第二个订阅者与再次投影都必须复用同一条上游，而不是各自新开。
        let mut second = hub.watch(SESSION_ID);
        hub.view(&fixture.card).await.expect("二次投影");
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        assert_eq!(peer.event_conns(), 1, "两个订阅者只能有一个上游流");

        let _ = first.borrow_and_update();
        let _ = second.borrow_and_update();
        peer.push_event();
        tokio::time::timeout(WAIT, first.changed())
            .await
            .expect("第一个订阅者必须收到修订")
            .expect("watch 未关闭");
        tokio::time::timeout(WAIT, second.changed())
            .await
            .expect("第二个订阅者必须收到修订")
            .expect("watch 未关闭");
        assert_eq!(peer.event_conns(), 1, "重建不得新增事件连接");
    }

    /// 实机回归（2026-11-22）：tool-call 的 id 必须绑定到**它自己的**投影下标。
    ///
    /// 曾经的实现按 content 顺序二次推断下标，遇到「completed 工具随后多推一条 tool-result」
    /// 就从那里起错位，最终整条消息的 `toolCallIds` 为空——手机端于是永远无法把官方表单结果
    /// 归位到原提问（实机浏览器验证发现：结果读到了，但一处也不挂）。
    #[test]
    fn chat_projection_tool_call_ids_survive_completed_tool_results() {
        let records = vec![json!({
            "id": "msg_a",
            "type": "assistant",
            "time": {"created": 1},
            "content": [
                {"type": "reasoning", "text": "think"},
                {"type": "tool", "id": "call_q1", "name": "question",
                 "state": {"status": "completed", "input": {}, "output": "ok"}},
                {"type": "text", "text": "after"}
            ]
        })];
        let projection = project_records_with_seq(&records).unwrap();
        // 四条消息：thinking(0) / tool-call(1) / tool-result(2) / text(3) —— 共 4 条；
        // 关键是 tool-call 的下标 1 必须映射到 call_q1，其余下标不得映射。
        assert_eq!(
            projection.tool_call_ids.get(&1).map(String::as_str),
            Some("call_q1")
        );
        assert_eq!(
            projection.tool_call_ids.len(),
            1,
            "{:?}",
            projection.tool_call_ids
        );
        assert_eq!(projection.messages[1].event_id.as_deref(), Some("call_q1"));
        assert_eq!(projection.messages[2].event_id.as_deref(), Some("call_q1"));
        assert!(projection.messages[0].event_id.is_none());
        assert!(projection.messages[3].event_id.is_none());
        assert_eq!(projection.messages[1].kind, "tool-call");
        assert_eq!(
            projection.messages[1].tool_name.as_deref(),
            Some("question")
        );
    }

    // OpenCode 2.x 生产问答 T.ask 将 assistant 消息和工具调用 ID 放在 metadata.tool。
    #[tokio::test]
    async fn chat_projection_form_result_serializes_native_tool_link() {
        let metadata = json!({"kind": "question", "tool": {
            "messageID": "msg_assistant", "id": "call_question"
        }});
        let result = chat_projection_form_detail_json(Some(metadata)).await;
        assert_eq!(
            (result.get("toolMessageId"), result.get("toolCallId")),
            (Some(&json!("msg_assistant")), Some(&json!("call_question")))
        );
    }

    #[tokio::test]
    async fn chat_projection_incomplete_tool_link_keeps_answered_result() {
        for metadata in [
            None,
            Some(json!({"kind": "question", "tool": "invalid"})),
            Some(json!({"kind": "question", "tool": {"id": "call_only"}})),
        ] {
            let result = chat_projection_form_detail_json(metadata).await;
            assert_eq!(result["status"], "answered");
            assert!(result["answers"].get("q0").is_some());
            for key in ["toolMessageId", "toolCallId"] {
                assert!(
                    result.get(key).is_none_or(Value::is_null),
                    "{key}: {result}"
                );
            }
        }
    }

    async fn chat_projection_form_detail_json(metadata: Option<Value>) -> Value {
        let fixture = fixture();
        let peer = Peer::start(Script::new(&fixture.project.canonicalize().unwrap())).await;
        peer.set(|script| script.form_metadata = metadata);
        let result = hub(&fixture, peer.port)
            .form_result(&fixture.card, "frm-test")
            .await
            .expect("metadata 不应阻止读取原生结果");
        serde_json::to_value(result).unwrap()
    }

    #[test]
    fn chat_projection_form_status_only_answered_keeps_answers() {
        let answer = json!({"q0": "blue"});
        for (status, expected) in [
            (Some("answered"), "answered"),
            (Some("cancelled"), "cancelled"),
            (Some("pending"), "pending"),
            (Some("unknown"), "unknown"),
            (Some("unrecognized"), "unknown"),
            (None, "unknown"),
        ] {
            let spec = FormSpec {
                id: "frm-test".into(),
                fields: Vec::new(),
                content_hash: String::new(),
            };
            let result =
                form_result_from(SESSION_ID, "frm-test", &spec, status, Some(&answer), None);
            assert_eq!(
                (result.status.as_str(), result.answers.contains_key("q0")),
                (expected, expected == "answered")
            );
        }
    }

    // 会话 GET 的 data.model 是只读来源；模型只允许给公开视图新增一个顶层键。
    #[tokio::test]
    async fn chat_projection_public_view_adds_only_model_for_valid_session_model() {
        let fixture = fixture();
        let peer = Peer::start(Script::new(&fixture.project.canonicalize().unwrap())).await;
        let hub = hub(&fixture, peer.port);
        let baseline = serde_json::to_value(hub.view(&fixture.card).await.unwrap()).unwrap();
        let mut expected_keys: std::collections::BTreeSet<_> =
            baseline.as_object().unwrap().keys().cloned().collect();
        assert!(expected_keys.insert("model".to_owned()));
        for model in [
            json!({"id": "test-model", "providerID": "test-provider", "variant": "fast"}),
            json!({"id": "test-model", "providerID": "test-provider"}),
        ] {
            peer.set(|script| script.session_model = Some(model.clone()));
            let view = serde_json::to_value(hub.view(&fixture.card).await.unwrap()).unwrap();
            assert_eq!(view.get("model"), Some(&model));
            assert_eq!(
                view.as_object()
                    .unwrap()
                    .keys()
                    .cloned()
                    .collect::<std::collections::BTreeSet<_>>(),
                expected_keys
            );
        }
    }

    #[tokio::test]
    async fn chat_projection_public_view_omits_missing_or_invalid_session_model() {
        let fixture = fixture();
        let peer = Peer::start(Script::new(&fixture.project.canonicalize().unwrap())).await;
        let hub = hub(&fixture, peer.port);
        for model in [
            None,
            Some(json!("invalid")),
            Some(json!({"id": "no-provider"})),
        ] {
            peer.set(|script| script.session_model = model);
            let view = serde_json::to_value(hub.view(&fixture.card).await.unwrap()).unwrap();
            assert!(!view.as_object().unwrap().contains_key("model"));
        }
    }

    /// view 与事件重建都只读：假 peer 记录到的非 GET 请求必须为 0。
    #[tokio::test]
    async fn view_and_event_rebuild_never_write() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| {
            script.pages = vec![vec![user_message("msg_a", "a", 1)]];
            script.forms = vec![pending_form(json!([
                { "key": "q0", "title": "COLOR", "type": "string" }
            ]))];
            script.permissions = vec![json!({
                "id": "per_fixture",
                "sessionID": SESSION_ID,
                "action": "read",
                "resources": [".env"],
                "source": { "type": "tool", "messageID": "msg_a", "id": "call_1" },
            })];
            script.inbox = vec![json!({
                "id": "msg_queue",
                "type": "user",
                "payload": { "text": "排队中" },
                "delivery": "queue",
            })];
        });
        let hub = hub(&fixture, peer.port);
        let mut rx = hub.watch(SESSION_ID);

        let view = hub.view(&fixture.card).await.expect("投影");
        assert_eq!(view.pending.len(), 2, "表单与审批都属于 pending");
        assert_eq!(view.inbox.len(), 1);
        let _ = rx.borrow_and_update();
        wait_for(|| peer.event_conns() >= 1, "事件流建连").await;
        peer.push_event();
        tokio::time::timeout(WAIT, rx.changed())
            .await
            .expect("事件重建")
            .expect("watch 未关闭");
        hub.view(&fixture.card).await.expect("二次投影");

        assert_eq!(peer.non_get(), 0, "只读任务不得发出任何写请求");
        assert!(
            peer.log().iter().all(|request| request.method == "GET"),
            "所有原生请求都必须是 GET"
        );
        assert!(peer.total() > 0, "必须真的读过原生端点");
    }

    /// 惰性容器：`new`/`with_sources` 不发现、不连接；未登记服务在投影时才给出受控错误。
    #[tokio::test]
    async fn hub_is_lazy_and_reports_unregistered_service_on_view() {
        let fixture = fixture();
        let hub = NativeHub::with_coordinator_sources(
            DeviceStore::memory(),
            DiscoveryInput {
                state_file: fixture.state_file.clone(),
                home: fixture.home.clone(),
            },
            process_fact(),
        );
        // 没有登记文件也能建容器、能订阅（这一步不触达服务）。
        let receiver = hub.watch(SESSION_ID);
        assert_eq!(*receiver.borrow(), 0);

        let err = hub
            .view(&fixture.card)
            .await
            .expect_err("未登记服务不得投影");
        assert_eq!(err.code, codes::OC_SERVICE_NOT_REGISTERED);
        assert!(
            !err.message.contains(PASSWORD),
            "错误文案不得含凭据：{}",
            err.message
        );
    }

    /// token 规则：消息增长不轮换；表单内容变化轮换 context token；代际变化轮换 binding token。
    #[tokio::test]
    async fn tokens_stay_stable_across_messages_and_rotate_on_change() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| {
            script.pages = vec![vec![user_message("msg_a", "a", 1)]];
            script.forms = vec![pending_form(json!([
                { "key": "q0", "title": "COLOR", "type": "string" }
            ]))];
        });
        let hub = hub(&fixture, peer.port);

        let first = hub.view(&fixture.card).await.expect("投影");
        let binding = first.binding_token.clone();
        let token = form_token(&first);

        // 回答过程中消息增长：token 不得失效。
        peer.set(|script| {
            script.pages = vec![vec![
                user_message("msg_a", "a", 1),
                user_message("msg_b", "b", 2),
            ]];
        });
        let grown = hub.view(&fixture.card).await.expect("消息增长后投影");
        assert_eq!(grown.messages.len(), 2);
        assert_eq!(
            grown.binding_token, binding,
            "消息增长不得轮换 binding token"
        );
        assert_eq!(form_token(&grown), token, "消息增长不得轮换 context token");

        // 表单内容变化（新增必答字段）：context token 必须换新。
        peer.set(|script| {
            script.forms = vec![pending_form(json!([
                { "key": "q0", "title": "COLOR", "type": "string" },
                { "key": "q1", "title": "NAME", "type": "string", "required": true }
            ]))];
        });
        let changed = hub.view(&fixture.card).await.expect("表单内容变化后投影");
        assert_eq!(
            changed.binding_token, binding,
            "表单内容变化不影响 binding token"
        );
        assert_ne!(
            form_token(&changed),
            token,
            "表单内容变化必须轮换 context token"
        );

        // 同端口换进程（新代际）：binding token 必须换新。
        peer.set(|script| script.pid = PID + 1);
        write_registration(&fixture.state_file, peer.port, PID + 1);
        let restarted = hub.view(&fixture.card).await.expect("新代际投影");
        assert_ne!(
            restarted.binding_token, binding,
            "代际变化必须轮换 binding token"
        );
    }

    /// 实机回归（2026-11-22）：`synthetic` 类型的 inbox 项是 OpenCode 的模式提醒等
    /// **系统注入**，不是用户待发消息——绝不能出现在手机的「原生待发队列」里。
    ///
    /// 现场：切到 Plan 后，app 的输入框上方出现一条
    /// `<system-reminder> You are in Plan mode … </system-reminder>`，带「打断注入 / 撤回」，
    /// 看起来像用户自己能撤回的消息。真实 inbox 项都带 `type`：`user` 才是待发消息，
    /// `synthetic` / `compaction` / `move` 都是内部工作项。
    #[tokio::test]
    async fn inbox_projection_hides_synthetic_system_reminders() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| {
            script.pages = vec![vec![user_message("msg_a", "hi", 1)]];
            script.forms = vec![];
            script.permissions = vec![];
            script.inbox = vec![
                json!({
                    "id": "msg_mode",
                    "type": "synthetic",
                    "payload": { "text": "<system-reminder> You are in Plan mode. </system-reminder>" },
                    "delivery": "steer"
                }),
                json!({
                    "id": "msg_compact",
                    "type": "compaction",
                    "payload": {},
                    "delivery": "steer"
                }),
                json!({
                    "id": "msg_user",
                    "type": "user",
                    "payload": { "text": "真正的待发消息" },
                    "delivery": "queue"
                }),
            ];
        });
        let hub = hub(&fixture, peer.port);
        let view = hub.view(&fixture.card).await.expect("投影");

        assert_eq!(
            view.inbox.len(),
            1,
            "只允许用户待发项进入：{:?}",
            view.inbox
        );
        assert_eq!(view.inbox[0].id, "msg_user");
        assert_eq!(view.inbox[0].text, "真正的待发消息");
        assert!(
            !view
                .inbox
                .iter()
                .any(|item| item.text.contains("system-reminder")),
            "系统模式提醒不得出现在待发队列"
        );
    }

    /// 实机回归（2026-11-22 用户现场）：inbox 里的 `steer` 项**已经被受理**、正在交给当前
    /// 回合，却在手机上被写成「排队中（agent 空闲后处理）」——与实际相反，用户以为消息没发出去。
    ///
    /// 因此 inbox 项必须携带一个**可区分的状态词**：`queue` = 等 agent 空闲后被消费；
    /// `steer` = 已打断投递、正在交给当前回合。前端据此写不同文案，不得共用一句。
    #[tokio::test]
    async fn inbox_projection_distinguishes_steer_from_queue_state() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| {
            script.pages = vec![vec![user_message("msg_a", "hi", 1)]];
            script.forms = vec![];
            script.permissions = vec![];
            script.inbox = vec![
                json!({
                    "id": "msg_q",
                    "type": "user",
                    "payload": { "text": "排队的那条" },
                    "delivery": "queue"
                }),
                json!({
                    "id": "msg_s",
                    "type": "user",
                    "payload": { "text": "打断的那条" },
                    "delivery": "steer"
                }),
            ];
        });
        let hub = hub(&fixture, peer.port);
        let view = hub.view(&fixture.card).await.expect("投影");
        assert_eq!(view.inbox.len(), 2);
        let by_id = |id: &str| view.inbox.iter().find(|i| i.id == id).cloned();
        let q = by_id("msg_q").expect("queue 项在场");
        let s = by_id("msg_s").expect("steer 项在场");
        assert_eq!(q.delivery, DeliveryKind::Queue);
        assert_eq!(s.delivery, DeliveryKind::Steer);
        // 状态词必须可区分（不是同一句「排队中」）：queue=等待消费，steer=已受理正在交付。
        assert_eq!(
            inbox_state_word(q.delivery),
            "waiting",
            "queue 项应表达「等待被消费」"
        );
        assert_eq!(
            inbox_state_word(s.delivery),
            "steering",
            "steer 项应表达「已受理、正在交付当前回合」，不能与 queue 同词"
        );
    }

    /// pending/inbox 投影：无 metadata.tool 的表单仍可显示；idle 不等于表单已答。
    #[tokio::test]
    async fn pending_and_inbox_projection_never_treats_idle_as_answered() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| {
            script.pages = vec![vec![
                user_message("msg_a", "提问", 1),
                json!({ "id": "msg_idle", "type": "idle", "time": { "created": 2 }, "outcome": "succeeded" }),
            ]];
            // 任务 0 的原生 create 表单没有 metadata.tool。
            script.forms = vec![pending_form(json!([{
                "key": "q0",
                "title": "COLOR",
                "type": "string",
                "options": [{ "value": "red", "label": "Red" }],
                "custom": true,
            }]))];
            script.permissions = vec![json!({
                "id": "per_fixture",
                "sessionID": SESSION_ID,
                "action": "read",
                "resources": [".env"],
                "save": ["*"],
                "source": { "type": "tool", "messageID": "msg_a", "id": "call_1" },
            })];
            script.inbox = vec![
                json!({ "id": "msg_steer", "type": "user", "payload": { "text": "打断" }, "delivery": "steer" }),
                json!({ "id": "msg_queue", "type": "user", "payload": { "text": "排队" }, "delivery": "queue" }),
            ];
        });
        let hub = hub(&fixture, peer.port);

        let view = hub.view(&fixture.card).await.expect("投影");
        assert_eq!(view.runtime_state, "idle:succeeded");

        let form = view
            .pending
            .iter()
            .find_map(|item| match item {
                PendingView::Form {
                    id, state, fields, ..
                } => Some((id, state, fields)),
                _ => None,
            })
            .expect("表单分支必须存在");
        assert_eq!(form.0, "frm_fixture");
        assert_eq!(
            form.1, "unknown",
            "列表读不携带状态：既不是 pending 也不是 answered，idle 记录更不能把它变成已答"
        );
        assert_eq!(form.2.len(), 1);

        let permission = view
            .pending
            .iter()
            .find_map(|item| match item {
                PendingView::Permission {
                    id,
                    title,
                    decisions,
                    ..
                } => Some((id, title, decisions)),
                _ => None,
            })
            .expect("审批分支必须存在");
        assert_eq!(permission.0, "per_fixture");
        assert!(
            permission.1.contains("read"),
            "标题须可辨识：{}",
            permission.1
        );
        // 等值断言（不是子集）：顺序或数量上多出/少掉任何一个词都会红。
        assert_eq!(
            permission.2.as_slice(),
            ["once", "reject"],
            "T7 未完成前决定词集合恰好按序是 once + reject（always 关闭）"
        );

        let deliveries: Vec<(&str, &str)> = view
            .inbox
            .iter()
            .map(|item| (item.id.as_str(), item.text.as_str()))
            .collect();
        assert_eq!(
            deliveries,
            vec![("msg_steer", "打断"), ("msg_queue", "排队")]
        );
        assert!(view.inbox.iter().all(|item| {
            matches!(
                item.delivery,
                crate::services::opencode_native::types::DeliveryKind::Queue
                    | crate::services::opencode_native::types::DeliveryKind::Steer
            )
        }));
    }

    /// 无订阅且详情关闭时释放上游；shutdown 停止上游并关闭订阅频道。
    #[tokio::test]
    async fn no_subscribers_release_upstream_and_shutdown_stops_it() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        let hub = hub(&fixture, peer.port);

        let receiver = hub.watch(SESSION_ID);
        hub.view(&fixture.card).await.expect("投影");
        wait_for(|| peer.event_conns() >= 1, "事件流建连").await;
        drop(receiver);
        wait_for(|| peer.event_closed() >= 1, "无订阅后释放上游").await;
        assert_eq!(peer.event_conns(), 1, "释放后不得自动重连");

        let mut receiver = hub.watch(SESSION_ID);
        hub.view(&fixture.card).await.expect("再次投影");
        wait_for(|| peer.event_conns() >= 2, "重新订阅后重建上游").await;
        let _ = receiver.borrow_and_update();

        hub.shutdown();
        wait_for(|| peer.event_closed() >= 2, "shutdown 停止上游").await;
        tokio::time::timeout(WAIT, receiver.changed())
            .await
            .expect("shutdown 必须关闭订阅频道")
            .expect_err("shutdown 后订阅频道应关闭");

        let before = peer.total();
        let err = hub
            .view(&fixture.card)
            .await
            .expect_err("shutdown 后不再服务");
        assert_eq!(err.code, codes::OC_TRANSPORT_FAILED);
        assert_eq!(peer.total(), before, "shutdown 后不得再发任何请求");
    }

    /// R2 / F2：停远程用可恢复的 pause——旧 watch 立即关闭，重新开启后
    /// view/watch 重新发现并恢复；永久 shutdown 语义由上一个用例继续锁定。
    #[tokio::test]
    async fn native_remote_stop_start_restores_view_and_watch() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        let hub = hub(&fixture, peer.port);

        let first = hub.view(&fixture.card).await.expect("首次投影");
        assert!(first.revision >= 1);
        let mut old_watch = hub.watch(SESSION_ID);

        // 生产 stop_server_with 在停远程时调用它（不是永久 shutdown）。
        hub.pause();
        let closed = tokio::time::timeout(WAIT, old_watch.changed())
            .await
            .expect("pause 必须在时限内关闭旧 watch");
        assert!(
            closed.is_err(),
            "pause 后旧订阅必须观察到频道关闭（发送端被丢弃）"
        );

        // 重启后的第一个 view 必须重新发现、重建投影，而不是吃 stopped。
        let reopened = hub
            .view(&fixture.card)
            .await
            .expect("pause 后必须恢复 view");
        assert_eq!(reopened.revision, 1, "新监听从新的修订序列开始");
        let mut fresh_watch = hub.watch(SESSION_ID);
        peer.set(|script| {
            script.pages = vec![vec![user_message("msg_rev", "真实变更", 1)]];
        });
        let third = hub.view(&fixture.card).await.expect("新监听第二次投影");
        tokio::time::timeout(WAIT, fresh_watch.changed())
            .await
            .expect("新 watch 必须在时限内收到修订")
            .expect("新 watch 频道不得关闭");
        assert_eq!(*fresh_watch.borrow(), third.revision);
        assert_eq!(third.revision, 2);
    }

    /// R2 / F2：pause 不碰动作账本与路由归属——重启前后动作仍可读、verify 仍可用、
    /// 归属保留，重新打开视图仍报 owned。
    #[tokio::test]
    async fn native_hot_restart_preserves_action_recovery() {
        use crate::services::opencode_native::{
            ActionState, NativeCommand, NativeOperation, ReserveOutcome, SendPayload,
        };

        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        let hub = hub(&fixture, peer.port);
        #[cfg(windows)]
        hub.bind_test_listener_and_outbox().await;

        let (first, claim) = hub
            .view_and_claim(&fixture.card, true)
            .await
            .expect("首次投影并认领");
        assert!(claim.owned, "首次投影必须认领原生路由");
        let target = hub
            .dispatch_snapshot(&fixture.card)
            .await
            .expect("派发快照")
            .target;
        let command = NativeCommand {
            action_id: "act_restart".to_string(),
            session_id: SESSION_ID.to_string(),
            binding_token: first.binding_token.clone(),
            operation: NativeOperation::Send(SendPayload {
                text: "热重启保留".to_string(),
                attachment_paths: Vec::new(),
                delivery: DeliveryKind::Queue,
                client_message_id: "msg_act_restart".to_string(),
            }),
        };
        assert!(matches!(
            hub.action_store()
                .reserve("dev-1", &target, &command)
                .expect("登记动作"),
            ReserveOutcome::New
        ));
        assert!(
            hub.action_store().claim("act_restart").expect("取得写出权"),
            "派发前必须能 claim"
        );

        hub.pause();

        let kept = hub
            .action_store()
            .read("dev-1", "act_restart")
            .expect("pause 后动作账本仍可读");
        assert_eq!(kept.action_id, "act_restart");
        assert!(
            hub.action_store()
                .owns_session(SESSION_ID)
                .expect("路由归属可读"),
            "pause 不得重置路由归属"
        );
        let verified = hub
            .verify("dev-1", "act_restart")
            .await
            .expect("pause 后只读核对仍可用");
        assert!(
            matches!(
                verified.state,
                ActionState::Dispatching | ActionState::Unconfirmed
            ),
            "核对只能如实收敛在飞行，实际 {:?}",
            verified.state
        );

        #[cfg(windows)]
        hub.bind_test_listener_and_outbox().await;
        let (reopened, claim) = hub
            .view_and_claim(&fixture.card, true)
            .await
            .expect("重启后投影");
        assert!(claim.owned, "既有归属必须在重启后保留");
        assert_eq!(reopened.revision, 1);
        assert_eq!(
            hub.action_store()
                .read("dev-1", "act_restart")
                .expect("重启后动作仍可读")
                .state,
            verified.state,
            "重启不得改写账本状态"
        );
    }

    /// R2 / F2：旧监听的在途 view 跨过 pause 后不得发布到新监听。用一次阻塞的
    /// inbox 读制造确定性交错：旧 view 已读完消息、只差 commit；重启后的新 view
    /// 先发布，旧结果放行时必须被代际检查拒绝，且不影响新修订序列/视图内容。
    #[tokio::test]
    async fn old_listener_work_cannot_publish_after_restart() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| {
            script.pages = vec![vec![user_message("msg_old", "旧监听", 1)]];
        });
        let hold = Arc::new(Hold::new());
        peer.set(|script| script.hold_inbox = Some(hold.clone()));
        let hub = Arc::new(hub(&fixture, peer.port));
        let session = fixture.card.clone();

        let old_hub = Arc::clone(&hub);
        let old_session = session.clone();
        let old = tokio::spawn(async move { old_hub.view(&old_session).await });
        tokio::time::timeout(WAIT, hold.started.notified())
            .await
            .expect("旧 view 必须阻塞在最后一次读（inbox）");

        hub.pause();
        peer.set(|script| {
            script.pages = vec![vec![user_message("msg_new", "新监听", 2)]];
        });
        let fresh = hub.view(&session).await.expect("重启后的新投影");
        assert_eq!(fresh.revision, 1);
        assert_eq!(fresh.messages.len(), 1);
        assert!(
            fresh.messages[0].content.contains("新监听"),
            "新监听必须读到新内容"
        );

        hold.release.notify_one();
        let stale = tokio::time::timeout(WAIT, old)
            .await
            .expect("旧 view 必须在放行后收尾")
            .expect("旧 view 任务不得 panic");
        assert!(stale.is_err(), "旧监听的在途 view 不得在新监听上发布");

        let after = hub.view(&session).await.expect("新监听仍可投影");
        assert_eq!(
            after.revision, 1,
            "内容未变且旧 view 被拒绝：修订号必须保持不变"
        );
        assert!(
            after.messages.iter().all(|m| !m.content.contains("旧监听")),
            "旧快照不得污染新视图"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn first_claim_rejects_source_replaced_after_final_identity_check() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer_a = Peer::start(Script::new(&project)).await;
        let peer_b = Peer::start(Script::new(&project)).await;
        peer_b.set(|script| script.pid = PID + 1);
        write_registration(&fixture.state_file, peer_a.port, PID);
        let hub = Arc::new(
            NativeHub::with_sources(
                DeviceStore::memory(),
                DiscoveryInput {
                    state_file: fixture.state_file.clone(),
                    home: fixture.home.clone(),
                },
                process_fact(),
                Some(Arc::new(|_| false)),
                None,
            )
            .with_test_ownership_evidence(),
        );
        #[cfg(windows)]
        hub.bind_test_listener_and_outbox().await;
        assert!(hub
            .inner
            .store
            .with(
                |conn| crate::database::dao::opencode_actions::route_conn(conn, SESSION_ID)
                    .unwrap()
            )
            .is_none());
        let hold = Arc::new(Hold::new());
        *hub.inner.before_claim_test_hold.lock().unwrap() = Some(hold.clone());
        let view_hub = hub.clone();
        let card = fixture.card.clone();
        let view_task = tokio::spawn(async move { view_hub.view_and_claim(&card, true).await });
        tokio::time::timeout(WAIT, hold.started.notified())
            .await
            .expect("A 完成最终身份核验");
        write_registration(&fixture.state_file, peer_b.port, PID + 1);
        let b_hub = hub.clone();
        let b_task = tokio::task::spawn_blocking(move || {
            tokio::runtime::Handle::current().block_on(b_hub.inner.source_for_session(SESSION_ID))
        });
        let source_b = tokio::time::timeout(WAIT, b_task)
            .await
            .expect("B 必须完成安装")
            .expect("B 线程不得 panic")
            .expect("安装 B");
        assert_eq!(source_b.descriptor.runtime.pid, PID + 1);
        hold.release.notify_one();
        let result = tokio::time::timeout(WAIT, view_task)
            .await
            .expect("A 必须结束")
            .unwrap();
        let route = hub.inner.store.with(|conn| {
            crate::database::dao::opencode_actions::route_conn(conn, SESSION_ID).unwrap()
        });
        let published_a = hub
            .inner
            .state_lock()
            .sessions
            .get(SESSION_ID)
            .and_then(|entry| entry.snapshot.as_ref())
            .is_some_and(|snapshot| snapshot.target.runtime.pid == PID);
        assert!(result.is_err(), "B 安装后 A 不得返回 token");
        assert!(route.is_none(), "B 安装后 A 不得首次认领路由");
        assert!(!published_a, "B 安装后不得发布 A 快照");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn source_install_cannot_interleave_first_claim_and_publication() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer_a = Peer::start(Script::new(&project)).await;
        let peer_b = Peer::start(Script::new(&project)).await;
        peer_b.set(|script| script.pid = PID + 1);
        write_registration(&fixture.state_file, peer_b.port, PID + 1);
        let preparation_hub = NativeHub::with_sources(
            DeviceStore::memory(),
            DiscoveryInput {
                state_file: fixture.state_file.clone(),
                home: fixture.home.clone(),
            },
            process_fact(),
            Some(Arc::new(|_| false)),
            None,
        );
        let source_b = preparation_hub
            .inner
            .source_for_session(SESSION_ID)
            .await
            .expect("准备 B source");
        assert_eq!(source_b.descriptor.runtime.pid, PID + 1);
        write_registration(&fixture.state_file, peer_a.port, PID);
        let hub = Arc::new(
            NativeHub::with_sources(
                DeviceStore::memory(),
                DiscoveryInput {
                    state_file: fixture.state_file.clone(),
                    home: fixture.home.clone(),
                },
                process_fact(),
                Some(Arc::new(|_| false)),
                None,
            )
            .with_test_ownership_evidence(),
        );
        #[cfg(windows)]
        hub.bind_test_listener_and_outbox().await;
        let hold = Arc::new(ThreadHold::new());
        *hub.inner.after_claim_test_hold.lock().unwrap() = Some(hold.clone());
        let view_hub = hub.clone();
        let card = fixture.card.clone();
        let view_task = tokio::spawn(async move { view_hub.view_and_claim(&card, true).await });
        tokio::time::timeout(WAIT, hold.started.notified())
            .await
            .expect("A 首次认领后必须到达发布前");
        let attempted = Arc::new(Notify::new());
        let b_attempted = attempted.clone();
        let b_hub = hub.clone();
        let epoch = hub.inner.epoch();
        let mut b_task = tokio::task::spawn_blocking(move || {
            b_attempted.notify_one();
            b_hub.inner.install(source_b, epoch)
        });
        if tokio::time::timeout(WAIT, attempted.notified())
            .await
            .is_err()
        {
            hold.release();
            panic!("B 线程未到达安装入口");
        }
        // 200ms 只用于反证 B 已提前完成安装，不作为事件顺序的证据。
        let early_result = tokio::time::timeout(Duration::from_millis(200), &mut b_task).await;
        hold.release();
        let installed_before_publish = match early_result {
            Ok(result) => {
                result.expect("B 线程不得 panic").expect("B 安装成功");
                true
            }
            Err(_) => false,
        };
        let view_result = tokio::time::timeout(WAIT, view_task)
            .await
            .expect("A 必须结束")
            .unwrap();
        if !installed_before_publish {
            tokio::time::timeout(WAIT, b_task)
                .await
                .expect("发布后 B 必须结束")
                .unwrap()
                .expect("B 安装成功");
        }
        assert!(!installed_before_publish, "B 不得在 A 认领和发布之间安装");
        let (view, claim) = view_result.expect("A 先进入边界应成功发布");
        assert!(claim.owned);
        assert_eq!(view.service_pid, Some(PID));
    }

    // 服务换代不调用 pause：监听 epoch 与数据库路由都保持不变。
    async fn service_generation_publication_race(claim: bool, wait_on_route: bool) {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let old_peer = Peer::start(Script::new(&project)).await;
        old_peer.set(|s| s.pages = vec![vec![user_message("msg_a", "服务 A", 1)]]);
        let new_peer = Peer::start(Script::new(&project)).await;
        new_peer.set(|s| {
            s.pid = PID + 1;
            s.pages = vec![vec![user_message("msg_b", "服务 B", 2)]];
        });
        let hub = Arc::new(hub(&fixture, old_peer.port));
        #[cfg(windows)]
        hub.bind_test_listener_and_outbox().await;
        if claim {
            hub.view_and_claim(&fixture.card, true)
                .await
                .expect("建立既有 A 路由");
        }
        let route_before = hub.inner.store.with(|conn| {
            crate::database::dao::opencode_actions::route_conn(conn, SESSION_ID).unwrap()
        });
        let hold = Arc::new(Hold::new());
        old_peer.set(|s| s.hold_inbox = Some(hold.clone()));
        let lock = hub.legacy_lock(SESSION_ID);
        let permit = if wait_on_route {
            Some(lock.clone().read_owned().await)
        } else {
            None
        };
        let old_hub = hub.clone();
        let session = fixture.card.clone();
        let old = tokio::spawn(async move {
            if claim {
                old_hub
                    .view_and_claim(&session, true)
                    .await
                    .map(|(view, _)| view)
            } else {
                old_hub.view(&session).await
            }
        });
        tokio::time::timeout(WAIT, hold.started.notified())
            .await
            .expect("A 必须到达最后一次读取");
        if wait_on_route {
            hold.release.notify_one();
            tokio::time::timeout(WAIT, async {
                while lock.clone().try_read_owned().is_ok() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("A 必须排队等待路由写锁");
        }
        write_registration(&fixture.state_file, new_peer.port, PID + 1);
        let fresh = hub.view(&fixture.card).await.expect("B 发布视图");
        assert_eq!(fresh.service_pid, Some(PID + 1));
        assert!(fresh.messages[0].content.contains("服务 B"));
        if wait_on_route {
            drop(permit);
        } else {
            hold.release.notify_one();
        }
        let result = tokio::time::timeout(WAIT, old)
            .await
            .expect("A 必须结束")
            .unwrap();
        let route_after = hub.inner.store.with(|conn| {
            crate::database::dao::opencode_actions::route_conn(conn, SESSION_ID).unwrap()
        });
        assert_eq!(route_before, route_after, "路由必须保持不变");
        let state = hub.inner.state_lock();
        let entry = state.sessions.get(SESSION_ID).unwrap();
        let published = entry.snapshot.as_ref().expect("B 快照必须保留");
        assert_eq!(
            published.binding_token, fresh.binding_token,
            "A 不得覆盖 B 的 token"
        );
        assert!(
            published.messages[0].content.contains("服务 B"),
            "A 不得覆盖 B 的视图"
        );
        assert!(result.is_err(), "旧服务投影不得成功返回旧 token");
    }

    #[tokio::test]
    async fn old_service_view_cannot_overwrite_new_service_publication() {
        service_generation_publication_race(false, false).await;
    }

    #[tokio::test]
    async fn old_service_claim_cannot_overwrite_new_service_publication() {
        service_generation_publication_race(true, false).await;
    }

    #[tokio::test]
    async fn service_change_while_waiting_for_route_lock_rejects_old_claim() {
        service_generation_publication_race(true, true).await;
    }

    #[tokio::test]
    async fn registration_change_while_waiting_for_route_lock_rejects_unobserved_generation() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let old_peer = Peer::start(Script::new(&project)).await;
        old_peer.set(|s| s.pages = vec![vec![user_message("msg_initial", "初始视图", 1)]]);
        let new_peer = Peer::start(Script::new(&project)).await;
        new_peer.set(|s| s.pid = PID + 1);
        write_registration(&fixture.state_file, old_peer.port, PID);
        let hub = Arc::new(
            NativeHub::with_sources(
                DeviceStore::memory(),
                DiscoveryInput {
                    state_file: fixture.state_file.clone(),
                    home: fixture.home.clone(),
                },
                process_fact(),
                Some(Arc::new(|_| false)),
                None,
            )
            .with_test_ownership_evidence(),
        );
        #[cfg(windows)]
        hub.bind_test_listener_and_outbox().await;
        let (initial, _) = hub
            .view_and_claim(&fixture.card, true)
            .await
            .expect("建立 A 的视图与既有路由");
        let route_before = hub.inner.store.with(|conn| {
            crate::database::dao::opencode_actions::route_conn(conn, SESSION_ID).unwrap()
        });
        old_peer.set(|s| s.pages = vec![vec![user_message("msg_late", "迟到的 A", 2)]]);

        let lock = hub.legacy_lock(SESSION_ID);
        let permit = lock.clone().read_owned().await;
        let old_hub = hub.clone();
        let session = fixture.card.clone();
        let old = tokio::spawn(async move { old_hub.view_and_claim(&session, true).await });
        tokio::time::timeout(WAIT, async {
            while lock.clone().try_read_owned().is_ok() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("A 必须完成投影与身份核验并排队等待路由写锁");

        write_registration(&fixture.state_file, new_peer.port, PID + 1);
        {
            let state = hub.inner.state_lock();
            assert_eq!(state.source.as_ref().unwrap().descriptor.runtime.pid, PID);
        }
        assert_eq!(new_peer.total(), 0, "换登记后不调用 B，也不刷新缓存");
        drop(permit);
        let result = tokio::time::timeout(WAIT, old)
            .await
            .expect("旧请求必须结束")
            .expect("旧请求任务不得 panic");
        let route_after = hub.inner.store.with(|conn| {
            crate::database::dao::opencode_actions::route_conn(conn, SESSION_ID).unwrap()
        });
        assert_eq!(route_before, route_after, "旧请求不得修改既有路由");
        if let Ok((view, _)) = &result {
            assert_eq!(
                view.binding_token, initial.binding_token,
                "成功返回的是 A 的 token"
            );
        }
        assert!(result.is_err(), "登记已换代，旧 A token 不得返回");
        let state = hub.inner.state_lock();
        let entry = state.sessions.get(SESSION_ID).unwrap();
        assert_eq!(entry.revision, initial.revision, "旧投影不得发布新修订");
        assert_eq!(entry.snapshot.as_ref().unwrap().messages, initial.messages);
    }

    // 同一 RuntimeKey 的连接失效后重新发现：旧读取不能借用新 client 的身份发布。
    async fn replace_same_runtime_client(hub: &NativeHub, old: &Arc<Source>) -> Arc<Source> {
        old.client.invalidate();
        let new = hub
            .inner
            .source_for_session(SESSION_ID)
            .await
            .expect("重新发现 client B");
        assert_eq!(new.descriptor.runtime, old.descriptor.runtime);
        assert!(!Arc::ptr_eq(&new.client, &old.client));
        new
    }

    #[tokio::test]
    async fn same_runtime_replaced_client_cannot_commit_old_snapshot() {
        let fixture = fixture();
        let peer = Peer::start(Script::new(&fixture.project.canonicalize().unwrap())).await;
        peer.set(|s| s.pages = vec![vec![user_message("old", "旧投影", 1)]]);
        let hub = hub(&fixture, peer.port);
        let epoch = hub.inner.epoch();
        let old_snapshot = hub.inner.refresh(&fixture.card).await.expect("读取 A 投影");
        let old = hub.inner.state_lock().source.as_ref().unwrap().clone();
        replace_same_runtime_client(&hub, &old).await;
        peer.set(|s| s.pages = vec![vec![user_message("new", "新投影", 2)]]);
        let fresh = hub.view(&fixture.card).await.expect("B 发布");
        let mut receiver = hub.watch(SESSION_ID);
        receiver.borrow_and_update();
        let result = hub.inner.commit(old_snapshot, epoch, false, false);
        let state = hub.inner.state_lock();
        let entry = &state.sessions[SESSION_ID];
        assert!(result.is_err(), "替换 client 后不得提交 A 投影");
        assert_eq!(entry.revision, fresh.revision);
        assert!(entry.snapshot.as_ref().unwrap().messages[0]
            .content
            .contains("新投影"));
        assert!(!receiver.has_changed().unwrap());
    }

    #[tokio::test]
    async fn same_runtime_replaced_client_cannot_claim_or_publish_old_snapshot() {
        let fixture = fixture();
        let peer = Peer::start(Script::new(&fixture.project.canonicalize().unwrap())).await;
        peer.set(|s| s.pages = vec![vec![user_message("old", "旧投影", 1)]]);
        let hub = Arc::new(hub(&fixture, peer.port).with_test_ownership_evidence());
        #[cfg(windows)]
        hub.bind_test_listener_and_outbox().await;
        let hold = Arc::new(Hold::new());
        *hub.inner.before_claim_test_hold.lock().unwrap() = Some(hold.clone());
        let task_hub = hub.clone();
        let card = fixture.card.clone();
        let task = tokio::spawn(async move { task_hub.view_and_claim(&card, true).await });
        tokio::time::timeout(WAIT, hold.started.notified())
            .await
            .expect("A 完成读取和身份核验");
        let old = hub.inner.state_lock().source.as_ref().unwrap().clone();
        replace_same_runtime_client(&hub, &old).await;
        peer.set(|s| s.pages = vec![vec![user_message("new", "新投影", 2)]]);
        let fresh = hub.view(&fixture.card).await.expect("B 发布");
        let mut receiver = hub.watch(SESSION_ID);
        receiver.borrow_and_update();
        hold.release.notify_one();
        let result = tokio::time::timeout(WAIT, task)
            .await
            .expect("A 收尾")
            .unwrap();
        let route = hub.inner.store.with(|conn| {
            crate::database::dao::opencode_actions::route_conn(conn, SESSION_ID).unwrap()
        });
        let state = hub.inner.state_lock();
        let entry = &state.sessions[SESSION_ID];
        assert!(result.is_err(), "替换 client 后 A 不得认领或返回旧视图");
        assert!(route.is_none(), "A 不得认领路由");
        assert_eq!(entry.revision, fresh.revision);
        assert!(entry.snapshot.as_ref().unwrap().messages[0]
            .content
            .contains("新投影"));
        assert!(!receiver.has_changed().unwrap());
    }

    #[tokio::test]
    async fn same_runtime_replaced_client_cannot_publish_old_watched_rebuild() {
        let fixture = fixture();
        let peer = Peer::start(Script::new(&fixture.project.canonicalize().unwrap())).await;
        peer.set(|s| s.pages = vec![vec![user_message("initial", "初始", 1)]]);
        let hub = hub(&fixture, peer.port);
        hub.view(&fixture.card).await.expect("初始投影");
        let mut receiver = hub.watch(SESSION_ID);
        wait_for(|| peer.event_conns() > 0, "上游建连").await;
        peer.set(|s| s.pages = vec![vec![user_message("old", "旧投影", 2)]]);
        let hold = Arc::new(Hold::new());
        peer.set(|s| s.hold_inbox = Some(hold.clone()));
        let inner = hub.inner.clone();
        let epoch = inner.epoch();
        let task = tokio::spawn(async move { inner.rebuild_watched(epoch).await });
        tokio::time::timeout(WAIT, hold.started.notified())
            .await
            .expect("A 已读取消息并等待最后响应");
        let old = hub.inner.state_lock().source.as_ref().unwrap().clone();
        replace_same_runtime_client(&hub, &old).await;
        peer.set(|s| s.pages = vec![vec![user_message("new", "新投影", 3)]]);
        let fresh = hub.view(&fixture.card).await.expect("B 发布");
        receiver.borrow_and_update();
        hold.release.notify_one();
        tokio::time::timeout(WAIT, task)
            .await
            .expect("旧重建收尾")
            .unwrap();
        let state = hub.inner.state_lock();
        let entry = &state.sessions[SESSION_ID];
        assert_eq!(entry.revision, fresh.revision, "旧重建不得推进修订");
        assert!(entry.snapshot.as_ref().unwrap().messages[0]
            .content
            .contains("新投影"));
        assert!(!receiver.has_changed().unwrap());
    }

    async fn assert_pump_rejects_stale_process_fact(fact_after_pin: i64) {
        let fixture = fixture();
        let peer = Peer::start(Script::new(&fixture.project.canonicalize().unwrap())).await;
        write_registration(&fixture.state_file, peer.port, PID);
        let fact = Arc::new(std::sync::atomic::AtomicI64::new(STARTED_AT_MS));
        let supplied_fact = fact.clone();
        let hub = NativeHub::with_sources(
            DeviceStore::memory(),
            DiscoveryInput {
                state_file: fixture.state_file.clone(),
                home: fixture.home.clone(),
            },
            Arc::new(move |pid| {
                if pid != PID {
                    return None;
                }
                match supplied_fact.load(Ordering::SeqCst) {
                    0 => None,
                    started => Some(started),
                }
            }),
            Some(Arc::new(|_| false)),
            None,
        );
        hub.view(&fixture.card).await.expect("建立初始投影");
        let mut watch = hub.watch(SESSION_ID);
        wait_for(|| peer.event_conns() > 0, "pump 建立回环事件连接").await;
        let (cancel, client, revision) = {
            let state = hub.inner.state_lock();
            (
                state.pump.as_ref().unwrap().cancel.clone(),
                state.source.as_ref().unwrap().client.clone(),
                state.sessions[SESSION_ID].revision,
            )
        };
        watch.borrow_and_update();
        let log_start = peer.log().len();
        fact.store(fact_after_pin, Ordering::SeqCst);
        hub.inner
            .rebuild_watched_for_pump(hub.inner.epoch(), Some((&cancel, &client)))
            .await;
        let business_reads: Vec<_> = peer
            .log()
            .into_iter()
            .skip(log_start)
            .filter(|request| {
                request
                    .path()
                    .starts_with(&format!("/api/session/{SESSION_ID}"))
            })
            .collect();
        let actual_revision = hub.inner.state_lock().sessions[SESSION_ID].revision;
        assert_eq!(
            (
                business_reads.len(),
                actual_revision,
                watch.has_changed().unwrap()
            ),
            (0, revision, false),
            "进程事实失效后不得读取会话或发布旧绑定；请求: {business_reads:?}"
        );
    }

    #[tokio::test]
    async fn pump_does_not_read_or_publish_when_pid_is_reused() {
        assert_pump_rejects_stale_process_fact(STARTED_AT_MS + 1).await;
    }

    #[tokio::test]
    async fn pump_does_not_read_or_publish_when_process_fact_is_unavailable() {
        assert_pump_rejects_stale_process_fact(0).await;
    }

    #[tokio::test]
    async fn pump_does_not_publish_read_only_when_discovery_reports_generation_mismatch() {
        let fixture = fixture();
        let peer = Peer::start(Script::new(&fixture.project.canonicalize().unwrap())).await;
        write_registration(&fixture.state_file, peer.port, PID);
        let hub = NativeHub::with_sources(
            DeviceStore::memory(),
            DiscoveryInput {
                state_file: fixture.state_file.clone(),
                home: fixture.home.clone(),
            },
            process_fact(),
            Some(Arc::new(|_| false)),
            None,
        );
        hub.view(&fixture.card).await.expect("建立初始投影");
        let mut watch = hub.watch(SESSION_ID);
        wait_for(|| peer.event_conns() > 0, "pump 建立回环事件连接").await;
        let (cancel, client, target, revision) = {
            let state = hub.inner.state_lock();
            let entry = &state.sessions[SESSION_ID];
            (
                state.pump.as_ref().unwrap().cancel.clone(),
                state.source.as_ref().unwrap().client.clone(),
                entry.selected_target.as_ref().unwrap().clone(),
                entry.revision,
            )
        };
        let registration = std::fs::read_to_string(&fixture.state_file)
            .unwrap()
            .replace(SERVICE_ID, "another-service-generation");
        std::fs::write(&fixture.state_file, registration).unwrap();
        let error = hub
            .inner
            .verify_service_identity(&target)
            .await
            .expect_err("发现不同代际");
        assert_eq!(error.code, codes::OC_GENERATION_MISMATCH);
        peer.set(|script| script.pages = vec![vec![user_message("stale", "旧绑定内容", 2)]]);
        watch.borrow_and_update();
        hub.inner
            .rebuild_watched_for_pump(hub.inner.epoch(), Some((&cancel, &client)))
            .await;
        let actual_revision = hub.inner.state_lock().sessions[SESSION_ID].revision;
        assert_eq!(
            (actual_revision, watch.has_changed().unwrap()),
            (revision, false),
            "发现代际不符时不得以只读状态发布旧绑定"
        );
    }

    #[tokio::test]
    async fn replaced_pump_stops_multi_session_rebuild_before_reading_or_publishing() {
        const SECOND: &str = "ses_fixture_0002";
        let fixture = fixture();
        let peer = Peer::start(Script::new(&fixture.project.canonicalize().unwrap())).await;
        let hub = hub(&fixture, peer.port);
        hub.view(&fixture.card).await.expect("建立首个会话");
        let mut second_card = fixture.card.clone();
        second_card.id = SECOND.to_string();
        peer.set(|script| script.session_id = SECOND.to_string());
        hub.view(&second_card).await.expect("建立第二个会话");
        let mut first_watch = hub.watch(SESSION_ID);
        let mut second_watch = hub.watch(SECOND);
        wait_for(|| peer.event_conns() > 0, "旧 pump 上游建连").await;

        // 与重建使用相同的稳定遍历顺序，避免依赖 HashMap 的随机顺序。
        let (first, later, old_source, old_pump) = {
            let state = hub.inner.state_lock();
            let ids: Vec<_> = state
                .sessions
                .values()
                .filter(|entry| entry.tx.receiver_count() > 0)
                .map(|entry| entry.selected_session.as_ref().unwrap().id.clone())
                .collect();
            assert_eq!(ids.len(), 2);
            (
                ids[0].clone(),
                ids[1].clone(),
                state.source.as_ref().unwrap().clone(),
                state.pump.as_ref().unwrap().cancel.clone(),
            )
        };
        let hold = Arc::new(Hold::new());
        peer.set(|script| {
            script.session_id = first.clone();
            script.hold_inbox = Some(hold.clone());
        });
        peer.push_event();
        tokio::time::timeout(WAIT, hold.started.notified())
            .await
            .expect("旧 pump 等待首个会话");
        let new_source = replace_same_runtime_client(&hub, &old_source).await;
        hub.inner.ensure_pump();
        {
            let state = hub.inner.state_lock();
            let new_pump = state.pump.as_ref().expect("新 pump 已登记");
            assert!(!Arc::ptr_eq(&new_pump.cancel, &old_pump));
            assert!(Arc::ptr_eq(
                &state.source.as_ref().unwrap().client,
                &new_source.client
            ));
        }
        wait_for(|| peer.event_conns() >= 2, "新 pump 上游建连").await;
        let revisions = (
            *first_watch.borrow_and_update(),
            *second_watch.borrow_and_update(),
        );
        peer.set(|script| script.session_id = later.clone());
        let log_start = peer.log().len();
        hold.release.notify_one();
        wait_for(|| peer.event_closed() >= 1, "旧 pump 完成重建并关闭上游").await;
        let later_prefix = format!("/api/session/{later}");
        let later_reads: Vec<_> = peer
            .log()
            .into_iter()
            .skip(log_start)
            .filter(|request| request.path().starts_with(&later_prefix))
            .collect();
        let state = hub.inner.state_lock();
        let actual_revisions = (
            state.sessions[SESSION_ID].revision,
            state.sessions[SECOND].revision,
        );
        assert_eq!(
            (
                later_reads.len(),
                actual_revisions,
                first_watch.has_changed().unwrap(),
                second_watch.has_changed().unwrap()
            ),
            (0, revisions, false, false),
            "旧 pump 不得读取后续会话或发布修订；后续请求: {later_reads:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn retired_pump_cannot_rediscover_after_route_read_and_pause() {
        let fixture = fixture();
        let peer = Peer::start(Script::new(&fixture.project.canonicalize().unwrap())).await;
        let endpoint = format!("http://127.0.0.1:{}", peer.port);
        let scans = Arc::new(AtomicUsize::new(0));
        let scan_count = scans.clone();
        let hub = NativeHub::with_sources(
            DeviceStore::memory(),
            DiscoveryInput {
                state_file: fixture.state_file.clone(),
                home: fixture.home.clone(),
            },
            process_fact(),
            Some(Arc::new(|_| false)),
            Some(ExplicitEvidenceSources {
                scan: Arc::new(move |_| {
                    scan_count.fetch_add(1, Ordering::SeqCst);
                    vec![(
                        12345,
                        vec![
                            "opencode".into(),
                            "--server".into(),
                            endpoint.clone(),
                            "--session".into(),
                            SESSION_ID.into(),
                        ],
                    )]
                }),
                env: Arc::new(|_, _| Some(PASSWORD.into())),
                info: Arc::new(|url, _| {
                    Ok(json!({"pid": PID, "version": "2.0.22", "urls": [url.as_str()]}))
                }),
            }),
        );
        hub.view(&fixture.card).await.expect("建立显式服务快照");
        let mut watch = hub.watch(SESSION_ID);
        wait_for(|| peer.event_conns() > 0, "旧 pump 建连").await;
        let (old_source, old_pump) = {
            let state = hub.inner.state_lock();
            (
                state.source.as_ref().unwrap().clone(),
                state.pump.as_ref().unwrap().cancel.clone(),
            )
        };
        let hold = Arc::new(Hold::new());
        *hub.inner.pump_after_route_test_hold.lock().unwrap() = Some(hold.clone());
        peer.push_event();
        tokio::time::timeout(WAIT, hold.started.notified())
            .await
            .expect("旧 pump 必须通过身份检查并完成路由读取");

        let replacement = replace_same_runtime_client(&hub, &old_source).await;
        assert_eq!(
            replacement.descriptor.runtime,
            old_source.descriptor.runtime
        );
        assert!(*old_pump.borrow(), "替换 source 必须取消旧 pump");
        assert!(
            hub.inner.state_lock().pump.is_none(),
            "替换 source 必须摘除旧 pump"
        );
        let epoch = hub.inner.epoch();
        hub.pause();
        assert_eq!(
            hub.inner.epoch(),
            epoch + 1,
            "pause 必须在释放旧 pump 前完成"
        );
        {
            let state = hub.inner.state_lock();
            assert!(state.source.is_none() && state.pump.is_none() && state.sessions.is_empty());
        }
        watch.borrow_and_update();
        let scans_before = scans.load(Ordering::SeqCst);
        let log_start = peer.log().len();
        hold.release.notify_one();
        wait_for(|| peer.event_closed() > 0, "旧 pump 完成收尾").await;
        let requests: Vec<_> = peer
            .log()
            .into_iter()
            .skip(log_start)
            .map(|request| request.target)
            .collect();
        let state = hub.inner.state_lock();
        assert_eq!(
            (
                scans.load(Ordering::SeqCst) - scans_before,
                requests,
                state.source.is_none(),
                state.pump.is_none(),
                state.sessions.is_empty(),
                watch.has_changed().is_err()
            ),
            (0, Vec::<String>::new(), true, true, true, true),
            "旧 pump 跨 pause 后不得重新发现、读取、安装 source 或发布"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn retired_pump_cannot_rediscover_source_after_pause_during_identity_check() {
        let fixture = fixture();
        let peer = Peer::start(Script::new(&fixture.project.canonicalize().unwrap())).await;
        let endpoint = format!("http://127.0.0.1:{}", peer.port);
        let armed = Arc::new(AtomicBool::new(false));
        let hold = Arc::new(ThreadHold::new());
        let info_calls = Arc::new(AtomicUsize::new(0));
        let scan_endpoint = endpoint.clone();
        let info_armed = armed.clone();
        let info_hold = hold.clone();
        let calls = info_calls.clone();
        let hub = NativeHub::with_sources(
            DeviceStore::memory(),
            DiscoveryInput {
                state_file: fixture.state_file.clone(),
                home: fixture.home.clone(),
            },
            process_fact(),
            Some(Arc::new(|_| false)),
            Some(ExplicitEvidenceSources {
                scan: Arc::new(move |_| {
                    vec![(
                        12345,
                        vec![
                            "opencode".into(),
                            "--server".into(),
                            scan_endpoint.clone(),
                            "--session".into(),
                            SESSION_ID.into(),
                        ],
                    )]
                }),
                env: Arc::new(|_, _| Some(PASSWORD.into())),
                info: Arc::new(move |url, _| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    if info_armed.swap(false, Ordering::SeqCst) {
                        info_hold.pass();
                        return Err(NativeError::new(
                            codes::OC_TRANSPORT_FAILED,
                            "test identity failure",
                        ));
                    }
                    Ok(json!({"pid": PID, "version": "2.0.22", "urls": [url.as_str()]}))
                }),
            }),
        );
        hub.view(&fixture.card).await.expect("建立显式服务快照");
        let mut watch = hub.watch(SESSION_ID);
        wait_for(|| peer.event_conns() > 0, "旧 pump 建连").await;
        let old_source = hub.inner.state_lock().source.as_ref().unwrap().clone();
        armed.store(true, Ordering::SeqCst);
        peer.push_event();
        tokio::time::timeout(WAIT, hold.started.notified())
            .await
            .expect("旧 pump 必须停在显式身份发现");

        let replacement = replace_same_runtime_client(&hub, &old_source).await;
        assert!(
            hub.inner.state_lock().pump.is_none(),
            "换 source 必须摘除旧 pump"
        );
        assert!(!Arc::ptr_eq(&replacement.client, &old_source.client));
        let epoch = hub.inner.epoch();
        hub.pause();
        assert_eq!(hub.inner.epoch(), epoch + 1);
        watch.borrow_and_update();
        let log_start = peer.log().len();
        let calls_before = info_calls.load(Ordering::SeqCst);
        hold.release();
        wait_for(|| peer.event_closed() > 0, "旧 pump 完成收尾").await;
        let new_requests: Vec<_> = peer
            .log()
            .into_iter()
            .skip(log_start)
            .map(|request| request.target)
            .collect();
        let state = hub.inner.state_lock();
        assert_eq!(
            (
                state.source.is_none(),
                state.pump.is_none(),
                state.sessions.is_empty(),
                info_calls.load(Ordering::SeqCst) - calls_before,
                new_requests,
                watch.has_changed().is_err()
            ),
            (true, true, true, 0, Vec::<String>::new(), true),
            "旧 pump 跨 pause 后不得重新发现、读取、安装 source 或发布"
        );
    }

    #[tokio::test]
    async fn source_guard_old_pump_401_does_not_retire_replacement_client() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| script.pages = vec![vec![user_message("msg_initial", "A 初始", 1)]]);
        let hub = hub(&fixture, peer.port);
        hub.view(&fixture.card)
            .await
            .expect("建立旧 A client 和快照");
        let old_source = hub.inner.state_lock().source.as_ref().unwrap().clone();
        let hold = Arc::new(PumpRetireHold::default());
        *hub.inner.pump_retire_test_hold.lock().unwrap() = Some(hold.clone());
        peer.set(|script| script.event_status = 401);
        let _watch = hub.watch(SESSION_ID);
        hub.inner.ensure_pump();
        tokio::time::timeout(WAIT, hold.started.notified())
            .await
            .expect("旧 pump 的真实 401 必须到达收尾屏障");
        assert!(
            old_source.client.is_invalidated(),
            "旧 client 必须由真实 401 作废"
        );

        peer.set(|script| {
            script.event_status = 200;
            script.pages = vec![vec![user_message("msg_new", "A 新快照", 2)]];
        });
        hub.view(&fixture.card)
            .await
            .expect("同代际 A 重新发现并发布");
        let (new_source, new_pump, new_snapshot) = {
            let state = hub.inner.state_lock();
            let source = state.source.as_ref().unwrap().clone();
            assert_eq!(source.descriptor.runtime, old_source.descriptor.runtime);
            assert!(!Arc::ptr_eq(&source.client, &old_source.client));
            let pump = state.pump.as_ref().expect("新 pump 已登记").cancel.clone();
            let snapshot = state.sessions[SESSION_ID]
                .snapshot
                .as_ref()
                .unwrap()
                .clone();
            assert!(snapshot
                .messages
                .iter()
                .any(|message| message.content.contains("A 新快照")));
            (source, pump, snapshot)
        };
        tokio::time::timeout(WAIT, async {
            while peer.event_conns() < 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("新 pump 必须连接假服务");
        hold.release.notify_one();
        tokio::time::timeout(WAIT, hold.finished.notified())
            .await
            .expect("旧 pump 必须完成收尾");
        let state = hub.inner.state_lock();
        assert_eq!(
            (
                state
                    .source
                    .as_ref()
                    .is_some_and(|source| Arc::ptr_eq(source, &new_source)),
                !new_source.client.is_invalidated(),
                state
                    .pump
                    .as_ref()
                    .is_some_and(|pump| Arc::ptr_eq(&pump.cancel, &new_pump)),
                !*new_pump.borrow(),
                state.sessions[SESSION_ID]
                    .snapshot
                    .as_ref()
                    .is_some_and(|snapshot| Arc::ptr_eq(snapshot, &new_snapshot))
            ),
            (true, true, true, true, true),
            "旧 pump 的 401 收尾不得摘除同代际的新 client 或破坏新 pump 和快照"
        );
    }

    #[tokio::test]
    async fn source_guard_pinned_invalidated_client_recovers_same_generation() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        let hub = hub(&fixture, peer.port);
        let old = hub
            .inner
            .source_for_session(SESSION_ID)
            .await
            .expect("发现 A");
        let target = NativeTarget {
            runtime: old.descriptor.runtime.clone(),
            session_id: SESSION_ID.to_string(),
            directory: project,
        };
        peer.set(|script| script.info_status = 401);
        let error = old
            .client
            .read_json(INFO_PATH, &[])
            .await
            .expect_err("真实 401 作废旧 client");
        assert_eq!(error.code, codes::OC_UNAUTHORIZED);
        assert!(old.client.is_invalidated());
        assert!(hub
            .inner
            .state_lock()
            .source
            .as_ref()
            .is_some_and(|source| Arc::ptr_eq(source, &old)));
        peer.set(|script| script.info_status = 200);

        let recovered = hub
            .inner
            .source_for_session_pinned(SESSION_ID, Some(&target))
            .await;
        let (same_generation, new_client, valid, error) = match recovered {
            Ok(source) => (
                source.descriptor.runtime == target.runtime,
                !Arc::ptr_eq(&source.client, &old.client),
                !source.client.is_invalidated(),
                None,
            ),
            Err(error) => (false, false, false, Some(error.code)),
        };
        assert_eq!(
            (same_generation, new_client, valid, error),
            (true, true, true, None),
            "固定 A 的失效 client 应重新发现同代际并自愈"
        );
    }

    #[tokio::test]
    async fn source_guard_unpinned_late_openapi_cannot_replace_published_b() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer_a = Peer::start(Script::new(&project)).await;
        let peer_b = Peer::start(Script::new(&project)).await;
        peer_b.set(|script| {
            script.pid = PID + 1;
            script.pages = vec![vec![user_message("msg_b", "服务 B", 1)]];
        });
        let hold = Arc::new(Hold::new());
        peer_a.set(|script| script.hold_openapi = Some(hold.clone()));
        let hub = Arc::new(hub(&fixture, peer_a.port));
        let inner = hub.inner.clone();
        let task = tokio::spawn(async move { inner.source_for_session(SESSION_ID).await });
        tokio::time::timeout(WAIT, hold.started.notified())
            .await
            .expect("A 已发现并等待 OpenAPI");
        write_registration(&fixture.state_file, peer_b.port, PID + 1);
        hub.view(&fixture.card).await.expect("A 等待期间发布 B");
        let _watch = hub.watch(SESSION_ID);
        hub.inner.ensure_pump();
        let (source_b, pump_b, snapshot_b) = {
            let state = hub.inner.state_lock();
            let source = state.source.as_ref().unwrap().clone();
            assert_eq!(source.descriptor.runtime.pid, PID + 1);
            let pump = state.pump.as_ref().expect("B pump 已登记").cancel.clone();
            let snapshot = state.sessions[SESSION_ID]
                .snapshot
                .as_ref()
                .unwrap()
                .clone();
            assert!(snapshot
                .messages
                .iter()
                .any(|message| message.content.contains("服务 B")));
            (source, pump, snapshot)
        };
        hold.release.notify_one();
        let result = tokio::time::timeout(WAIT, task)
            .await
            .expect("A 必须结束")
            .expect("A 任务不得 panic");
        let error = result.err().map(|error| error.code);
        let rejected = error.as_deref().is_some_and(|code| {
            code == codes::OC_BINDING_STALE || code == codes::OC_GENERATION_MISMATCH
        });
        let state = hub.inner.state_lock();
        assert_eq!(
            (
                rejected,
                state
                    .source
                    .as_ref()
                    .is_some_and(|source| Arc::ptr_eq(source, &source_b)),
                !source_b.client.is_invalidated(),
                state
                    .pump
                    .as_ref()
                    .is_some_and(|pump| Arc::ptr_eq(&pump.cancel, &pump_b)),
                !*pump_b.borrow(),
                state.sessions[SESSION_ID]
                    .snapshot
                    .as_ref()
                    .is_some_and(|snapshot| Arc::ptr_eq(snapshot, &snapshot_b))
            ),
            (true, true, true, true, true, true),
            "无 pin 的迟到 A 不得覆盖 B；错误码 {error:?}"
        );
    }

    async fn pinned_cold_a_preserves_b_source(b_installed_first: bool) {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer_a = Peer::start(Script::new(&project)).await;
        let peer_b = Peer::start(Script::new(&project)).await;
        peer_b.set(|script| {
            script.pid = PID + 1;
            script.pages = vec![vec![user_message("msg_b", "服务 B", 1)]];
        });
        let hub = Arc::new(hub(&fixture, peer_a.port));
        let target_a = NativeTarget {
            runtime: RuntimeKey {
                service_id: SERVICE_ID.to_string(),
                pid: PID,
                started_at_ms: STARTED_AT_MS,
            },
            session_id: SESSION_ID.to_string(),
            directory: project,
        };
        let hold = Arc::new(Hold::new());
        if !b_installed_first {
            peer_a.set(|script| script.hold_openapi = Some(hold.clone()));
        }

        if b_installed_first {
            write_registration(&fixture.state_file, peer_b.port, PID + 1);
            hub.view(&fixture.card).await.expect("先发布 B 的快照");
            write_registration(&fixture.state_file, peer_a.port, PID);
        }
        let mut task = None;
        if !b_installed_first {
            let inner = hub.inner.clone();
            let target = target_a.clone();
            task = Some(tokio::spawn(async move {
                inner
                    .source_for_session_pinned(SESSION_ID, Some(&target))
                    .await
            }));
            tokio::time::timeout(WAIT, hold.started.notified())
                .await
                .expect("A 必须进入 OpenAPI 请求屏障");
            write_registration(&fixture.state_file, peer_b.port, PID + 1);
            hub.view(&fixture.card)
                .await
                .expect("A 等待期间发布 B 的快照");
        }
        let _watch = hub.watch(SESSION_ID);
        hub.inner.ensure_pump();
        let (source_b, pump_b, snapshot_b) = {
            let state = hub.inner.state_lock();
            let source = state.source.as_ref().unwrap().clone();
            assert_eq!(source.descriptor.runtime.pid, PID + 1);
            let pump = state.pump.as_ref().expect("B pump 已登记").cancel.clone();
            let snapshot = state.sessions[SESSION_ID]
                .snapshot
                .as_ref()
                .unwrap()
                .clone();
            assert!(snapshot
                .messages
                .iter()
                .any(|message| message.content.contains("服务 B")));
            (source, pump, snapshot)
        };
        let task = match task {
            Some(task) => {
                hold.release.notify_one();
                task
            }
            None => {
                let inner = hub.inner.clone();
                tokio::spawn(async move {
                    inner
                        .source_for_session_pinned(SESSION_ID, Some(&target_a))
                        .await
                })
            }
        };
        let result = tokio::time::timeout(WAIT, task)
            .await
            .expect("A 读取必须结束")
            .expect("A 任务不得 panic");
        let state = hub.inner.state_lock();
        let error = result.err().map(|error| error.code);
        let controlled = error.as_deref().is_some_and(|code| {
            code == codes::OC_BINDING_STALE || code == codes::OC_GENERATION_MISMATCH
        });
        assert_eq!(
            (
                controlled,
                state
                    .source
                    .as_ref()
                    .is_some_and(|source| Arc::ptr_eq(source, &source_b)),
                !source_b.client.is_invalidated(),
                state
                    .pump
                    .as_ref()
                    .is_some_and(|pump| Arc::ptr_eq(&pump.cancel, &pump_b)),
                !*pump_b.borrow(),
                state.sessions[SESSION_ID]
                    .snapshot
                    .as_ref()
                    .is_some_and(|snapshot| Arc::ptr_eq(snapshot, &snapshot_b))
            ),
            (true, true, true, true, true, true),
            "固定 A 不能覆盖 B 的 source、client、pump 或快照；错误码 {error:?}"
        );
    }

    #[tokio::test]
    async fn pinned_cold_a_cannot_replace_b_installed_during_openapi() {
        pinned_cold_a_preserves_b_source(false).await;
    }

    #[tokio::test]
    async fn pinned_cold_a_cannot_replace_existing_b_source() {
        pinned_cold_a_preserves_b_source(true).await;
    }

    #[tokio::test]
    async fn pinned_view_keeps_authorized_a_read_only_after_registration_changes_to_b() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer_a = Peer::start(Script::new(&project)).await;
        peer_a.set(|script| script.pages = vec![vec![user_message("msg_a", "A 原消息", 1)]]);
        let peer_b = Peer::start(Script::new(&project)).await;
        peer_b.set(|script| script.pid = PID + 1);
        write_registration(&fixture.state_file, peer_a.port, PID);
        let hub = NativeHub::with_sources(
            DeviceStore::memory(),
            DiscoveryInput {
                state_file: fixture.state_file.clone(),
                home: fixture.home.clone(),
            },
            process_fact(),
            Some(Arc::new(|_| false)),
            None,
        );
        hub.view(&fixture.card)
            .await
            .expect("先缓存 A 的 source 与快照");
        let (source_a, target_a) = {
            let state = hub.inner.state_lock();
            (
                state.source.as_ref().unwrap().clone(),
                state.sessions[SESSION_ID]
                    .snapshot
                    .as_ref()
                    .unwrap()
                    .target
                    .clone(),
            )
        };
        let route_before = hub.inner.store.with(|conn| {
            assert!(crate::database::dao::opencode_actions::claim_route_conn(
                conn, &target_a, true, 1, false
            )
            .unwrap());
            crate::database::dao::opencode_actions::route_conn(conn, SESSION_ID).unwrap()
        });
        let (baseline, baseline_claim) = {
            #[cfg(windows)]
            hub.bind_test_listener_and_outbox().await;
            hub.view_and_claim_pinned(&fixture.card, true, Some(&target_a))
                .await
                .expect("登记 A 时，既有固定授权必须可读")
        };
        assert!(baseline_claim.owned);
        assert_eq!(
            baseline_claim.declined_reason,
            Some(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED)
        );
        assert!(baseline.binding_required, "生产归属缺证时保持只读");
        peer_a.set(|script| script.pages = vec![vec![user_message("msg_a_new", "A 新消息", 2)]]);
        write_registration(&fixture.state_file, peer_b.port, PID + 1);

        let result = hub
            .view_and_claim_pinned(&fixture.card, true, Some(&target_a))
            .await;
        let source_preserved = hub
            .inner
            .state_lock()
            .source
            .as_ref()
            .is_some_and(|source| {
                Arc::ptr_eq(source, &source_a) && !source.client.is_invalidated()
            });
        let route_after = hub.inner.store.with(|conn| {
            crate::database::dao::opencode_actions::route_conn(conn, SESSION_ID).unwrap()
        });
        let b_requests: Vec<_> = peer_b
            .log()
            .into_iter()
            .map(|request| request.target)
            .collect();
        let (returned_a, new_message, read_only, owned, reason, error) = match result {
            Ok((view, claim)) => (
                view.service_pid == Some(PID),
                view.messages
                    .iter()
                    .any(|message| message.content.contains("A 新消息")),
                view.binding_required,
                claim.owned,
                claim.declined_reason,
                None,
            ),
            Err(error) => (false, false, false, false, None, Some(error.code)),
        };
        assert_eq!(
            (
                returned_a,
                new_message,
                read_only,
                owned,
                reason,
                source_preserved,
                route_after == route_before,
                b_requests,
                error
            ),
            (
                true,
                true,
                true,
                true,
                Some(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED),
                true,
                true,
                Vec::<String>::new(),
                None
            ),
            "已授权且存活的 A 应继续可读；缺桌面归属证据时只读，不能切换或读取 B"
        );
    }

    async fn replaced_client_cannot_mix_snapshot_with_new_connection(form: bool) {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let script_a = Script::new(&project);
        let script_a = if form {
            script_a
        } else {
            script_a.with_agent_read_contract()
        };
        let peer_a = Peer::start(script_a).await;
        let peer_b = Peer::start(Script::new(&project)).await;
        let hub = Arc::new(hub(&fixture, peer_a.port));
        hub.view(&fixture.card).await.unwrap();
        let target = hub.inner.state_lock().sessions[SESSION_ID]
            .snapshot
            .as_ref()
            .unwrap()
            .target
            .clone();
        let hold = Arc::new(Hold::new());
        peer_a.set(|script| script.hold_inbox = Some(hold.clone()));
        let task_hub = hub.clone();
        let card = fixture.card.clone();
        let task = tokio::spawn(async move {
            if form {
                task_hub
                    .form_result_pinned(&card, "frm-test", Some(&target))
                    .await
                    .map(|_| ())
            } else {
                task_hub
                    .agent_view_pinned(&card, Some(&target))
                    .await
                    .map(|_| ())
            }
        });
        tokio::time::timeout(WAIT, hold.started.notified())
            .await
            .expect("A 投影必须到达最后一次读取");
        {
            let mut state = hub.inner.state_lock();
            let old = state.source.as_ref().unwrap();
            let mut descriptor = old.descriptor.clone();
            descriptor.endpoint = format!("http://127.0.0.1:{}", peer_b.port).parse().unwrap();
            let replacement = Arc::new(Source {
                client: Arc::new(NativeClient::new(descriptor.clone()).unwrap()),
                descriptor,
                capabilities: old.capabilities.clone(),
                forms_readable: old.forms_readable,
                permissions_readable: old.permissions_readable,
                contract_attachments: old.contract_attachments,
                contract_steer: old.contract_steer,
                contract_sha256: old.contract_sha256.clone(),
            });
            assert_eq!(replacement.descriptor.runtime, old.descriptor.runtime);
            state.source = Some(replacement);
        }
        hold.release.notify_one();
        let result = tokio::time::timeout(WAIT, task).await.unwrap().unwrap();
        let business_reads: Vec<_> = peer_b
            .log()
            .into_iter()
            .filter(|r| r.path() != "/api/info")
            .map(|r| r.target)
            .collect();
        assert!(
            result.is_err() && business_reads.is_empty(),
            "旧投影不能读取新连接：result_ok={}, B 业务读={business_reads:?}",
            result.is_ok()
        );
    }

    #[tokio::test]
    async fn pinned_form_does_not_mix_snapshot_with_replacement_client() {
        replaced_client_cannot_mix_snapshot_with_new_connection(true).await;
    }

    #[test]
    fn agent_read_fixture_exposes_read_agents_capability() {
        let fixture = fixture();
        let script = Script::new(&fixture.project).with_agent_read_contract();
        let doc: Value = serde_json::from_str(&script.openapi).unwrap();
        let capabilities = evaluate_contract(&doc);
        assert!(capabilities[&NativeOperationId::ReadAgents].allowed);
    }

    #[tokio::test]
    async fn pinned_agent_does_not_mix_snapshot_with_replacement_client() {
        replaced_client_cannot_mix_snapshot_with_new_connection(false).await;
    }

    #[tokio::test]
    async fn pinned_agent_missing_read_contract_never_requests_agent_list() {
        for missing in ["session", "agent"] {
            let fixture = fixture();
            let project = fixture.project.canonicalize().unwrap();
            let mut script = Script::new(&project).with_agent_read_contract();
            let mut doc: Value = serde_json::from_str(&script.openapi).unwrap();
            if missing == "session" {
                doc["paths"]["/api/session/{sessionID}"]
                    .as_object_mut()
                    .unwrap()
                    .remove("get");
            } else {
                doc["paths"]["/api/agent"]["get"]["responses"] = json!({});
            }
            script.openapi = doc.to_string();
            let peer = Peer::start(script).await;
            let hub = hub(&fixture, peer.port);
            hub.view(&fixture.card).await.unwrap();
            let target = hub.inner.state_lock().sessions[SESSION_ID]
                .snapshot
                .as_ref()
                .unwrap()
                .target
                .clone();
            let result = hub.agent_view_pinned(&fixture.card, Some(&target)).await;
            assert_eq!(
                result.expect_err("缺少契约必须拒绝").code,
                codes::OC_CONTRACT_MISSING
            );
            assert!(
                peer.log()
                    .iter()
                    .all(|request| request.path() != "/api/agent"),
                "缺少 {missing} 契约时不得请求 agent 列表"
            );
        }
    }

    async fn pinned_agent_scope_case(wrong_session: bool, wrong_directory: bool) {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let other = fixture._tmp.path().join("other-project");
        std::fs::create_dir_all(&other).unwrap();
        let peer = Peer::start(Script::new(&project).with_agent_read_contract()).await;
        let hub = hub(&fixture, peer.port);
        hub.view(&fixture.card).await.expect("建立固定目标");
        let target = hub.inner.state_lock().sessions[SESSION_ID]
            .snapshot
            .as_ref()
            .unwrap()
            .target
            .clone();
        peer.set(|script| {
            script.session_gets = 0;
            script.second_session_id = wrong_session.then(|| "ses_wrong".to_string());
            let directory = if wrong_directory { &other } else { &project };
            script.agent_response = Some(json!({
                "location": { "directory": directory.to_string_lossy() },
                "data": [{"id": "agent-a", "name": "A", "mode": "primary", "hidden": false}]
            }));
        });
        let baseline = peer.log().len();
        let result = hub.agent_view_pinned(&fixture.card, Some(&target)).await;
        let requests = peer.log();
        let requests = &requests[baseline..];
        let session_path = format!("/api/session/{SESSION_ID}");
        assert_eq!(
            requests.iter().filter(|r| r.path() == session_path).count(),
            2,
            "必须经过投影会话读取和 agent 视图的第二次会话读取"
        );
        assert_eq!(peer.non_get(), 0, "只读路径不得发出业务写请求");
        if !wrong_session {
            assert!(
                requests.iter().any(|r| r.path() == "/api/agent"),
                "必须读取 agent 列表"
            );
        }
        if wrong_session || wrong_directory {
            assert!(result.is_err(), "会话或目录不匹配必须受控拒绝");
        } else {
            let view = result.expect("会话和目录匹配时必须成功");
            assert!(view.options.iter().any(|option| option.id == "agent-a"));
        }
    }

    #[tokio::test]
    async fn pinned_agent_scope_rejects_second_session_read_with_wrong_id() {
        pinned_agent_scope_case(true, false).await;
    }

    #[tokio::test]
    async fn pinned_agent_scope_rejects_agent_list_with_wrong_directory() {
        pinned_agent_scope_case(false, true).await;
    }

    #[tokio::test]
    async fn pinned_agent_scope_accepts_matching_session_and_directory() {
        pinned_agent_scope_case(false, false).await;
    }

    async fn malformed_agent_response_is_rejected(mut body: Value) {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        body["location"] = json!({"directory": project.to_string_lossy()});
        let mut script = Script::new(&project).with_agent_read_contract();
        script.agent_response = Some(body);
        let peer = Peer::start(script).await;
        let hub = hub(&fixture, peer.port);
        hub.view(&fixture.card).await.unwrap();
        let target = hub.inner.state_lock().sessions[SESSION_ID]
            .snapshot
            .as_ref()
            .unwrap()
            .target
            .clone();
        let result = hub.agent_view_pinned(&fixture.card, Some(&target)).await;
        assert!(
            peer.log()
                .iter()
                .any(|request| request.path() == "/api/agent"),
            "测试必须实际读取 agent 列表"
        );
        assert_eq!(peer.non_get(), 0, "异常回包不得触发写请求");
        assert_eq!(
            result.expect_err("异常 agent 回包必须返回受控错误").code,
            codes::OC_CONTRACT_MISSING,
            "结构异常必须命中契约错误分支"
        );
    }

    macro_rules! malformed_agent_response_test {
        ($name:ident, $body:expr) => {
            #[tokio::test]
            async fn $name() {
                malformed_agent_response_is_rejected($body).await;
            }
        };
    }

    malformed_agent_response_test!(pinned_agent_rejects_non_array_data, json!({"data": {}}));
    malformed_agent_response_test!(
        pinned_agent_rejects_missing_id,
        json!({"data": [{"mode": "primary"}]})
    );
    malformed_agent_response_test!(
        pinned_agent_rejects_missing_mode,
        json!({"data": [{"id": "agent-a"}]})
    );
    malformed_agent_response_test!(
        pinned_agent_rejects_non_string_id,
        json!({"data": [{"id": 1, "mode": "primary"}]})
    );
    malformed_agent_response_test!(
        pinned_agent_rejects_non_string_mode,
        json!({"data": [{"id": "agent-a", "mode": 1}]})
    );

    malformed_agent_response_test!(
        pinned_agent_rejects_unknown_mode,
        json!({"data": [{"id":"agent-a","name":"A","mode":"unknown","hidden":false}]})
    );
    malformed_agent_response_test!(
        pinned_agent_rejects_missing_hidden,
        json!({"data": [{"id":"agent-a","name":"A","mode":"primary"}]})
    );
    malformed_agent_response_test!(
        pinned_agent_rejects_non_boolean_hidden,
        json!({"data": [{"id":"agent-a","name":"A","mode":"primary","hidden":"false"}]})
    );
    malformed_agent_response_test!(
        pinned_agent_rejects_missing_name,
        json!({"data": [{"id":"agent-a","mode":"primary","hidden":false}]})
    );
    malformed_agent_response_test!(
        pinned_agent_rejects_non_string_name,
        json!({"data": [{"id":"agent-a","name":42,"mode":"primary","hidden":false}]})
    );

    #[tokio::test]
    async fn pinned_agent_accepts_valid_agent_fields() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let mut script = Script::new(&project).with_agent_read_contract();
        script.agent_response = Some(
            json!({"location":{"directory":project.to_string_lossy()},"data":[
                {"id":"agent-a","name":"A","mode":"primary","hidden":false},
                {"id":"agent-b","name":"B","mode":"subagent","hidden":false},
                {"id":"agent-c","name":"C","mode":"all","hidden":true}
            ]}),
        );
        let peer = Peer::start(script).await;
        let hub = hub(&fixture, peer.port);
        hub.view(&fixture.card).await.unwrap();
        let target = hub.inner.state_lock().sessions[SESSION_ID]
            .snapshot
            .as_ref()
            .unwrap()
            .target
            .clone();
        let view = hub
            .agent_view_pinned(&fixture.card, Some(&target))
            .await
            .expect("合法字段必须可读");
        assert!(view
            .options
            .iter()
            .any(|option| option.id == "agent-a" && option.name == "A"));
        assert_eq!(peer.non_get(), 0);
    }

    async fn pinned_agent_rejects_relative_directory(session_directory: bool) {
        let cwd = std::env::current_dir().unwrap();
        let temporary = tempfile::tempdir_in(&cwd).unwrap();
        let project = temporary.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let relative = project
            .strip_prefix(&cwd)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(std::path::Path::new(&relative).is_relative());
        let mut fixture = fixture();
        fixture.project = project.canonicalize().unwrap();
        fixture.card.project_path = fixture.project.to_string_lossy().into_owned();
        let mut script = Script::new(&fixture.project).with_agent_read_contract();
        script.agent_response = Some(
            json!({"location":{"directory":if session_directory { fixture.project.to_string_lossy().into_owned() } else { relative.clone() }},"data":[{"id":"agent-a","name":"A","mode":"primary","hidden":false}]}),
        );
        let peer = Peer::start(script).await;
        let hub = hub(&fixture, peer.port);
        hub.view(&fixture.card).await.unwrap();
        let target = hub.inner.state_lock().sessions[SESSION_ID]
            .snapshot
            .as_ref()
            .unwrap()
            .target
            .clone();
        peer.set(|script| {
            script.session_gets = 0;
            if session_directory {
                script.second_session_directory = Some(relative.clone());
            }
        });
        let baseline = peer.log().len();
        let result = hub.agent_view_pinned(&fixture.card, Some(&target)).await;
        let requests = peer.log();
        assert_eq!(
            requests[baseline..]
                .iter()
                .filter(|r| r.path() == format!("/api/session/{SESSION_ID}"))
                .count(),
            2
        );
        if !session_directory {
            assert!(requests[baseline..]
                .iter()
                .any(|r| r.path() == "/api/agent"));
        }
        assert_eq!(peer.non_get(), 0);
        assert!(result.is_err(), "相对目录即使指向正确的临时项目也必须拒绝");
    }

    #[tokio::test]
    async fn pinned_agent_rejects_relative_session_directory() {
        pinned_agent_rejects_relative_directory(true).await;
    }

    #[tokio::test]
    async fn pinned_agent_rejects_relative_agent_list_directory() {
        pinned_agent_rejects_relative_directory(false).await;
    }

    async fn replaced_client_rejects_late_pinned_read(form: bool) {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let script = Script::new(&project);
        let script = if form {
            script
        } else {
            script.with_agent_read_contract()
        };
        let peer = Peer::start(script).await;
        let hub = Arc::new(hub(&fixture, peer.port));
        hub.view(&fixture.card).await.unwrap();
        let target = hub.inner.state_lock().sessions[SESSION_ID]
            .snapshot
            .as_ref()
            .unwrap()
            .target
            .clone();
        let hold = Arc::new(Hold::new());
        peer.set(|script| {
            if form {
                script.hold_detail = Some(hold.clone());
            } else {
                script.hold_agent = Some(hold.clone());
            }
        });
        let task_hub = hub.clone();
        let card = fixture.card.clone();
        let task = tokio::spawn(async move {
            if form {
                task_hub
                    .form_result_pinned(&card, "frm-test", Some(&target))
                    .await
                    .map(|_| ())
            } else {
                task_hub
                    .agent_view_pinned(&card, Some(&target))
                    .await
                    .map(|_| ())
            }
        });
        tokio::time::timeout(WAIT, hold.started.notified())
            .await
            .expect("读取必须到达屏障");
        {
            let mut state = hub.inner.state_lock();
            let old = state.source.as_ref().unwrap();
            let replacement = Arc::new(Source {
                descriptor: old.descriptor.clone(),
                client: Arc::new(NativeClient::new(old.descriptor.clone()).unwrap()),
                capabilities: old.capabilities.clone(),
                forms_readable: old.forms_readable,
                permissions_readable: old.permissions_readable,
                contract_attachments: old.contract_attachments,
                contract_steer: old.contract_steer,
                contract_sha256: old.contract_sha256.clone(),
            });
            assert!(!Arc::ptr_eq(&old.client, &replacement.client));
            state.source = Some(replacement);
        }
        hold.release.notify_one();
        let result = tokio::time::timeout(WAIT, task).await.unwrap().unwrap();
        assert!(
            result.is_err(),
            "同一运行代际更换 client 后不得返回旧连接的迟到结果"
        );
    }

    #[tokio::test]
    async fn pinned_form_rejects_late_result_after_same_runtime_client_replacement() {
        replaced_client_rejects_late_pinned_read(true).await;
    }

    #[tokio::test]
    async fn pinned_agent_rejects_late_result_after_same_runtime_client_replacement() {
        replaced_client_rejects_late_pinned_read(false).await;
    }

    #[tokio::test]
    async fn pinned_refresh_keeps_reading_cached_a_when_registration_changes_to_b() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer_a = Peer::start(Script::new(&project)).await;
        peer_a.set(|s| s.pages = vec![vec![user_message("msg_a", "服务 A", 1)]]);
        let peer_b = Peer::start(Script::new(&project)).await;
        peer_b.set(|s| s.pid = PID + 1);
        let hub = hub(&fixture, peer_a.port);
        hub.view(&fixture.card).await.expect("建立 A 快照");
        let _watch = hub.watch(SESSION_ID);
        hub.inner.ensure_pump();
        let (source_a, pump_a, snapshot_a, target_a) = {
            let state = hub.inner.state_lock();
            let source = state.source.as_ref().unwrap().clone();
            let pump = state.pump.as_ref().expect("A pump 已登记").cancel.clone();
            let snapshot = state.sessions[SESSION_ID]
                .snapshot
                .as_ref()
                .unwrap()
                .clone();
            let target = snapshot.target.clone();
            (source, pump, snapshot, target)
        };

        let a_reads_before = peer_a
            .log()
            .iter()
            .filter(|request| request.path() == "/api/info")
            .count();
        write_registration(&fixture.state_file, peer_b.port, PID + 1);
        let result = hub
            .inner
            .refresh_raw_pinned(&fixture.card, Some(&target_a))
            .await;
        let a_read_again = peer_a
            .log()
            .iter()
            .filter(|request| request.path() == "/api/info")
            .count()
            > a_reads_before;
        let (source_preserved, client_valid, pump_preserved, pump_active, snapshot_preserved) = {
            let state = hub.inner.state_lock();
            (
                state
                    .source
                    .as_ref()
                    .is_some_and(|source| Arc::ptr_eq(source, &source_a)),
                !source_a.client.is_invalidated(),
                state
                    .pump
                    .as_ref()
                    .is_some_and(|pump| Arc::ptr_eq(&pump.cancel, &pump_a)),
                !*pump_a.borrow(),
                state.sessions[SESSION_ID]
                    .snapshot
                    .as_ref()
                    .is_some_and(|snapshot| Arc::ptr_eq(snapshot, &snapshot_a)),
            )
        };
        let business_reads: Vec<_> = peer_b
            .log()
            .into_iter()
            .filter(|request| request.path() != OPENAPI_PATH)
            .map(|request| request.target)
            .collect();
        let (returned_a, a_message, error) = match result {
            Ok(raw) => (
                raw.target == target_a,
                raw.records.iter().any(|record| record["id"] == "msg_a"),
                None,
            ),
            Err(error) => (false, false, Some(error.code)),
        };
        assert_eq!(
            (
                returned_a,
                a_message,
                a_read_again,
                source_preserved,
                client_valid,
                pump_preserved,
                pump_active,
                snapshot_preserved,
                business_reads,
                error
            ),
            (
                true,
                true,
                true,
                true,
                true,
                true,
                true,
                true,
                Vec::<String>::new(),
                None
            ),
            "A 仍可验证和读取时，固定读取应继续使用 A，保留原状态且不读取 B 的业务数据"
        );
    }

    #[tokio::test]
    async fn pinned_refresh_rejects_invalid_a_generation_without_reading_b() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer_a = Peer::start(Script::new(&project)).await;
        let peer_b = Peer::start(Script::new(&project)).await;
        peer_b.set(|script| script.pid = PID + 1);
        write_registration(&fixture.state_file, peer_a.port, PID);
        let a_alive = Arc::new(AtomicBool::new(true));
        let facts_alive = a_alive.clone();
        let hub = NativeHub::with_coordinator_sources(
            DeviceStore::memory(),
            DiscoveryInput {
                state_file: fixture.state_file.clone(),
                home: fixture.home.clone(),
            },
            Arc::new(move |pid| {
                if pid == PID && !facts_alive.load(Ordering::SeqCst) {
                    None
                } else if pid == PID {
                    Some(STARTED_AT_MS)
                } else {
                    Some(STARTED_AT_MS + 60_000)
                }
            }),
        );
        hub.view(&fixture.card).await.expect("建立 A 快照");
        let (source_a, target_a) = {
            let state = hub.inner.state_lock();
            (
                state.source.as_ref().unwrap().clone(),
                state.sessions[SESSION_ID]
                    .snapshot
                    .as_ref()
                    .unwrap()
                    .target
                    .clone(),
            )
        };
        a_alive.store(false, Ordering::SeqCst);
        write_registration(&fixture.state_file, peer_b.port, PID + 1);
        let result = hub
            .inner
            .refresh_raw_pinned(&fixture.card, Some(&target_a))
            .await;
        let b_business_reads: Vec<_> = peer_b
            .log()
            .into_iter()
            .filter(|request| request.path() != OPENAPI_PATH)
            .map(|request| request.target)
            .collect();
        let b_installed = hub
            .inner
            .state_lock()
            .source
            .as_ref()
            .is_some_and(|source| !Arc::ptr_eq(source, &source_a));
        assert!(result.is_err(), "A 的进程代际已不可验证，固定读取必须拒绝");
        assert!(!b_installed, "不得把 B 安装为固定目标");
        assert!(
            b_business_reads.is_empty(),
            "不得向 B 发起业务读取: {b_business_reads:?}"
        );
    }

    #[tokio::test]
    async fn old_service_pump_rebuild_cannot_overwrite_new_service_publication() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let old_peer = Peer::start(Script::new(&project)).await;
        old_peer.set(|s| s.pages = vec![vec![user_message("msg_a", "服务 A", 1)]]);
        let new_peer = Peer::start(Script::new(&project)).await;
        new_peer.set(|s| {
            s.pid = PID + 1;
            s.pages = vec![vec![user_message("msg_b", "服务 B", 2)]];
        });
        let hub = Arc::new(hub(&fixture, old_peer.port));
        hub.view(&fixture.card).await.unwrap();
        let _watch = hub.watch(SESSION_ID);
        let hold = Arc::new(Hold::new());
        old_peer.set(|s| s.hold_inbox = Some(hold.clone()));
        let epoch = hub.inner.epoch();
        let inner = hub.inner.clone();
        let old = tokio::spawn(async move { inner.rebuild_watched(epoch).await });
        tokio::time::timeout(WAIT, hold.started.notified())
            .await
            .expect("旧 pump 必须到达最后一次读取");
        write_registration(&fixture.state_file, new_peer.port, PID + 1);
        let fresh = hub.view(&fixture.card).await.expect("B 发布视图");
        hold.release.notify_one();
        tokio::time::timeout(WAIT, old)
            .await
            .expect("旧 pump 必须结束")
            .unwrap();
        let state = hub.inner.state_lock();
        let entry = state.sessions.get(SESSION_ID).unwrap();
        let published = entry.snapshot.as_ref().unwrap();
        assert_eq!(
            published.binding_token, fresh.binding_token,
            "旧 pump 不得覆盖 B 的 token"
        );
        assert!(
            published.messages[0].content.contains("服务 B"),
            "旧 pump 不得覆盖 B 的视图"
        );
    }

    // 路由在重建开始前已失效时，也不能仅凭「重建前后路由相等」发布旧目标。
    async fn watched_rebuild_with_preexisting_route(route_kind: u8) {
        use crate::database::dao::opencode_actions::{
            claim_route_conn, disengage_route_conn, route_conn, ROUTE_ACTIVE, ROUTE_DRAINING,
        };

        let fixture = fixture();
        let peer = Peer::start(Script::new(&fixture.project.canonicalize().unwrap())).await;
        peer.set(|script| script.pages = vec![vec![user_message("msg_initial", "初始快照", 1)]]);
        let hub = hub(&fixture, peer.port);
        let initial = hub.view(&fixture.card).await.expect("建立 A 快照");
        let (source, target, snapshot, mut receiver) = {
            let state = hub.inner.state_lock();
            let entry = &state.sessions[SESSION_ID];
            let snapshot = entry.snapshot.as_ref().unwrap().clone();
            (
                state.source.as_ref().unwrap().clone(),
                snapshot.target.clone(),
                snapshot,
                entry.tx.subscribe(),
            )
        };
        assert_eq!(*receiver.borrow_and_update(), initial.revision);
        let expected_route = hub.inner.store.with(|conn| {
            assert!(route_conn(conn, SESSION_ID).unwrap().is_none());
            if route_kind != 0 {
                assert!(claim_route_conn(conn, &target, true, 1, false).unwrap());
                if route_kind == 1 {
                    assert!(disengage_route_conn(conn, SESSION_ID, 2).unwrap());
                } else {
                    let mut other = target.clone();
                    other.runtime.pid += 1;
                    other.runtime.started_at_ms += 60_000;
                    assert!(claim_route_conn(conn, &other, true, 2, false).unwrap());
                }
            }
            let route = route_conn(conn, SESSION_ID).unwrap();
            match route_kind {
                0 => assert!(route.is_none()),
                1 => {
                    let route = route.as_ref().unwrap();
                    assert_eq!(route.route_state, ROUTE_DRAINING);
                    assert!(route.same_runtime(&target));
                }
                _ => {
                    let route = route.as_ref().unwrap();
                    assert_eq!(route.route_state, ROUTE_ACTIVE);
                    assert!(!route.same_runtime(&target));
                }
            }
            route
        });
        peer.set(|script| script.pages = vec![vec![user_message("msg_new", "A 的新消息", 2)]]);
        tokio::time::timeout(WAIT, hub.inner.rebuild_watched(hub.inner.epoch()))
            .await
            .expect("重建必须结束");

        let (revision, snapshot_unchanged, source_unchanged, new_message) = {
            let state = hub.inner.state_lock();
            let entry = &state.sessions[SESSION_ID];
            let current = entry.snapshot.as_ref().unwrap();
            (
                entry.revision,
                Arc::ptr_eq(current, &snapshot),
                state
                    .source
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &source)),
                current
                    .messages
                    .iter()
                    .any(|message| message.content.contains("A 的新消息")),
            )
        };
        let route_unchanged = hub
            .inner
            .store
            .with(|conn| route_conn(conn, SESSION_ID).unwrap() == expected_route);
        let watch_changed = receiver.has_changed().expect("watch 必须保持打开");
        if route_kind == 0 {
            assert_eq!(
                (
                    revision,
                    snapshot_unchanged,
                    source_unchanged,
                    route_unchanged,
                    watch_changed,
                    new_message
                ),
                (initial.revision + 1, false, true, true, true, true),
                "未认领的只读会话仍可重建并发布新消息"
            );
        } else {
            assert_eq!(
                (
                    revision,
                    snapshot_unchanged,
                    source_unchanged,
                    route_unchanged,
                    watch_changed,
                    new_message
                ),
                (initial.revision, true, true, true, false, false),
                "重建开始前路由已失效，不得发布缓存 A 或推进修订"
            );
        }
    }

    #[tokio::test]
    async fn watched_rebuild_rejects_preexisting_draining_route() {
        watched_rebuild_with_preexisting_route(1).await;
    }

    #[tokio::test]
    async fn watched_rebuild_rejects_preexisting_different_target() {
        watched_rebuild_with_preexisting_route(2).await;
    }

    #[tokio::test]
    async fn watched_rebuild_updates_unclaimed_read_only_session() {
        watched_rebuild_with_preexisting_route(0).await;
    }

    async fn watched_rebuild_rejects_changed_route(draining: bool) {
        use crate::database::dao::opencode_actions::{
            claim_route_conn, disengage_route_conn, route_conn, ROUTE_ACTIVE, ROUTE_DRAINING,
        };

        let fixture = fixture();
        let peer = Peer::start(Script::new(&fixture.project.canonicalize().unwrap())).await;
        peer.set(|script| script.pages = vec![vec![user_message("msg_initial", "初始快照", 1)]]);
        let hub = hub(&fixture, peer.port);
        let initial = hub.view(&fixture.card).await.expect("建立 A 快照");
        let (source, target, initial_snapshot) = {
            let state = hub.inner.state_lock();
            let snapshot = state.sessions[SESSION_ID]
                .snapshot
                .as_ref()
                .unwrap()
                .clone();
            (
                state.source.as_ref().unwrap().clone(),
                snapshot.target.clone(),
                snapshot,
            )
        };
        hub.inner.store.with(|conn| {
            assert!(claim_route_conn(conn, &target, true, 1, false).unwrap());
        });
        let mut receiver = hub.watch(SESSION_ID);
        assert_eq!(*receiver.borrow_and_update(), initial.revision);
        peer.set(|script| script.pages = vec![vec![user_message("msg_late", "迟到的 A", 2)]]);
        let hold = Arc::new(Hold::new());
        peer.set(|script| script.hold_inbox = Some(hold.clone()));
        let epoch = hub.inner.epoch();
        let inner = hub.inner.clone();
        let rebuild = tokio::spawn(async move { inner.rebuild_watched(epoch).await });
        tokio::time::timeout(WAIT, hold.started.notified())
            .await
            .expect("固定 A 的重建必须停在最后一次 HTTP 读取");

        let changed_route = hub.inner.store.with(|conn| {
            let before = route_conn(conn, SESSION_ID).unwrap().unwrap();
            assert_eq!(before.route_state, ROUTE_ACTIVE);
            assert!(before.same_runtime(&target));
            if draining {
                assert!(disengage_route_conn(conn, SESSION_ID, 2).unwrap());
            } else {
                let mut other = target.clone();
                other.runtime.pid += 1;
                other.runtime.started_at_ms += 60_000;
                assert!(claim_route_conn(conn, &other, true, 2, false).unwrap());
            }
            let after = route_conn(conn, SESSION_ID).unwrap().unwrap();
            assert_ne!(before, after);
            if draining {
                assert_eq!(after.route_state, ROUTE_DRAINING);
            } else {
                assert_eq!(after.route_state, ROUTE_ACTIVE);
                assert!(!after.same_runtime(&target));
            }
            after
        });
        assert!(
            hub.inner
                .state_lock()
                .source
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &source)),
            "source 必须保持 A"
        );
        hold.release.notify_one();
        tokio::time::timeout(WAIT, rebuild)
            .await
            .expect("重建必须结束")
            .unwrap();

        let (revision, snapshot_unchanged, source_unchanged) = {
            let state = hub.inner.state_lock();
            let entry = &state.sessions[SESSION_ID];
            (
                entry.revision,
                entry
                    .snapshot
                    .as_ref()
                    .is_some_and(|snapshot| Arc::ptr_eq(snapshot, &initial_snapshot)),
                state
                    .source
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &source)),
            )
        };
        let route_preserved = hub
            .inner
            .store
            .with(|conn| route_conn(conn, SESSION_ID).unwrap() == Some(changed_route));
        let watch_changed = receiver.has_changed().expect("watch 必须保持打开");
        assert_eq!(
            (
                revision,
                snapshot_unchanged,
                source_unchanged,
                route_preserved,
                watch_changed
            ),
            (initial.revision, true, true, true, false),
            "路由改变后，固定 A 的旧重建不得发布快照或推进修订"
        );
    }

    #[tokio::test]
    async fn watched_rebuild_does_not_publish_after_route_becomes_draining() {
        watched_rebuild_rejects_changed_route(true).await;
    }

    #[tokio::test]
    async fn watched_rebuild_does_not_publish_after_route_changes_target() {
        watched_rebuild_rejects_changed_route(false).await;
    }

    /// F6：pending 列表项不携带权威状态。真实列表形态（无 `state`）与「把 detail 才有的
    /// `state.status` 塞进列表」两种，`PendingView::Form.state` 都必须是 `"unknown"`：
    /// 本层不拷贝、也不解释列表里未承诺的状态字段（权威状态由任务 7 派发前读 detail）。
    #[tokio::test]
    async fn form_list_items_carry_no_authoritative_state() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| {
            let real = pending_form(json!([{ "key": "q0", "title": "COLOR", "type": "string" }]));
            assert!(
                real.get("state").is_none(),
                "列表真实形态必须没有 state（g4.scope.json）"
            );
            let mut detail_shaped = real.clone();
            detail_shaped["id"] = json!("frm_detail_shaped");
            detail_shaped["state"] = json!({ "status": "answered" });
            script.forms = vec![real, detail_shaped];
        });
        let hub = hub(&fixture, peer.port);

        let view = hub.view(&fixture.card).await.expect("投影");
        assert_eq!(view.pending.len(), 2);
        for item in &view.pending {
            match item {
                PendingView::Form { id, state, .. } => {
                    assert_eq!(
                        state, "unknown",
                        "列表读不携带权威状态（{id}）：unknown 既不是 pending 也不是 answered"
                    );
                }
                other => panic!("期望表单分支，实际 {other:?}"),
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn t11_final_source_await_rechecks_epoch_after_concurrent_rebind() {
        let fixture = fixture();
        let peer = Peer::start(Script::new(&fixture.project.canonicalize().unwrap())).await;
        write_registration(&fixture.state_file, peer.port, PID);
        let armed = Arc::new(AtomicBool::new(false));
        let entered = Arc::new(tokio::sync::Notify::new());
        let (release, wait) = std::sync::mpsc::channel();
        let wait = Mutex::new(wait);
        let facts = process_fact();
        let gated_facts = {
            let armed = Arc::clone(&armed);
            let entered = Arc::clone(&entered);
            Arc::new(move |pid| {
                if armed.swap(false, Ordering::SeqCst) {
                    entered.notify_one();
                    wait.lock()
                        .unwrap()
                        .recv_timeout(std::time::Duration::from_secs(5))
                        .unwrap();
                }
                facts(pid)
            })
        };
        let hub = Arc::new(NativeHub::with_coordinator_sources(
            DeviceStore::memory(),
            DiscoveryInput {
                state_file: fixture.state_file.clone(),
                home: fixture.home.clone(),
            },
            gated_facts,
        ));
        let before = hub.inner.source_for_session(SESSION_ID).await.unwrap();
        let epoch = hub.inner.epoch();
        armed.store(true, Ordering::SeqCst);
        let reading = Arc::clone(&hub);
        let pending =
            tokio::spawn(async move { reading.inner.source_for_epoch(epoch, SESSION_ID).await });
        tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
            .await
            .unwrap();
        // source 已进入发现（调用者 epoch 尚有效），但尚未取得缓存源。
        // pause 后同服务重建；旧 source 调用恢复时会命中新监听的同 runtime 缓存。
        hub.pause();
        let after = hub.inner.source_for_session(SESSION_ID).await.unwrap();
        assert_eq!(before.descriptor.runtime, after.descriptor.runtime);
        release.send(()).unwrap();
        let result = pending.await.unwrap();
        assert!(
            result.is_err(),
            "await 前检查不足：最终 source 等待期间已换监听代际"
        );
        assert!(hub
            .inner
            .source_for_epoch(hub.inner.epoch(), SESSION_ID)
            .await
            .is_ok());
        assert_eq!(peer.non_get(), 0);
    }

    #[tokio::test]
    async fn t11_final_source_check_rejects_old_epoch_even_with_same_runtime() {
        let fixture = fixture();
        let peer = Peer::start(Script::new(&fixture.project.canonicalize().unwrap())).await;
        let hub = hub(&fixture, peer.port);
        let before = hub.inner.source_for_session(SESSION_ID).await.unwrap();
        let epoch = hub.inner.epoch();
        hub.pause();
        // 同密码、同服务 id/PID 的新监听仍属于新 epoch，不能接受旧结果。
        let after = hub.inner.source_for_session(SESSION_ID).await.unwrap();
        assert_eq!(before.descriptor.runtime, after.descriptor.runtime);
        let result = hub.inner.source_for_epoch(epoch, SESSION_ID).await;
        assert!(result.is_err(), "最后一次 source 读取不能掩盖监听代际变化");
        assert!(hub
            .inner
            .source_for_epoch(hub.inner.epoch(), SESSION_ID)
            .await
            .is_ok());
        assert_eq!(peer.shared.counters.non_get.load(Ordering::SeqCst), 0);
    }

    /// F1：401 作废之后必须真的换一条新代际连接。修复前 `install` 会把刚作废的同代际源
    /// 再还回去，于是每次都「读一次 /openapi.json 然后立即 OC_UNAUTHORIZED」，永不自愈。
    #[tokio::test]
    async fn invalidated_source_is_rediscovered_on_next_view() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| script.pages = vec![vec![user_message("msg_a", "a", 1)]]);
        let hub = hub(&fixture, peer.port);
        hub.view(&fixture.card).await.expect("首轮投影");

        // 真实 401：客户端据此作废本代际连接（不是伪造 is_invalidated）。
        peer.set(|script| script.info_status = 401);
        let err = hub.view(&fixture.card).await.expect_err("凭据已失效");
        assert_eq!(err.code, codes::OC_UNAUTHORIZED);

        // 服务恢复：必须用**新** client 自愈，而不是复用已作废的那个。
        peer.set(|script| script.info_status = 200);
        let recovered = hub.view(&fixture.card).await.expect("401 之后必须能自愈");
        assert_eq!(recovered.messages.len(), 1);
        assert_eq!(
            peer.log()
                .iter()
                .filter(|request| request.path() == "/openapi.json")
                .count(),
            2,
            "每个 client 各读一次契约：第二次读必须被真正用上"
        );
    }

    /// F2：并发 `watch`/`view` 不能各起一条上游。修复前「检查 + spawn + 写回」分三段加锁，
    /// 并发调用者都能看到空槽而双双 spawn（后写者覆盖前者，前者成为无人能停的孤儿流）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_watchers_and_views_share_one_upstream_stream() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| script.pages = vec![vec![user_message("msg_a", "a", 1)]]);
        let hub = Arc::new(hub(&fixture, peer.port));

        let mut watchers = Vec::new();
        for _ in 0..4 {
            let hub = Arc::clone(&hub);
            watchers.push(tokio::spawn(async move { hub.watch(SESSION_ID) }));
        }
        let mut views = Vec::new();
        for _ in 0..4 {
            let hub = Arc::clone(&hub);
            let card = fixture.card.clone();
            views.push(tokio::spawn(async move { hub.view(&card).await }));
        }
        // 首批不等完就再来一轮订阅，尽量把「占位前」的窗口踩满。
        for _ in 0..2 {
            let hub = Arc::clone(&hub);
            watchers.push(tokio::spawn(async move { hub.watch(SESSION_ID) }));
        }

        let mut receivers = Vec::new();
        for task in watchers {
            receivers.push(task.await.expect("watch 任务不得 panic"));
        }
        for task in views {
            let view = task
                .await
                .expect("view 任务不得 panic")
                .expect("并发投影成功");
            assert!(view.revision > 0);
        }
        wait_for(|| peer.event_conns() >= 1, "事件流建连").await;
        // 给潜在的重复 spawn 一点落地时间，然后必须恒为一条。
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(peer.event_conns(), 1, "并发订阅/投影只能产生一条上游");
        drop(receivers);
    }

    /// F3：释放与重新订阅相撞时不能丢上游。修复前「判定空闲」与「摘除」之间隔着
    /// cancel + drain，新订阅会看到在册 pump 直接返回，随后旧 pump 摘除 → 上游已死且不自愈。
    #[tokio::test]
    async fn release_and_resubscribe_keeps_upstream_alive() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| script.pages = vec![vec![user_message("msg_a", "a", 1)]]);
        let hub = hub(&fixture, peer.port);

        for round in 0..3 {
            let receiver = hub.watch(SESSION_ID);
            hub.view(&fixture.card).await.expect("投影");
            wait_for(|| peer.event_conns() > peer.event_closed(), "事件流建连").await;
            drop(receiver);
            // 释放完成 = 已建立的流全部关闭（此后不应再有新的连接）。
            wait_for(
                || peer.event_closed() == peer.event_conns(),
                "无订阅后释放上游",
            )
            .await;

            // 释放完成的下一秒就重新订阅：必须拉起一条新的活流（不是「在册但已死」）。
            let closed = peer.event_closed();
            let mut receiver = hub.watch(SESSION_ID);
            hub.view(&fixture.card).await.expect("重新订阅后投影");
            wait_for(|| peer.event_conns() == closed + 1, "重新订阅后重建上游").await;
            let _ = receiver.borrow_and_update();
            peer.push_event();
            tokio::time::timeout(WAIT, receiver.changed())
                .await
                .unwrap_or_else(|_| panic!("第 {round} 轮：重新订阅后收不到事件（上游已丢）"))
                .expect("watch 未关闭");
            // 下一轮从「已重新订阅」的状态继续：先确认这轮流是否还活着。
            assert!(peer.event_conns() > peer.event_closed());
        }
    }

    #[tokio::test]
    async fn sse_only_reconnect_after_idle_reap_receives_updates() {
        let fixture = fixture();
        let peer = Peer::start(Script::new(&fixture.project.canonicalize().unwrap())).await;
        peer.set(|s| s.pages = vec![vec![user_message("initial", "初始", 1)]]);
        let hub = hub(&fixture, peer.port);
        let receiver = hub.watch(SESSION_ID);
        hub.view(&fixture.card).await.expect("初始投影");
        wait_for(|| peer.event_conns() > peer.event_closed(), "初始上游建连").await;
        drop(receiver);
        wait_for(|| peer.event_closed() == peer.event_conns(), "空闲回收上游").await;
        let closed = peer.event_closed();
        let mut receiver = hub.watch(SESSION_ID);
        receiver.borrow_and_update();
        wait_for(|| peer.event_conns() == closed + 1, "仅重连 SSE").await;
        wait_for(
            || peer.shared.events.receiver_count() == 1,
            "假服务事件订阅就绪",
        )
        .await;
        peer.set(|s| s.pages = vec![vec![user_message("updated", "后续更新", 2)]]);
        peer.push_event();
        tokio::time::timeout(WAIT, receiver.changed())
            .await
            .expect("仅重连 SSE 后必须收到更新")
            .expect("订阅保持打开");
        let state = hub.inner.state_lock();
        assert!(state.sessions[SESSION_ID]
            .snapshot
            .as_ref()
            .unwrap()
            .messages[0]
            .content
            .contains("后续更新"));
    }

    /// F4：分页中途的 401 是「凭据代际消失」，不是「这一页读不到」：必须上抛，
    /// 不能被吞成部分历史（那会让调用方以为只是历史不全）。
    #[tokio::test]
    async fn mid_pagination_unauthorized_is_not_swallowed() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| {
            script.pages = vec![
                vec![user_message("msg_a", "a", 1)],
                vec![user_message("msg_b", "b", 2)],
            ];
            script.page_unauthorized = Some(1);
        });
        let hub = hub(&fixture, peer.port);

        let err = hub
            .view(&fixture.card)
            .await
            .expect_err("分页中途 401 必须上抛");
        assert_eq!(err.code, codes::OC_UNAUTHORIZED);
        assert!(
            !hub.delivery_evidence(SESSION_ID),
            "失败的投影不得留下投递证据"
        );
    }

    /// F5：契约关掉某个只读能力只关掉那一段（返回空），不得连坐整份视图。
    /// 任务 1 已证：delivery 出现第三种词 ⇒ `ReadInbox=false`。
    #[tokio::test]
    async fn disabled_capability_only_disables_that_section() {
        let fixture = fixture();
        let project = fixture.project.canonicalize().unwrap();
        let peer = Peer::start(Script::new(&project)).await;
        peer.set(|script| {
            script.openapi = openapi_with_foreign_delivery_word();
            script.pages = vec![vec![user_message("msg_a", "a", 1)]];
            script.forms = vec![pending_form(json!([
                { "key": "q0", "title": "COLOR", "type": "string" }
            ]))];
            // 这个 inbox 项用的词正是被关掉的第三种词：读它一定会失败。
            script.inbox = vec![json!({
                "id": "msg_broadcast",
                "payload": { "text": "广播" },
                "delivery": "broadcast",
            })];
        });
        let hub = hub(&fixture, peer.port);

        let view = hub
            .view(&fixture.card)
            .await
            .expect("单段能力关闭不得连坐整份视图");
        assert!(
            !view.capabilities[&NativeOperationId::ReadInbox].allowed,
            "第三种 delivery 词必须关闭 ReadInbox"
        );
        assert!(view.inbox.is_empty(), "被关掉的那一段返回空");
        assert_eq!(view.messages.len(), 1, "消息段照常");
        assert_eq!(view.pending.len(), 1, "pending 段照常");
        assert!(
            !peer
                .log()
                .iter()
                .any(|request| request.path() == format!("/api/session/{SESSION_ID}/inbox")),
            "能力关闭时根本不该去读那一段"
        );
    }

    /// F9：shutdown 之后订阅必须立即拿到关闭信号，而不是「活着但永远静默」。
    #[tokio::test]
    async fn watch_after_shutdown_is_closed() {
        let fixture = fixture();
        let hub = hub(&fixture, 1);
        hub.shutdown();

        let mut receiver = hub.watch(SESSION_ID);
        assert_eq!(*receiver.borrow(), 0);
        assert!(
            receiver.changed().await.is_err(),
            "shutdown 后不得给出活着但永不推进的频道"
        );
    }

    /// F7：在飞计数用 RAII，panic 也必须归还，否则释放逻辑永远等不到「空闲」。
    #[test]
    fn view_guard_releases_counter_on_panic() {
        let counter = AtomicUsize::new(0);
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = ViewGuard::new(&counter);
            assert_eq!(counter.load(Ordering::SeqCst), 1);
            panic!("视图构建中途 panic");
        }));
        std::panic::set_hook(previous);

        assert!(outcome.is_err(), "用例本身必须真的 panic 过");
        assert_eq!(counter.load(Ordering::SeqCst), 0, "panic 后计数必须归零");
    }

    /// F7：状态锁中毒不能让 hub 永久不可用（读锁用 `into_inner` 自愈）。
    #[test]
    fn poisoned_state_lock_does_not_brick_the_hub() {
        let fixture = fixture();
        let hub = hub(&fixture, 1);

        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = hub.inner.state.lock().unwrap();
            panic!("毒化状态锁");
        }));
        std::panic::set_hook(previous);
        assert!(outcome.is_err());
        assert!(
            hub.inner.state.lock().is_err(),
            "锁必须已被毒化（否则本用例什么都没测）"
        );

        // 自愈：读路径不得 panic，也不得因此变成「永远释放不了」。
        let receiver = hub.watch(SESSION_ID);
        assert_eq!(*receiver.borrow(), 0);
        assert!(!hub.delivery_evidence(SESSION_ID));
    }

    /// 真实验收缺陷：每次读都退回墙钟时，同一进程的启动锚会随读取时刻漂移，
    /// `RuntimeKey`/binding token 随之轮换，紧接的写操作恒 409。
    #[test]
    fn production_process_fact_is_stable_across_reads() {
        let pid = std::process::id();
        let first = production_process_fact(pid).expect("当前进程的启动时间必须可读");
        std::thread::sleep(Duration::from_millis(150));
        let second = production_process_fact(pid).expect("当前进程的启动时间必须可读");

        assert_eq!(first, second, "同一进程两次读取的启动时间必须相同");
        assert!(first > 0, "启动时间必须是正的 epoch 毫秒");
        assert_eq!(first % 1000, 0, "启动锚必须只来自整秒的进程 start_time");
    }

    /// 纯换算：同一整秒恒得同一毫秒锚；0/不可转换/乘 1000 溢出都必须 fail-closed。
    #[test]
    fn started_at_ms_from_started_secs_is_deterministic_and_fails_closed() {
        const STARTED_SECS: u64 = 1_793_289_345;
        let first = started_at_ms_from_started_secs(STARTED_SECS);
        let second = started_at_ms_from_started_secs(STARTED_SECS);

        assert_eq!(first, Some(1_793_289_345_000));
        assert_eq!(first, second, "同一整秒必须恒得同一毫秒锚");
        assert_eq!(started_at_ms_from_started_secs(0), None, "0 不可用必须拒绝");
        assert_eq!(
            started_at_ms_from_started_secs(u64::MAX),
            None,
            "无法转成 i64 的秒数必须拒绝"
        );
        // 能转成 i64、但 ×1000 会溢出：专门命中 checked_mul 的 None 分支。
        let overflowing_secs = (i64::MAX / 1000 + 1) as u64;
        assert!(
            i64::try_from(overflowing_secs).is_ok(),
            "该输入必须能通过 i64 转换，才能测到乘法溢出"
        );
        assert_eq!(started_at_ms_from_started_secs(overflowing_secs), None);
    }

    /// 同一进程的两次**真实**启动事实派生出的 `RuntimeKey` 与 binding token 必须逐字相等。
    /// 旧实现把墙钟毫秒掺进启动锚：两次事实相差 150+ ms，token 随之轮换，紧随其后的写
    /// 就会 409 `OC_BINDING_STALE`——本用例在旧实现上因此是红的，不是拿常量自证。
    #[test]
    fn same_process_facts_yield_same_runtime_key_and_binding_token() {
        let fixture = fixture();
        let directory = fixture.project.canonicalize().expect("归一项目目录");
        let pid = std::process::id();
        let target_for = |started_at_ms: i64| NativeTarget {
            runtime: RuntimeKey {
                service_id: SERVICE_ID.to_string(),
                pid,
                started_at_ms,
            },
            session_id: SESSION_ID.to_string(),
            directory: directory.clone(),
        };

        let first_started = production_process_fact(pid).expect("当前进程的启动时间必须可读");
        std::thread::sleep(Duration::from_millis(150));
        let second_started = production_process_fact(pid).expect("当前进程的启动时间必须可读");
        let first = target_for(first_started);
        let second = target_for(second_started);

        let hub = NativeHub::with_coordinator_sources(
            DeviceStore::memory(),
            DiscoveryInput {
                state_file: fixture.state_file.clone(),
                home: fixture.home.clone(),
            },
            Arc::new(production_process_fact),
        );
        let first_token = hub.inner.binding_token(&first);
        let second_token = hub.inner.binding_token(&second);
        assert_eq!(
            first_token, second_token,
            "同一进程两次真实事实的 binding token 必须稳定"
        );
        assert_eq!(first, second, "同一进程两次真实事实的 RuntimeKey 必须相等");
    }
    #[tokio::test]
    async fn bridge_can_restart_after_stop_in_the_same_process() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let state_file = temp.path().join("service.json");
        std::fs::write(
            &state_file,
            serde_json::json!({
                "id": "svc-restart",
                "version": "2.2.5",
                "url": "http://127.0.0.1:1",
                "pid": std::process::id(),
                "password": "pw",
            })
            .to_string(),
        )
        .unwrap();
        let input = DiscoveryInput {
            state_file,
            home: temp.path().to_path_buf(),
        };
        let hub = NativeHub::with_sources(
            DeviceStore::memory(),
            input.clone(),
            Arc::new(|_pid| Some(12_000)),
            None,
            None,
        );
        let paths = BridgePaths::in_dir(temp.path().join("bridge"));
        let fact: Arc<dyn Fn(u32) -> Option<i64> + Send + Sync> = Arc::new(|_pid| Some(12_000));
        #[cfg(windows)]
        {
            let token = hub.reserve_listener_token_for_tests();
            hub.bind_http_listener_for_tests("127.0.0.1", 0, token)
                .await
                .unwrap();
        }
        hub.start_bridge_with(paths.clone(), input.clone(), Arc::clone(&fact))
            .await
            .unwrap();
        assert!(hub.bridge_status().await.is_some());
        hub.stop_bridge().await;
        assert!(hub.bridge_status().await.is_none());
        hub.start_bridge_with(paths, input, fact).await.unwrap();
        assert!(hub.bridge_status().await.is_some());
        hub.stop_bridge().await;
    }

    // ==== N1 固定窗口绑定（pinned_windows）判据 ====

    /// N1 单元判据专用：TUI 窗口身份常量（与服务代际 PID 无关，TUI 是另一个进程）。
    const TUI_PID: u32 = 61001;
    const TUI_STARTED_AT_MS: i64 = 1_793_290_000_000;
    const TUI_BOOT: &str = "boot-n1-lib-fixture";
    /// N1 第二窗口（「两个窗口都打开 A」判据用）。
    const TUI_ALT_PID: u32 = 61100;
    const TUI_ALT_STARTED_AT_MS: i64 = 1_793_290_050_000;

    /// 装门 + 可变「当前新鲜 Opened」观察的 hub（与集成夹具同形的单元版；
    /// 控制文件根 = 临时 home，真实 ~/.tuvis 零读写）。
    fn pinned_window_hub(
        fixture: &Fixture,
        port: u16,
        opened: Arc<std::sync::Mutex<Option<(String, u32, i64)>>>,
        tui_alive: Arc<AtomicBool>,
        locked_generation: Arc<AtomicI64>,
        binary_sha: crate::services::opencode_native::attribution_evidence::TuiBinarySha,
        service_binary_sha: crate::services::opencode_native::attribution_evidence::ServiceBinarySha,
    ) -> NativeHub {
        write_registration(&fixture.state_file, port, PID);
        let mut hub = NativeHub::with_sources(
            DeviceStore::memory(),
            DiscoveryInput {
                state_file: fixture.state_file.clone(),
                home: fixture.home.clone(),
            },
            process_fact(),
            Some(Arc::new(|_dir: &Path| false)),
            None,
        );
        let observation = Arc::clone(&opened);
        let fact_observation = Arc::clone(&opened);
        let alive = Arc::clone(&tui_alive);
        let generation = Arc::clone(&locked_generation);
        hub.arm_binding_gate_for_tests(
            // 与生产 `fresh_opened_window` 同形：只认当前新鲜 Opened 的会话。
            Arc::new(move |sid: &str| {
                let guard = observation.lock().unwrap();
                guard
                    .as_ref()
                    .filter(|(open_sid, _, _)| open_sid == sid)
                    .map(
                        |(_, pid, started)| crate::services::opencode_native::LockedWindow {
                            pid: *pid,
                            started_at_ms: *started,
                            boot: Some(TUI_BOOT.to_string()),
                        },
                    )
            }),
            Arc::new(move |pid: u32| {
                if !alive.load(Ordering::SeqCst) {
                    return None;
                }
                if pid == TUI_PID {
                    return Some(generation.load(Ordering::SeqCst));
                }
                fact_observation
                    .lock()
                    .unwrap()
                    .as_ref()
                    .filter(|(_, open_pid, _)| *open_pid == pid)
                    .map(|(_, _, started)| *started)
            }),
            binary_sha,
            service_binary_sha,
            600,
            10,
            fixture.home.clone(),
        );
        hub
    }

    /// N1 单元判据的目标（与登记/进程事实同代际）。
    fn pinned_target(fixture: &Fixture) -> NativeTarget {
        NativeTarget {
            runtime: RuntimeKey {
                service_id: SERVICE_ID.to_string(),
                pid: PID,
                started_at_ms: STARTED_AT_MS,
            },
            session_id: SESSION_ID.to_string(),
            directory: fixture.project.canonicalize().unwrap(),
        }
    }

    /// 绑定后窗口导航 / 观察消失：写授权锁定窗口仍返回**选择时绑定**的身份；
    /// 其他会话不消费该绑定（回退生产新鲜查询）。
    #[test]
    fn pinned_window_binding_survives_navigation_and_observation_loss() {
        let fixture = fixture();
        let opened = Arc::new(std::sync::Mutex::new(Some((
            SESSION_ID.to_string(),
            TUI_PID,
            TUI_STARTED_AT_MS,
        ))));
        let hub = pinned_window_hub(
            &fixture,
            59001,
            Arc::clone(&opened),
            Arc::new(AtomicBool::new(true)),
            Arc::new(AtomicI64::new(TUI_STARTED_AT_MS)),
            Arc::new(|_pid: u32| None),
            Arc::new(|_pid: u32| None),
        );
        let target = pinned_target(&fixture);
        hub.inner.bind_pinned_window(&target);
        // 前置：路由 active 且同代际（绑定只在既有归属上适用）。
        hub.inner
            .store
            .with(|conn| {
                crate::database::dao::opencode_actions::claim_route_conn(
                    conn, &target, true, 1_000, true,
                )
            })
            .unwrap();
        // 模拟同一窗口浏览到别的会话（观察不再有 Opened(A)）。
        *opened.lock().unwrap() = None;
        let lookup = hub.inner.locked_window_for_write(&target);
        let bound = lookup(SESSION_ID).expect("已绑定目标必须用绑定窗口身份");
        assert_eq!(bound.pid, TUI_PID);
        assert_eq!(bound.started_at_ms, TUI_STARTED_AT_MS);
        assert_eq!(bound.boot.as_deref(), Some(TUI_BOOT));
        // 其他会话不消费该绑定（回退生产查询 → 当前无观察 → None）。
        assert!(lookup("ses_other").is_none(), "绑定不外溢到别的会话");
    }

    /// 绑定不适用面：另一扇窗口打开同一会话时绑定窗口优先（新鲜查询指向别窗也不换）；
    /// 路由交回（非 active）→ 回退生产查询（拿到的是**新鲜窗口**，不是旧绑定）；
    /// 路由 active 且绑定与写目标不全等 → fail-closed（F12 项 1.5：后台派发面不得
    /// 经新鲜查询自行换窗）——fail-closed 方向恒不放宽。
    #[test]
    fn pinned_window_binding_falls_back_when_route_or_target_changed() {
        let fixture = fixture();
        let opened = Arc::new(std::sync::Mutex::new(Some((
            SESSION_ID.to_string(),
            TUI_PID,
            TUI_STARTED_AT_MS,
        ))));
        let hub = pinned_window_hub(
            &fixture,
            59002,
            Arc::clone(&opened),
            Arc::new(AtomicBool::new(true)),
            Arc::new(AtomicI64::new(TUI_STARTED_AT_MS)),
            Arc::new(|_pid: u32| None),
            Arc::new(|_pid: u32| None),
        );
        let target = pinned_target(&fixture);
        hub.inner.bind_pinned_window(&target);
        // 前置：路由 active 且同代际 → 绑定适用。
        hub.inner
            .store
            .with(|conn| {
                crate::database::dao::opencode_actions::claim_route_conn(
                    conn, &target, true, 1_000, true,
                )
            })
            .unwrap();
        // 另一扇窗口（更大 pid）打开同一会话：新鲜查询指向它，写授权仍用绑定窗口。
        *opened.lock().unwrap() =
            Some((SESSION_ID.to_string(), TUI_ALT_PID, TUI_ALT_STARTED_AT_MS));
        let lookup = hub.inner.locked_window_for_write(&target);
        assert_eq!(
            lookup(SESSION_ID).map(|window| window.pid),
            Some(TUI_PID),
            "绑定适用时不随新鲜查询换窗"
        );
        // 交回（draining）→ 绑定不再适用：回退生产查询，拿到的是**新鲜窗口**（别窗）。
        hub.inner
            .store
            .with(|conn| {
                crate::database::dao::opencode_actions::disengage_route_conn(
                    conn, SESSION_ID, 2_000,
                )
            })
            .unwrap();
        let lookup = hub.inner.locked_window_for_write(&target);
        assert_eq!(
            lookup(SESSION_ID).map(|window| window.pid),
            Some(TUI_ALT_PID),
            "路由交回后旧绑定不再适用（回退生产查询，返回当前新鲜窗口）"
        );
        // F12 项 1.5：重新认领（路由 active）后，绑定目标与写目标不全等（服务代际变了）
        // ⇒ **fail-closed**：本会话无锁定窗口，绝不经新鲜查询自行换窗（后台派发面）。
        hub.inner
            .store
            .with(|conn| {
                crate::database::dao::opencode_actions::claim_route_conn(
                    conn, &target, true, 3_000, true,
                )
            })
            .unwrap();
        let regenerated = NativeTarget {
            runtime: RuntimeKey {
                started_at_ms: STARTED_AT_MS + 120_000,
                ..target.runtime.clone()
            },
            ..target.clone()
        };
        let lookup = hub.inner.locked_window_for_write(&regenerated);
        assert!(
            lookup(SESSION_ID).is_none(),
            "路由 active + 绑定与写目标不全等（服务代际变了）⇒ fail-closed（不得回退新鲜查询换窗）"
        );
        // 其他会话不受影响（仍走生产新鲜查询：无观察 → None）。
        assert!(lookup("ses_other").is_none());
    }

    /// 选择时无新鲜观察：捕获是空操作（不写注册表），写授权回退生产查询——
    /// 候选/绑定身份本身无写权，缺失不放宽也不虚设。
    #[test]
    fn bind_pinned_window_without_fresh_observation_is_a_no_op() {
        let fixture = fixture();
        let opened = Arc::new(std::sync::Mutex::new(None));
        let hub = pinned_window_hub(
            &fixture,
            59003,
            opened,
            Arc::new(AtomicBool::new(true)),
            Arc::new(AtomicI64::new(TUI_STARTED_AT_MS)),
            Arc::new(|_pid: u32| None),
            Arc::new(|_pid: u32| None),
        );
        let target = pinned_target(&fixture);
        hub.inner.bind_pinned_window(&target);
        assert!(
            hub.inner.pinned_windows.lock().unwrap().is_empty(),
            "捕获失败不得写注册表"
        );
        let lookup = hub.inner.locked_window_for_write(&target);
        assert!(
            lookup(SESSION_ID).is_none(),
            "回退生产查询（当前无观察 → None）"
        );
    }

    // ==== M1 重启后的固定绑定（伴表持久化 + 注册表 miss 恢复）====

    /// M1 单元判据：选择事件把绑定身份写入伴表；注册表清空（模拟 Tuvis 重启）后
    /// `locked_window_for_write` 从伴表恢复同一窗口身份——新鲜查询指向别窗也不换。
    #[test]
    fn pinned_window_binding_persists_and_restores_after_registry_clear() {
        let fixture = fixture();
        let opened = Arc::new(std::sync::Mutex::new(Some((
            SESSION_ID.to_string(),
            TUI_PID,
            TUI_STARTED_AT_MS,
        ))));
        let hub = pinned_window_hub(
            &fixture,
            59004,
            Arc::clone(&opened),
            Arc::new(AtomicBool::new(true)),
            Arc::new(AtomicI64::new(TUI_STARTED_AT_MS)),
            Arc::new(|_pid: u32| None),
            Arc::new(|_pid: u32| None),
        );
        let target = pinned_target(&fixture);
        hub.inner
            .store
            .with(|conn| {
                crate::database::dao::opencode_actions::claim_route_conn(
                    conn, &target, true, 1_000, true,
                )
            })
            .unwrap();
        hub.inner.bind_pinned_window(&target);
        // 前置：选择事件同步落伴表（持久化面）。
        let row = hub
            .inner
            .store
            .with(|conn| {
                crate::database::dao::opencode_pinned_windows::pinned_window_conn(conn, SESSION_ID)
            })
            .unwrap()
            .expect("选择事件必须把绑定身份持久化到伴表");
        assert_eq!(row.window_pid, i64::from(TUI_PID));
        assert_eq!(row.window_started_at_ms, TUI_STARTED_AT_MS);
        assert_eq!(row.window_boot.as_deref(), Some(TUI_BOOT));
        assert_eq!(row.runtime_pid, i64::from(target.runtime.pid));
        // 模拟 Tuvis 重启：注册表清空，伴表保留。
        hub.inner.pinned_windows.lock().unwrap().clear();
        // 新鲜查询切到另一扇窗口：恢复的绑定仍锁定选择时的窗口（不随回退换窗）。
        *opened.lock().unwrap() =
            Some((SESSION_ID.to_string(), TUI_ALT_PID, TUI_ALT_STARTED_AT_MS));
        let lookup = hub.inner.locked_window_for_write(&target);
        let bound = lookup(SESSION_ID).expect("重启后必须从伴表恢复绑定身份");
        assert_eq!(
            bound.pid, TUI_PID,
            "恢复的身份 = 选择时绑定的窗口，不是新鲜查询的别窗"
        );
        assert_eq!(bound.started_at_ms, TUI_STARTED_AT_MS);
        assert_eq!(bound.boot.as_deref(), Some(TUI_BOOT));
        // 恢复的绑定不外溢到其他会话（回退生产查询 → 无观察 → None）。
        assert!(lookup("ses_other").is_none());
    }

    /// M1 单元判据：恢复的绑定与内存绑定走同一套适用判据——路由交回（非 active）
    /// 时回退生产查询；路由 active 但绑定与写目标不全等 / 伴表无行时 **fail-closed**
    ///（F12 项 1.5：派发面不得经新鲜查询自行换窗，要求显式重选）。
    #[test]
    fn pinned_window_restore_follows_same_applicability_rules_as_registry() {
        let fixture = fixture();
        let opened = Arc::new(std::sync::Mutex::new(Some((
            SESSION_ID.to_string(),
            TUI_ALT_PID,
            TUI_ALT_STARTED_AT_MS,
        ))));
        let hub = pinned_window_hub(
            &fixture,
            59005,
            opened,
            Arc::new(AtomicBool::new(true)),
            Arc::new(AtomicI64::new(TUI_STARTED_AT_MS)),
            Arc::new(|_pid: u32| None),
            Arc::new(|_pid: u32| None),
        );
        let target = pinned_target(&fixture);
        hub.inner
            .store
            .with(|conn| {
                crate::database::dao::opencode_actions::claim_route_conn(
                    conn, &target, true, 1_000, true,
                )
            })
            .unwrap();
        hub.inner.bind_pinned_window(&target);
        hub.inner.pinned_windows.lock().unwrap().clear();
        // 交回（draining）→ 恢复的绑定不再适用：回退生产查询（新鲜窗口 = 别窗）。
        hub.inner
            .store
            .with(|conn| {
                crate::database::dao::opencode_actions::disengage_route_conn(
                    conn, SESSION_ID, 2_000,
                )
            })
            .unwrap();
        let lookup = hub.inner.locked_window_for_write(&target);
        assert_eq!(
            lookup(SESSION_ID).map(|window| window.pid),
            Some(TUI_ALT_PID),
            "路由交回后恢复绑定不适用（回退生产查询）"
        );
        // F12 项 1.5：重新认领（路由 active）后，伴表里的旧目标与新写目标不全等
        // ⇒ fail-closed（不得回退新鲜查询换窗）。
        hub.inner
            .store
            .with(|conn| {
                crate::database::dao::opencode_actions::claim_route_conn(
                    conn, &target, true, 3_000, true,
                )
            })
            .unwrap();
        let regenerated = NativeTarget {
            runtime: RuntimeKey {
                started_at_ms: STARTED_AT_MS + 120_000,
                ..target.runtime.clone()
            },
            ..target.clone()
        };
        let lookup = hub.inner.locked_window_for_write(&regenerated);
        assert!(
            lookup(SESSION_ID).is_none(),
            "路由 active + 伴表目标与写目标不全等 ⇒ fail-closed（不得回退新鲜查询换窗）"
        );
        // F12 项 1.5：伴表无行（删行模拟「未绑定过 / 旧路由行时代」）且路由 active
        // ⇒ 同样 fail-closed——后台派发不得把另一扇窗当成授权（要求显式重选）。
        hub.inner
            .store
            .with(|conn| {
                conn.execute(
                    "DELETE FROM opencode_native_pinned_windows WHERE session_id = ?1",
                    [SESSION_ID],
                )
            })
            .unwrap();
        let lookup = hub.inner.locked_window_for_write(&target);
        assert!(
            lookup(SESSION_ID).is_none(),
            "路由 active + 无持久绑定 ⇒ fail-closed（不得经新鲜查询自行换窗）"
        );
        // 其他会话不受影响（无路由行 → 走生产新鲜查询：无观察 → None）。
        assert!(lookup("ses_other").is_none());
    }

    /// M1 单元判据：捕获失败（选择时刻无新鲜观察）不写伴表——与内存注册表的
    /// no-op 语义逐字一致；重启后同样无绑定可恢复（回退生产查询）。
    #[test]
    fn pinned_window_capture_failure_persists_nothing() {
        let fixture = fixture();
        let hub = pinned_window_hub(
            &fixture,
            59006,
            Arc::new(std::sync::Mutex::new(None)),
            Arc::new(AtomicBool::new(true)),
            Arc::new(AtomicI64::new(TUI_STARTED_AT_MS)),
            Arc::new(|_pid: u32| None),
            Arc::new(|_pid: u32| None),
        );
        let target = pinned_target(&fixture);
        hub.inner
            .store
            .with(|conn| {
                crate::database::dao::opencode_actions::claim_route_conn(
                    conn, &target, true, 1_000, true,
                )
            })
            .unwrap();
        hub.inner.bind_pinned_window(&target);
        let row = hub
            .inner
            .store
            .with(|conn| {
                crate::database::dao::opencode_pinned_windows::ensure_table_conn(conn)?;
                crate::database::dao::opencode_pinned_windows::pinned_window_conn(conn, SESSION_ID)
            })
            .unwrap();
        assert!(row.is_none(), "捕获失败不得写伴表");
        hub.inner.pinned_windows.lock().unwrap().clear();
        let lookup = hub.inner.locked_window_for_write(&target);
        assert!(
            lookup(SESSION_ID).is_none(),
            "路由 active + 无持久绑定 ⇒ fail-closed（F12 项 1.5：不回退新鲜查询；当前也无观察 → None）"
        );
    }

    // ==== N2 语义证据准入（attribution_evidence · 写权链第一道）====
    //
    // 准入判定 = 平台 × 启动形态 × 锚定 TUI 构建 SHA 三元组对登记表精确匹配；
    // 全链路（前置 → 准入 → 门内判据）的次序由集成用例考，本组只考准入函数本体：
    // 未登记构建 / 缺 TUI 身份 / 解析失败三面 fail-closed + 每代际缓存语义。

    /// N2 准入单测的登记组合（H02 锚定构建）与未登记构建（同版本不同构建）。
    const N2_UNPROVEN_SHA: &str =
        "abe4d88594bffb12b364375b8a6732d2d1f7a977195ed1a35c5c76f8e89c9e0d";

    /// 准入单测用服务描述符（显式形态用例传 `explicit = true`）。
    fn admit_descriptor(explicit: bool) -> ServiceDescriptor {
        ServiceDescriptor {
            runtime: RuntimeKey {
                service_id: SERVICE_ID.to_string(),
                pid: PID,
                started_at_ms: STARTED_AT_MS,
            },
            endpoint: reqwest::Url::parse("http://127.0.0.1:59010").expect("endpoint"),
            password: PASSWORD.to_string(),
            version: "2.0.22".to_string(),
            explicit,
        }
    }

    /// 装门 hub + 可注入的观察与 SHA 缝（N2/M2 准入单测专用薄封装）。
    /// 服务构建缝缺省 = 登记构建（既有 TUI 维度用例的世界逐字保留）。
    fn admission_hub(
        fixture: &Fixture,
        opened: Arc<Mutex<Option<(String, u32, i64)>>>,
        sha: crate::services::opencode_native::attribution_evidence::TuiBinarySha,
        service_sha: crate::services::opencode_native::attribution_evidence::ServiceBinarySha,
    ) -> NativeHub {
        pinned_window_hub(
            fixture,
            59010,
            opened,
            Arc::new(AtomicBool::new(true)),
            Arc::new(AtomicI64::new(TUI_STARTED_AT_MS)),
            sha,
            service_sha,
        )
    }

    /// 服务构建缝缺省：任意 pid 返回登记构建（与集成夹具同形）。
    fn registered_service_sha(
    ) -> crate::services::opencode_native::attribution_evidence::ServiceBinarySha {
        Arc::new(|_pid: u32| {
            Some(
                crate::services::opencode_native::attribution_evidence::H02_ANCHOR_SHA256
                    .to_string(),
            )
        })
    }

    fn opened_window(pid: u32, started_at_ms: i64) -> Arc<Mutex<Option<(String, u32, i64)>>> {
        Arc::new(Mutex::new(Some((
            SESSION_ID.to_string(),
            pid,
            started_at_ms,
        ))))
    }

    /// 计数 + 可变返回值的 SHA 桩：`None` 返回值 = 解析失败形态；字符串即时可换
    ///（模拟同 pid 代际换二进制 / 解析恢复）。
    fn counting_sha_knob() -> (
        crate::services::opencode_native::attribution_evidence::TuiBinarySha,
        Arc<AtomicUsize>,
        Arc<Mutex<String>>,
    ) {
        let calls = Arc::new(AtomicUsize::new(0));
        let value = Arc::new(Mutex::new(String::new()));
        let calls_for_closure = Arc::clone(&calls);
        let value_for_closure = Arc::clone(&value);
        let knob: crate::services::opencode_native::attribution_evidence::TuiBinarySha =
            Arc::new(move |_pid: u32| {
                calls_for_closure.fetch_add(1, Ordering::SeqCst);
                let current = value_for_closure.lock().unwrap().clone();
                (!current.is_empty()).then_some(current)
            });
        (knob, calls, value)
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn r3_macos_sha_generation_cache_is_bound_to_kernel_creation() {
        for service in [false, true] {
            let fixture = fixture();
            let (sha, calls, value) = counting_sha_knob();
            let mut hub = admission_hub(
                &fixture,
                opened_window(TUI_PID, TUI_STARTED_AT_MS),
                sha.clone(),
                sha,
            );
            let raw = Arc::new(std::sync::atomic::AtomicU64::new(1_700_000_000_000_001));
            let creation = raw.clone();
            hub.set_binary_creation_for_tests(Arc::new(move |_| {
                Some(creation.load(Ordering::SeqCst))
            }));
            let resolve = || {
                if service {
                    hub.inner
                        .service_binary_sha_cached(TUI_PID, TUI_STARTED_AT_MS)
                } else {
                    hub.inner.tui_binary_sha_cached(TUI_PID, TUI_STARTED_AT_MS)
                }
            };
            assert_eq!(resolve(), None);
            *value.lock().unwrap() = "first".into();
            assert_eq!(resolve().as_deref(), Some("first"));
            *value.lock().unwrap() = "second".into();
            assert_eq!(resolve().as_deref(), Some("first"));
            assert_eq!(calls.load(Ordering::SeqCst), 2);
            raw.fetch_add(1, Ordering::SeqCst);
            assert_eq!(resolve().as_deref(), Some("second"), "同毫秒新代不能借缓存");
            assert_eq!(calls.load(Ordering::SeqCst), 3);
            raw.store(0, Ordering::SeqCst);
            assert_eq!(resolve(), None);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn r3_macos_sha_generation_rechecked_on_hits_and_misses() {
        for service in [false, true] {
            for hit in [false, true] {
                let fixture = fixture();
                let (sha, calls, value) = counting_sha_knob();
                *value.lock().unwrap() = "first".into();
                let mut hub = admission_hub(
                    &fixture,
                    opened_window(TUI_PID, TUI_STARTED_AT_MS),
                    sha.clone(),
                    sha,
                );
                let step = Arc::new(AtomicUsize::new(0));
                let calls_to_os = step.clone();
                hub.set_binary_creation_for_tests(Arc::new(move |_| {
                    match calls_to_os.fetch_add(1, Ordering::SeqCst) {
                        0..=2 => Some(1_700_000_000_000_001),
                        3..=5 => Some(1_700_000_000_000_002),
                        _ => None,
                    }
                }));
                let resolve = || {
                    if service {
                        hub.inner
                            .service_binary_sha_cached(TUI_PID, TUI_STARTED_AT_MS)
                    } else {
                        hub.inner.tui_binary_sha_cached(TUI_PID, TUI_STARTED_AT_MS)
                    }
                };
                if hit {
                    assert_eq!(resolve().as_deref(), Some("first"));
                }
                step.store(2, Ordering::SeqCst);
                assert_eq!(resolve(), None, "构建取证途中换代必须拒绝");
                *value.lock().unwrap() = "second".into();
                assert_eq!(resolve().as_deref(), Some("second"));
                assert_eq!(calls.load(Ordering::SeqCst), 2);
                assert_eq!(resolve(), None, "创建代际未知不能命中缓存");
            }
        }
    }

    // 独占的虚构 PID 避免触及真实进程；各测试使用不同 PID，且不清空共享夹具表。
    #[cfg(windows)]
    fn windows_sha_generation_test(pid: u32, service: bool, change_during_read: bool) {
        use crate::services::opencode_native::windows_target::set_process_creation_for_tests;

        let fixture = fixture();
        let creation = ((TUI_STARTED_AT_MS as u64) + 11_644_473_600_000) * 10_000;
        set_process_creation_for_tests(pid, creation);
        let calls = Arc::new(AtomicUsize::new(0));
        let read_calls = Arc::clone(&calls);
        let sha: crate::services::opencode_native::attribution_evidence::TuiBinarySha =
            Arc::new(move |actual_pid| {
                assert_eq!(actual_pid, pid);
                let n = read_calls.fetch_add(1, Ordering::SeqCst);
                if change_during_read && n == 0 {
                    set_process_creation_for_tests(pid, creation + 1);
                }
                Some(if n == 0 { "old" } else { "new" }.to_string())
            });
        let hub = admission_hub(
            &fixture,
            opened_window(pid, TUI_STARTED_AT_MS),
            Arc::clone(&sha),
            sha,
        );
        let resolve = || {
            if service {
                hub.inner.service_binary_sha_cached(pid, TUI_STARTED_AT_MS)
            } else {
                hub.inner.tui_binary_sha_cached(pid, TUI_STARTED_AT_MS)
            }
        };
        if change_during_read {
            assert_eq!(resolve(), None, "取证前后创建时间变化必须拒绝");
            assert_eq!(resolve().as_deref(), Some("new"), "失败结果不能入缓存");
        } else {
            assert_eq!(resolve().as_deref(), Some("old"));
            set_process_creation_for_tests(pid, creation + 1);
            assert_ne!(
                resolve().as_deref(),
                Some("old"),
                "同毫秒新代际不得复用旧 SHA"
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[cfg(windows)]
    #[test]
    fn windows_tui_sha_cache_does_not_reuse_same_millisecond_generation() {
        windows_sha_generation_test(0xffff_fff0, false, false);
    }

    #[cfg(windows)]
    #[test]
    fn windows_service_sha_cache_does_not_reuse_same_millisecond_generation() {
        windows_sha_generation_test(0xffff_fff1, true, false);
    }

    #[cfg(windows)]
    #[test]
    fn windows_tui_sha_rejects_generation_change_during_read() {
        windows_sha_generation_test(0xffff_fff2, false, true);
    }

    #[cfg(windows)]
    #[test]
    fn windows_service_sha_rejects_generation_change_during_read() {
        windows_sha_generation_test(0xffff_fff3, true, true);
    }

    #[test]
    fn admission_rejects_unregistered_build() {
        let fixture = fixture();
        let hub = admission_hub(
            &fixture,
            opened_window(TUI_PID, TUI_STARTED_AT_MS),
            Arc::new(|_pid: u32| Some(N2_UNPROVEN_SHA.to_string())),
            registered_service_sha(),
        );
        let error = hub
            .inner
            .admit_semantic_evidence(&pinned_target(&fixture), &admit_descriptor(false))
            .expect_err("未登记构建必须拒绝");
        assert_eq!(error.code, codes::OC_GATE_SEMANTICS_UNPROVEN);
    }

    #[test]
    fn admission_rejects_missing_tui_identity() {
        let fixture = fixture();
        // 登记构建也救不了「缺 TUI 身份」：无新鲜锁定窗口 = 锚定进程不可证（fail-closed）。
        let hub = admission_hub(
            &fixture,
            Arc::new(Mutex::new(None)),
            Arc::new(|_pid: u32| {
                Some(
                    crate::services::opencode_native::attribution_evidence::H02_ANCHOR_SHA256
                        .to_string(),
                )
            }),
            registered_service_sha(),
        );
        let error = hub
            .inner
            .admit_semantic_evidence(&pinned_target(&fixture), &admit_descriptor(false))
            .expect_err("缺 TUI 身份必须按不适用拒绝");
        assert_eq!(error.code, codes::OC_GATE_SEMANTICS_UNPROVEN);
    }

    #[test]
    #[cfg_attr(
        not(target_os = "macos"),
        ignore = "requires macOS OpenCode ownership or process semantics"
    )]
    fn admission_accepts_registered_combination_and_caches_per_generation() {
        let fixture = fixture();
        let (knob, calls, value) = counting_sha_knob();
        *value.lock().unwrap() =
            crate::services::opencode_native::attribution_evidence::H02_ANCHOR_SHA256.to_string();
        let hub = admission_hub(
            &fixture,
            opened_window(TUI_PID, TUI_STARTED_AT_MS),
            knob,
            registered_service_sha(),
        );
        let target = pinned_target(&fixture);
        let descriptor = admit_descriptor(false);
        hub.inner
            .admit_semantic_evidence(&target, &descriptor)
            .expect("登记组合必须准入");
        hub.inner
            .admit_semantic_evidence(&target, &descriptor)
            .expect("第二次判定命中缓存仍准入");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "同代际只解析一次构建 SHA（每代际一次，缓存命中零重算）"
        );
    }

    #[test]
    #[cfg_attr(
        not(target_os = "macos"),
        ignore = "requires macOS OpenCode ownership or process semantics"
    )]
    fn admission_generation_swap_recomputes_and_refuses_stale_verdicts() {
        let fixture = fixture();
        let (knob, calls, value) = counting_sha_knob();
        *value.lock().unwrap() =
            crate::services::opencode_native::attribution_evidence::H02_ANCHOR_SHA256.to_string();
        let opened = opened_window(TUI_PID, TUI_STARTED_AT_MS);
        let hub = admission_hub(
            &fixture,
            Arc::clone(&opened),
            knob,
            registered_service_sha(),
        );
        let target = pinned_target(&fixture);
        let descriptor = admit_descriptor(false);
        hub.inner
            .admit_semantic_evidence(&target, &descriptor)
            .expect("代际 1（登记构建）准入");
        // 同 pid 新代际（升级模拟）：观察换代 → 缓存键换代 → 必须重算，不得复用旧代际判定。
        *value.lock().unwrap() = N2_UNPROVEN_SHA.to_string();
        *opened.lock().unwrap() =
            Some((SESSION_ID.to_string(), TUI_PID, TUI_STARTED_AT_MS + 60_000));
        let error = hub
            .inner
            .admit_semantic_evidence(&target, &descriptor)
            .expect_err("新代际换未登记构建必须重新拒绝");
        assert_eq!(error.code, codes::OC_GATE_SEMANTICS_UNPROVEN);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "新代际缓存键未命中 → 重算构建 SHA"
        );
    }

    #[test]
    #[cfg_attr(
        not(target_os = "macos"),
        ignore = "requires macOS OpenCode ownership or process semantics"
    )]
    fn admission_resolution_failure_is_fail_closed_and_not_cached() {
        let fixture = fixture();
        let (knob, calls, value) = counting_sha_knob();
        // 初值空串 → 桩返回 None = SHA 获取失败（错误形态）。
        let opened = opened_window(TUI_PID, TUI_STARTED_AT_MS);
        let hub = admission_hub(
            &fixture,
            Arc::clone(&opened),
            knob,
            registered_service_sha(),
        );
        let target = pinned_target(&fixture);
        let descriptor = admit_descriptor(false);
        let error = hub
            .inner
            .admit_semantic_evidence(&target, &descriptor)
            .expect_err("SHA 获取失败必须按不适用拒绝");
        assert_eq!(error.code, codes::OC_GATE_SEMANTICS_UNPROVEN);
        // 失败不缓存：解析恢复（值就位）后同代际立即重算 → 准入。
        *value.lock().unwrap() =
            crate::services::opencode_native::attribution_evidence::H02_ANCHOR_SHA256.to_string();
        hub.inner
            .admit_semantic_evidence(&target, &descriptor)
            .expect("解析恢复后同代际重算并准入");
        assert_eq!(calls.load(Ordering::SeqCst), 2, "失败值不入缓存");
    }

    #[test]
    #[cfg_attr(
        not(target_os = "macos"),
        ignore = "requires macOS OpenCode ownership or process semantics"
    )]
    fn admission_covers_explicit_launch_form_of_the_registered_entry() {
        let fixture = fixture();
        let hub = admission_hub(
            &fixture,
            opened_window(TUI_PID, TUI_STARTED_AT_MS),
            Arc::new(|_pid: u32| {
                Some(
                    crate::services::opencode_native::attribution_evidence::H02_ANCHOR_SHA256
                        .to_string(),
                )
            }),
            registered_service_sha(),
        );
        hub.inner
            .admit_semantic_evidence(&pinned_target(&fixture), &admit_descriptor(true))
            .expect("登记条目覆盖显式启动形态（H02 E6）→ 准入");
    }

    // ==== M2 语义证据准入补全：服务构建维度 ====
    //
    // 归属语义由 TUI 与服务共同表现（复审「准入只验了一半」）：登记组合 =
    //（TUI SHA, 服务 SHA, 平台, 形态），服务构建未登记/取不到同样 fail-closed。

    /// M2「只换服务构建」：TUI 是登记锚、服务构建未登记 → 准入拒绝（集成侧
    /// `gate_semantics_service_build_swap_rejects_before_probe` 考全链三零）。
    #[test]
    fn admission_rejects_unregistered_service_build() {
        let fixture = fixture();
        let hub = admission_hub(
            &fixture,
            opened_window(TUI_PID, TUI_STARTED_AT_MS),
            Arc::new(|_pid: u32| {
                Some(
                    crate::services::opencode_native::attribution_evidence::H02_ANCHOR_SHA256
                        .to_string(),
                )
            }),
            Arc::new(|_pid: u32| Some(N2_UNPROVEN_SHA.to_string())),
        );
        let error = hub
            .inner
            .admit_semantic_evidence(&pinned_target(&fixture), &admit_descriptor(false))
            .expect_err("服务构建未登记的组合必须拒绝");
        assert_eq!(error.code, codes::OC_GATE_SEMANTICS_UNPROVEN);
    }

    /// M2「服务 SHA 解析失败」：取不到服务构建身份 → 按不适用拒绝；失败不入缓存
    ///（解析恢复后同代际立即重算并准入），惯例与 TUI SHA 缓存逐字同源。
    #[test]
    #[cfg_attr(
        not(target_os = "macos"),
        ignore = "requires macOS OpenCode ownership or process semantics"
    )]
    fn admission_service_sha_resolution_failure_is_fail_closed_and_not_cached() {
        let fixture = fixture();
        let (knob, calls, value) = counting_sha_knob();
        let hub = admission_hub(
            &fixture,
            opened_window(TUI_PID, TUI_STARTED_AT_MS),
            Arc::new(|_pid: u32| {
                Some(
                    crate::services::opencode_native::attribution_evidence::H02_ANCHOR_SHA256
                        .to_string(),
                )
            }),
            knob,
        );
        let target = pinned_target(&fixture);
        let descriptor = admit_descriptor(false);
        let error = hub
            .inner
            .admit_semantic_evidence(&target, &descriptor)
            .expect_err("服务 SHA 获取失败必须按不适用拒绝");
        assert_eq!(error.code, codes::OC_GATE_SEMANTICS_UNPROVEN);
        // 失败不缓存：解析恢复（值就位）后同代际立即重算 → 准入。
        *value.lock().unwrap() =
            crate::services::opencode_native::attribution_evidence::H02_ANCHOR_SHA256.to_string();
        hub.inner
            .admit_semantic_evidence(&target, &descriptor)
            .expect("解析恢复后同代际重算并准入");
        assert_eq!(calls.load(Ordering::SeqCst), 2, "失败值不入缓存");
    }

    /// M2 服务 SHA 每代际缓存：服务描述符（RuntimeKey）同代际只解析一次；服务
    /// 换代（pid 同、启动毫秒换）必须重算，不得复用旧代际判定。
    #[test]
    #[cfg_attr(
        not(target_os = "macos"),
        ignore = "requires macOS OpenCode ownership or process semantics"
    )]
    fn admission_service_sha_is_cached_per_service_generation() {
        let fixture = fixture();
        let (knob, calls, value) = counting_sha_knob();
        *value.lock().unwrap() =
            crate::services::opencode_native::attribution_evidence::H02_ANCHOR_SHA256.to_string();
        let hub = admission_hub(
            &fixture,
            opened_window(TUI_PID, TUI_STARTED_AT_MS),
            Arc::new(|_pid: u32| {
                Some(
                    crate::services::opencode_native::attribution_evidence::H02_ANCHOR_SHA256
                        .to_string(),
                )
            }),
            knob,
        );
        let target = pinned_target(&fixture);
        let descriptor = admit_descriptor(false);
        hub.inner
            .admit_semantic_evidence(&target, &descriptor)
            .expect("服务代际 1（登记构建）准入");
        hub.inner
            .admit_semantic_evidence(&target, &descriptor)
            .expect("第二次判定命中缓存仍准入");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "服务同代际只解析一次构建 SHA（每代际一次，缓存命中零重算）"
        );
        // 服务换代（同 pid 新启动毫秒）：缓存键换代 → 必须重算。
        let regenerated = ServiceDescriptor {
            runtime: RuntimeKey {
                started_at_ms: STARTED_AT_MS + 120_000,
                ..descriptor.runtime.clone()
            },
            ..descriptor.clone()
        };
        hub.inner
            .admit_semantic_evidence(&target, &regenerated)
            .expect("服务换代后同锚构建重新准入");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "服务换代缓存键未命中 → 重算服务构建 SHA"
        );
    }

    // ==== H2：生产适配层死亡判定深化（双源正向死亡证据 + 源级注入缝） ====

    use crate::services::opencode_native::actions::ProcessFactProbe as H2Probe;

    /// 源观测表驱动的小工具：`(自身观测, 目标观测)` → 源闭包（自身 pid 按真实
    /// `std::process::id()` 匹配，其余 pid 一律按目标观测回答）。
    fn h2_source(
        self_sighting: FactSighting,
        target_sighting: FactSighting,
    ) -> impl Fn(u32) -> FactSighting {
        let myself = std::process::id();
        move |pid: u32| {
            if pid == myself {
                self_sighting
            } else {
                target_sighting
            }
        }
    }

    /// H2 RED d：自身读取成功 + 目标读取失败（单 pid 读不出）的组合，在生产探针
    /// 判定路径（源级注入缝）下也必须归 `ReadFailure`。目标读不出时，无论自身
    /// 多健康、登记多可读，死亡都不可证明（能读取自身进程不能证明他者已退出）。
    #[test]
    fn h2_self_read_success_with_target_read_failure_is_read_failure() {
        let sysinfo = h2_source(
            FactSighting::Present(STARTED_AT_MS),
            FactSighting::Unavailable,
        );
        // 交叉机制无论怎么回答都不得翻转判定：不可用 / 缺席 / 在场都一样。
        for cross_target in [
            FactSighting::Unavailable,
            FactSighting::Absent,
            FactSighting::PresentUnprovenAge,
        ] {
            let cross = h2_source(FactSighting::PresentUnprovenAge, cross_target);
            assert_eq!(
                production_generation_fact_with(PID, &sysinfo, Some(&cross)),
                H2Probe::ReadFailure,
                "目标读取失败 ⇒ 死亡不可证明（cross 观测 = {cross_target:?} 也不翻转）"
            );
        }
    }

    /// H2 行为红（机制收紧本体）：sysinfo 单源报告「目标缺席 + 自身在场的」旧形态
    /// 在双源模式下不再构成死亡证明——交叉机制不可用（给不出可区分回答）时，单源
    /// 缺席降级为 `ReadFailure`（旧生产探针在此直接报 `NoSuchProcess`）。
    #[test]
    fn h2_single_source_absence_without_crosscheck_confirmation_is_read_failure() {
        let sysinfo = h2_source(FactSighting::Present(STARTED_AT_MS), FactSighting::Absent);
        let cross_down = h2_source(FactSighting::PresentUnprovenAge, FactSighting::Unavailable);
        assert_eq!(
            production_generation_fact_with(PID, &sysinfo, Some(&cross_down)),
            H2Probe::ReadFailure,
            "交叉机制不可用：单源缺席只是「读不到」，不是死亡证明"
        );
    }

    /// 双源矛盾不可判死：交叉机制正面报告目标在场（存在性已被对方证明，如
    /// libproc EPERM = 在场但路径不可读）→ 与 sysinfo 缺席矛盾，且身份（lstart）
    /// 不可证 ⇒ `ReadFailure`（在场但启动时刻不可证形态），绝不升级为死亡。
    #[test]
    fn h2_contradictory_cross_presence_is_read_failure() {
        let sysinfo = h2_source(FactSighting::Present(STARTED_AT_MS), FactSighting::Absent);
        let cross_sees_target = h2_source(
            FactSighting::PresentUnprovenAge,
            FactSighting::PresentUnprovenAge,
        );
        assert_eq!(
            production_generation_fact_with(PID, &sysinfo, Some(&cross_sees_target)),
            H2Probe::ReadFailure,
            "交叉机制证明在场 ⇒ 与缺席矛盾且 lstart 不可证：ReadFailure"
        );
    }

    /// 交叉机制报缺席但其自身健康探针读不出 → 交叉机制健康不可证 → `ReadFailure`
    ///（机制自身不可用的「缺席」回答不可信）。
    #[test]
    fn h2_cross_absent_with_unhealthy_cross_probe_is_read_failure() {
        let sysinfo = h2_source(FactSighting::Present(STARTED_AT_MS), FactSighting::Absent);
        let cross_self_down = h2_source(FactSighting::Unavailable, FactSighting::Absent);
        assert_eq!(
            production_generation_fact_with(PID, &sysinfo, Some(&cross_self_down)),
            H2Probe::ReadFailure,
            "交叉机制自身读不出 ⇒ 其缺席回答不可信"
        );
    }

    /// sysinfo 自身健康探针读不出（同一机制对必真的自身 pid 都给不出在场回答）
    /// → 机制级失败 ⇒ 即便交叉机制报缺席也 `ReadFailure`。
    #[test]
    fn h2_sysinfo_probe_unhealthy_blocks_death_proof() {
        let sysinfo_self_down = h2_source(FactSighting::Unavailable, FactSighting::Absent);
        let cross = h2_source(FactSighting::PresentUnprovenAge, FactSighting::Absent);
        assert_eq!(
            production_generation_fact_with(PID, &sysinfo_self_down, Some(&cross)),
            H2Probe::ReadFailure,
            "sysinfo 机制健康不可证 ⇒ 缺席判据失效"
        );
    }

    /// 正向死亡证据可达（收紧不锁死）：双源目标缺席 + 双源自身健康探针在场
    /// ⇒ `NoSuchProcess`（四个证据齐备才判死）。
    #[test]
    fn h2_dual_source_agreement_proves_death() {
        let sysinfo = h2_source(FactSighting::Present(STARTED_AT_MS), FactSighting::Absent);
        let cross = h2_source(FactSighting::PresentUnprovenAge, FactSighting::Absent);
        assert_eq!(
            production_generation_fact_with(PID, &sysinfo, Some(&cross)),
            H2Probe::NoSuchProcess,
            "双源一致缺席 + 双机制健康 = 正向死亡证据"
        );
    }

    /// G 轮单源形态守卫（非 macOS 生产保持既有语义）：crosscheck=None 时
    /// 「目标缺席 + 自身在场 ⇒ NoSuchProcess；自身也读不出 ⇒ ReadFailure」。
    #[test]
    fn h2_single_source_form_is_preserved_without_crosscheck() {
        let sysinfo_healthy = h2_source(FactSighting::Present(STARTED_AT_MS), FactSighting::Absent);
        assert_eq!(
            production_generation_fact_with(PID, &sysinfo_healthy, None),
            H2Probe::NoSuchProcess,
            "单源形态：健康探针在场 + 目标缺席 = 既有 NoSuchProcess 语义"
        );
        let sysinfo_down = h2_source(FactSighting::Unavailable, FactSighting::Absent);
        assert_eq!(
            production_generation_fact_with(PID, &sysinfo_down, None),
            H2Probe::ReadFailure,
            "单源形态：机制自身不可用 ⇒ ReadFailure（既有语义）"
        );
    }

    /// 在场路径零交叉依赖：sysinfo 正面报告在场（lstart 可读）⇒ `Alive`——
    /// 在场是安全方向，不需要（也不咨询）死亡机制。
    #[test]
    fn h2_alive_from_positive_sighting_does_not_consult_crosscheck() {
        let sysinfo = h2_source(
            FactSighting::Present(STARTED_AT_MS),
            FactSighting::Present(STARTED_AT_MS),
        );
        // 交叉机制一律报缺席：若在场路径咨询了它，Alive 判定就会被污染。
        let cross_always_absent = h2_source(FactSighting::Absent, FactSighting::Absent);
        assert_eq!(
            production_generation_fact_with(PID, &sysinfo, Some(&cross_always_absent)),
            H2Probe::Alive(STARTED_AT_MS),
            "正面在场观测 ⇒ Alive（死亡机制不参与在场判定）"
        );
    }

    /// 真机制锚（macOS）：生产探针接真源（sysinfo + proc_pidpath）后，自身 pid
    /// ⇒ `Alive`（两次同值，lstart 稳定）；必然不存在的 pid ⇒ `NoSuchProcess`
    /// ——正向死亡证据由**真实内核通道**产出（不是只有注入缝可达）。
    #[test]
    #[cfg(target_os = "macos")]
    fn h2_production_probe_real_mechanisms_yield_positive_evidence() {
        let myself = std::process::id();
        let alive = production_generation_fact(myself);
        assert!(
            matches!(alive, H2Probe::Alive(started) if started > 0),
            "自身 pid 必须正面在场且 lstart 可读：{alive:?}"
        );
        assert_eq!(
            production_generation_fact(myself),
            alive,
            "同代际两次探测同值（lstart 恒定）"
        );
        // pid 高于 macOS pid 上限（~99999）且在 c_int 值域内：必然不存在。
        let never_assigned: u32 = 999_999_000;
        assert_eq!(
            production_generation_fact(never_assigned),
            H2Probe::NoSuchProcess,
            "必然不存在的 pid：真双源（sysinfo + proc_pidpath）一致缺席 = 正向死亡证据"
        );
    }

    /// 审批决定词与本次发布的能力表同源：Windows 的逐窗证据叠加与未绑定门控都在
    /// 发布前收紧能力表，决定词不得从服务级契约缓存单独推导（P3-4a）。
    #[test]
    fn pending_decisions_follow_effective_capabilities_only() {
        let availability =
            |allowed: bool| crate::services::opencode_native::types::OperationAvailability {
                allowed,
                evidence: String::new(),
                reason_code: None,
            };
        let mut capabilities = Capabilities::new();
        capabilities.insert(NativeOperationId::PermissionOnce, availability(true));
        capabilities.insert(NativeOperationId::PermissionReject, availability(true));
        capabilities.insert(NativeOperationId::PermissionAlways, availability(false));
        let pending = vec![
            PendingView::Permission {
                id: "per_1".into(),
                title: "read".into(),
                // 服务级契约曾列出 always：发布侧必须按本次能力表剔除。
                decisions: vec!["once".into(), "reject".into(), "always".into()],
                context_token: "ctx".into(),
                save_patterns: vec!["read *".into()],
            },
            PendingView::Form {
                id: "form_1".into(),
                title: "题".into(),
                fields: Vec::new(),
                context_token: "ctx2".into(),
                state: "unknown".into(),
            },
        ];
        assert_eq!(
            pending_with_effective_decisions(&pending, &capabilities)[0],
            PendingView::Permission {
                id: "per_1".into(),
                title: "read".into(),
                decisions: vec!["once".into(), "reject".into()],
                context_token: "ctx".into(),
                save_patterns: vec!["read *".into()],
            },
            "未获准入的 always 必须被剔除"
        );
        assert_eq!(
            pending_with_effective_decisions(&pending, &capabilities)[1],
            pending[1],
            "表单项没有决定词，原样保留"
        );
        capabilities.insert(NativeOperationId::PermissionAlways, availability(true));
        assert_eq!(
            pending_with_effective_decisions(&pending, &capabilities)[0],
            PendingView::Permission {
                id: "per_1".into(),
                title: "read".into(),
                decisions: vec!["once".into(), "reject".into(), "always".into()],
                context_token: "ctx".into(),
                save_patterns: vec!["read *".into()],
            },
            "能力表放行 always 时决定词按序透出"
        );
        let mut denied = Capabilities::new();
        denied.insert(NativeOperationId::PermissionAlways, availability(false));
        assert_eq!(
            pending_with_effective_decisions(&pending, &denied)[0],
            PendingView::Permission {
                id: "per_1".into(),
                title: "read".into(),
                decisions: Vec::new(),
                context_token: "ctx".into(),
                save_patterns: vec!["read *".into()],
            },
            "整表未放行时不得广告任何决定词"
        );
    }

    /// Windows 逐窗已核验路径开放导航和队列读取；托管 A 不需要桌面重连命令。
    #[cfg(windows)]
    #[test]
    fn windows_read_defaults_open_navigation_and_outbox() {
        let capabilities = NativeHub::windows_read_capabilities_default();
        assert!(capabilities.read_action_list);
        assert!(capabilities.confirm_unknown);
        assert!(capabilities.reselect);
        assert!(capabilities.verify_action);
        assert!(!capabilities.read_agents);
        assert!(capabilities.read_outbox, "已核验窗口开放忙时队列读取");
        assert!(!capabilities.reconnect_command, "托管 A 不需要桌面重连命令");
    }

    #[test]
    fn rework_operation_decisions_preserve_full_contract_subcapabilities() {
        use super::super::types::{Compatibility, OperationAvailability};
        let snapshot_for = |attachments: bool,
                            steer: bool,
                            forms_unavailable: Option<&str>,
                            local_queue: Option<(bool, bool, bool)>| {
            #[cfg(not(windows))]
            let _ = &local_queue;
            let mut capabilities = Capabilities::new();
            capabilities.insert(
                NativeOperationId::Send,
                OperationAvailability {
                    allowed: true,
                    evidence: "contract".to_owned(),
                    reason_code: None,
                },
            );
            let target = NativeTarget {
                runtime: RuntimeKey {
                    service_id: "svc-rework".to_owned(),
                    pid: 42,
                    started_at_ms: 1000,
                },
                session_id: "ses-rework".to_owned(),
                directory: std::path::PathBuf::from("/tmp/rework"),
            };
            let descriptor = ServiceDescriptor {
                runtime: target.runtime.clone(),
                endpoint: reqwest::Url::parse("http://127.0.0.1:4096").unwrap(),
                password: "pw".to_owned(),
                version: "2.6.4".to_owned(),
                explicit: false,
            };
            let client = Arc::new(NativeClient::new(descriptor).unwrap());
            let mut session = super::super::actions::session_card("ses-rework", "/tmp/rework");
            session.status = crate::session::SessionStatus::Idle;
            Snapshot {
                native_busy: None,
                native_idle: None,
                native_agent: None,
                source_client: client,
                #[cfg(any(windows, target_os = "macos"))]
                native_title: None,
                #[cfg(any(windows, target_os = "macos"))]
                native_updated_at_ms: None,
                #[cfg(any(windows, target_os = "macos"))]
                summary_state: Default::default(),
                message_ids: BTreeMap::new(),
                tool_call_ids: BTreeMap::new(),
                question_answers: BTreeMap::new(),
                session,
                target,
                capabilities: capabilities.clone(),
                contract_attachments: attachments,
                contract_steer: steer,
                contract_sha256: String::new(),
                #[cfg(any(windows, target_os = "macos"))]
                local_queue_admission: local_queue.map(|(s, p, r)| LocalQueueAdmission {
                    steer_admitted: s,
                    prioritize_admitted: p,
                    rebind_admitted: r,
                }),
                messages: Vec::new(),
                files: BTreeMap::new(),
                complete: true,
                partial_reason: None,
                pending: Vec::new(),
                pending_unavailable: forms_unavailable.map(str::to_owned),
                forms_unavailable: forms_unavailable.map(str::to_owned),
                permissions_unavailable: None,
                messages_unavailable: None,
                inbox_unavailable: None,
                agents_unavailable: None,
                inbox: Vec::new(),
                runtime_state: "idle".to_owned(),
                service_url: "http://127.0.0.1:4096".to_owned(),
                permission_rules: Vec::new(),
                permission_rules_known: false,
                model: None,
                binding_token: "tok".to_owned(),
            }
        };

        // 缺附件与 steer 契约时，即使 Send 允许，子能力也必须独立判为 Unsupported。
        let no_sub = snapshot_for(false, false, None, Some((true, true, true)));
        let decisions = build_operation_decisions(&no_sub.capabilities, &no_sub);
        assert_eq!(decisions["send"].compatibility, Compatibility::Supported);
        assert!(decisions["send"].allowed);
        assert_eq!(
            decisions["attachments"].compatibility,
            Compatibility::Unsupported
        );
        assert!(!decisions["attachments"].allowed);
        assert_eq!(decisions["steer"].compatibility, Compatibility::Unsupported);
        assert!(!decisions["steer"].allowed);
        assert_eq!(
            decisions["prioritize_outbox"].compatibility,
            Compatibility::Unsupported
        );
        assert!(!decisions["prioritize_outbox"].allowed);
        // rebind_outbox 不依赖 steer 契约，在条件满足时不得固定为 Unknown。
        assert_eq!(
            decisions["rebind_outbox"].compatibility,
            Compatibility::Supported
        );
        assert!(decisions["rebind_outbox"].allowed);

        // 具备子能力但 pending 暂不可读时：rebind_outbox 保持 Supported + 禁用；
        // D24 下未证原生 steer 语义，steer / prioritize_outbox 降为 Unknown + 禁用（保留具体原因码）。
        let pending_err = snapshot_for(
            true,
            true,
            Some(codes::OC_READ_BUSY),
            Some((true, true, true)),
        );
        let decisions = build_operation_decisions(&pending_err.capabilities, &pending_err);
        for key in ["steer", "prioritize_outbox"] {
            assert_eq!(
                decisions[key].compatibility,
                Compatibility::Unknown,
                "{key} 在 D24 未证 steer 语义下应为 Unknown"
            );
            assert!(!decisions[key].allowed, "{key} 在 pending 不可读时不得放行");
            assert_eq!(
                decisions[key].reason_code.as_deref(),
                Some(codes::OC_READ_BUSY)
            );
        }
        assert_eq!(
            decisions["rebind_outbox"].compatibility,
            Compatibility::Supported,
            "rebind_outbox 应保持 Supported"
        );
        assert!(
            !decisions["rebind_outbox"].allowed,
            "rebind_outbox 在 pending 不可读时不得放行"
        );
        assert_eq!(
            decisions["rebind_outbox"].reason_code.as_deref(),
            Some(codes::OC_READ_BUSY)
        );

        // Windows 独立子登记：D24 未证 steer 语义前 steer / prioritize_outbox 均为 Unknown + 禁用，
        // 且原因码区分归属未证（steer=false → OC_INSTANCE_OWNERSHIP_UNVERIFIED）与
        // D24 语义未证（prioritize=true → OC_GATE_SEMANTICS_UNPROVEN）；rebind_outbox 仍独立放行。
        #[cfg(windows)]
        {
            let split = snapshot_for(true, true, None, Some((false, true, true)));
            let decisions = build_operation_decisions(&split.capabilities, &split);
            assert_eq!(decisions["steer"].compatibility, Compatibility::Unknown);
            assert!(!decisions["steer"].allowed);
            assert_eq!(
                decisions["steer"].reason_code.as_deref(),
                Some(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED)
            );
            assert_eq!(
                decisions["prioritize_outbox"].compatibility,
                Compatibility::Unknown
            );
            assert!(!decisions["prioritize_outbox"].allowed);
            assert_eq!(
                decisions["prioritize_outbox"].reason_code.as_deref(),
                Some(codes::OC_GATE_SEMANTICS_UNPROVEN)
            );
            assert!(decisions["rebind_outbox"].allowed);
        }
    }

    #[test]
    fn rework_operation_decisions_fail_closed_gating() {
        use super::super::types::{Compatibility, OperationAvailability};
        let make_snapshot = |capabilities: Capabilities,
                             permission_rules_known: bool,
                             local_queue: Option<(bool, bool, bool)>| {
            #[cfg(not(windows))]
            let _ = &local_queue;
            let target = NativeTarget {
                runtime: RuntimeKey {
                    service_id: "svc-rework-fc".to_owned(),
                    pid: 43,
                    started_at_ms: 1001,
                },
                session_id: "ses-rework-fc".to_owned(),
                directory: std::path::PathBuf::from("/tmp/rework-fc"),
            };
            let descriptor = ServiceDescriptor {
                runtime: target.runtime.clone(),
                endpoint: reqwest::Url::parse("http://127.0.0.1:4097").unwrap(),
                password: "pw".to_owned(),
                version: "2.6.4".to_owned(),
                explicit: false,
            };
            let client = Arc::new(NativeClient::new(descriptor).unwrap());
            let mut session =
                super::super::actions::session_card("ses-rework-fc", "/tmp/rework-fc");
            session.status = crate::session::SessionStatus::Idle;
            Snapshot {
                native_busy: None,
                native_idle: None,
                native_agent: None,
                source_client: client,
                #[cfg(any(windows, target_os = "macos"))]
                native_title: None,
                #[cfg(any(windows, target_os = "macos"))]
                native_updated_at_ms: None,
                #[cfg(any(windows, target_os = "macos"))]
                summary_state: Default::default(),
                message_ids: BTreeMap::new(),
                tool_call_ids: BTreeMap::new(),
                question_answers: BTreeMap::new(),
                session,
                target,
                capabilities,
                contract_attachments: true,
                contract_steer: true,
                contract_sha256: String::new(),
                #[cfg(any(windows, target_os = "macos"))]
                local_queue_admission: local_queue.map(|(s, p, r)| LocalQueueAdmission {
                    steer_admitted: s,
                    prioritize_admitted: p,
                    rebind_admitted: r,
                }),
                messages: Vec::new(),
                files: BTreeMap::new(),
                complete: true,
                partial_reason: None,
                pending: Vec::new(),
                pending_unavailable: None,
                forms_unavailable: None,
                permissions_unavailable: None,
                messages_unavailable: None,
                inbox_unavailable: None,
                agents_unavailable: None,
                inbox: Vec::new(),
                runtime_state: "idle".to_owned(),
                service_url: "http://127.0.0.1:4097".to_owned(),
                permission_rules: Vec::new(),
                permission_rules_known,
                model: None,
                binding_token: "tok-fc".to_owned(),
            }
        };

        // 1. OC_CONTRACT_ID_UNSUPPORTED -> Compatibility::Unsupported
        let mut caps = Capabilities::new();
        caps.insert(
            NativeOperationId::Send,
            OperationAvailability {
                allowed: false,
                evidence: "contract".to_owned(),
                reason_code: Some(codes::OC_CONTRACT_ID_UNSUPPORTED.to_owned()),
            },
        );
        let snap = make_snapshot(caps, true, Some((true, true, true)));
        let decisions = build_operation_decisions(&snap.capabilities, &snap);
        assert_eq!(decisions["send"].compatibility, Compatibility::Unsupported);
        assert!(!decisions["send"].allowed);
        assert_eq!(
            decisions["send"].reason_code.as_deref(),
            Some(codes::OC_CONTRACT_ID_UNSUPPORTED)
        );

        // 2. allowed: false, reason_code: None -> Compatibility::Unknown
        let mut caps = Capabilities::new();
        caps.insert(
            NativeOperationId::Send,
            OperationAvailability {
                allowed: false,
                evidence: "contract".to_owned(),
                reason_code: None,
            },
        );
        let snap = make_snapshot(caps, true, Some((true, true, true)));
        let decisions = build_operation_decisions(&snap.capabilities, &snap);
        assert_eq!(decisions["send"].compatibility, Compatibility::Unknown);
        assert!(!decisions["send"].allowed);
        assert_eq!(decisions["send"].reason_code, None);

        // 3. binding_required == true zeroes PromoteInbox
        let mut caps = Capabilities::new();
        caps.insert(
            NativeOperationId::Send,
            OperationAvailability {
                allowed: true,
                evidence: "contract".to_owned(),
                reason_code: None,
            },
        );
        caps.insert(
            NativeOperationId::PromoteInbox,
            OperationAvailability {
                allowed: true,
                evidence: "contract".to_owned(),
                reason_code: None,
            },
        );
        let snap = Arc::new(make_snapshot(caps, true, Some((true, true, true))));
        let mut entry = Entry::new();
        let view = HubInner::publish_entry(&mut entry, snap, true, true, false);
        assert!(!view.operation_decisions["promote_inbox"].allowed);
        assert_eq!(
            view.operation_decisions["promote_inbox"]
                .reason_code
                .as_deref(),
            Some(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED)
        );

        // 4. Windows steer / prioritize_outbox / rebind_outbox fail-closed checks
        #[cfg(windows)]
        {
            // local_queue_admission == None -> Unknown + disallowed
            let mut caps = Capabilities::new();
            caps.insert(
                NativeOperationId::Send,
                OperationAvailability {
                    allowed: true,
                    evidence: "contract".to_owned(),
                    reason_code: None,
                },
            );
            let snap = make_snapshot(caps, true, None);
            let decisions = build_operation_decisions(&snap.capabilities, &snap);
            for key in ["steer", "prioritize_outbox", "rebind_outbox"] {
                assert_eq!(
                    decisions[key].compatibility,
                    Compatibility::Unknown,
                    "{key} 在 local_queue_admission 为 None 时应为 Unknown"
                );
                assert!(!decisions[key].allowed, "{key} 不得放行");
            }

            // send capability missing (treated as Unknown) -> Unknown + disallowed
            let empty_caps = Capabilities::new();
            let snap = make_snapshot(empty_caps, true, Some((true, true, true)));
            let decisions = build_operation_decisions(&snap.capabilities, &snap);
            for key in ["steer", "prioritize_outbox", "rebind_outbox"] {
                assert_eq!(
                    decisions[key].compatibility,
                    Compatibility::Unknown,
                    "{key} 在 send 缺失时应为 Unknown"
                );
                assert!(!decisions[key].allowed, "{key} 在 send 缺失时不得放行");
            }

            // send.allowed == false (ownership unverified) -> disallowed + propagates reason_code
            let mut caps = Capabilities::new();
            caps.insert(
                NativeOperationId::Send,
                OperationAvailability {
                    allowed: false,
                    evidence: "binding".to_owned(),
                    reason_code: Some(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED.to_owned()),
                },
            );
            let snap = make_snapshot(caps, true, Some((true, true, true)));
            let decisions = build_operation_decisions(&snap.capabilities, &snap);
            for key in ["steer", "prioritize_outbox", "rebind_outbox"] {
                assert!(!decisions[key].allowed, "{key} 在 send 禁用时不得放行");
                assert_eq!(
                    decisions[key].reason_code.as_deref(),
                    Some(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED),
                    "{key} 应传播 send 的 reason_code"
                );
            }
        }

        // 5. permission_always disallowed when permission_rules_known == false
        let mut caps = Capabilities::new();
        caps.insert(
            NativeOperationId::PermissionAlways,
            OperationAvailability {
                allowed: true,
                evidence: "contract".to_owned(),
                reason_code: None,
            },
        );
        let snap = make_snapshot(caps, false, Some((true, true, true)));
        let decisions = build_operation_decisions(&snap.capabilities, &snap);
        assert!(!decisions["permission_always"].allowed);
        assert_eq!(
            decisions["permission_always"].compatibility,
            Compatibility::Unknown
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn f7_mac_revocation_and_bridge_conflict_fail_closed() {
        use super::super::types::OperationAvailability;
        use crate::database::dao::opencode_actions::{
            RevocationHit, RevocationScope, RevocationSnapshot,
        };

        let make_view = |caps: Capabilities| -> PublicNativeView {
            let mut decision_map = BTreeMap::new();
            for op in NativeOperationId::ALL {
                let allowed = caps.get(&op).is_some_and(|c| c.allowed);
                decision_map.insert(
                    op.as_str().to_owned(),
                    super::super::types::OperationDecision {
                        compatibility: if allowed {
                            super::super::types::Compatibility::Supported
                        } else {
                            super::super::types::Compatibility::Unsupported
                        },
                        allowed,
                        reason_code: None,
                    },
                );
            }
            for key in ["attachments", "steer", "prioritize_outbox", "rebind_outbox"] {
                decision_map.insert(
                    key.to_owned(),
                    super::super::types::OperationDecision {
                        compatibility: super::super::types::Compatibility::Supported,
                        allowed: true,
                        reason_code: None,
                    },
                );
            }
            PublicNativeView {
                message_ids: BTreeMap::new(),
                session_id: "ses-f7".to_owned(),
                model: None,
                service_id: Some("svc-f7".to_owned()),
                service_pid: Some(PID),
                service_url: Some("http://127.0.0.1:4096".to_owned()),
                directory: Some("/tmp/f7".to_owned()),
                binding_required: false,
                desktop_bound: true,
                binding_token: "tok-f7".to_owned(),
                revision: 1,
                complete: true,
                partial_reason: None,
                capabilities: caps,
                read_capabilities: super::super::types::NativeReadCapabilities {
                    read_agents: true,
                    read_action_list: true,
                    read_outbox: true,
                    verify_action: true,
                    confirm_unknown: true,
                    reselect: true,
                    reconnect_command: true,
                },
                messages: Vec::new(),
                pending: Vec::new(),
                pending_unavailable: None,
                forms_unavailable: None,
                permissions_unavailable: None,
                messages_unavailable: None,
                inbox_unavailable: None,
                agents_unavailable: None,
                operation_decisions: decision_map,
                inbox: Vec::new(),
                runtime_state: "idle".to_owned(),
                permission_rules: Vec::new(),
                permission_rules_known: true,
                files: BTreeMap::new(),
                tool_call_ids: BTreeMap::new(),
                capability_revision: None,
                initial_mode_only: None,
                previous_dispatch_revision: None,
                previous_dispatch_reason: None,
                object_revision: None,
                question_answers: BTreeMap::new(),
            }
        };

        // 1. 操作级撤销仅关闭 send 及其依赖项，保留无关写项与只读项。
        let mut caps = BTreeMap::new();
        for op in NativeOperationId::ALL {
            caps.insert(
                op,
                OperationAvailability {
                    allowed: true,
                    evidence: "contract".to_owned(),
                    reason_code: None,
                },
            );
        }
        let mut view = make_view(caps.clone());
        let mut ops = BTreeMap::new();
        ops.insert(
            "send".to_owned(),
            RevocationHit {
                scope: RevocationScope::Operation,
                reason_code: codes::OC_CONTRACT_ID_UNSUPPORTED.to_owned(),
                created_at_ms: 1,
            },
        );
        NativeHub::block_mac_revoked_operations(
            &mut view,
            &RevocationSnapshot {
                identity: None,
                operations: ops,
            },
        );
        assert!(view.capabilities[&NativeOperationId::ReadMessages].allowed);
        for blocked in [
            "send",
            "attachments",
            "steer",
            "prioritize_outbox",
            "rebind_outbox",
        ] {
            assert!(!view.operation_decisions[blocked].allowed, "{blocked}");
            assert_eq!(
                view.operation_decisions[blocked].reason_code.as_deref(),
                Some(codes::OC_CONTRACT_ID_UNSUPPORTED),
                "{blocked}"
            );
        }
        assert!(view.operation_decisions["stop_session"].allowed);

        // 2. Unix 桥身份明确冲突 + 持久撤销表在 apply_mac_admission_and_evidence 生效。
        let fixture = fixture();
        let sha_ok =
            crate::services::opencode_native::attribution_evidence::H02_ANCHOR_SHA256.to_string();
        let sha_tui = Arc::new(sha_ok.clone());
        let sha_svc = Arc::new(sha_ok.clone());
        let opened = Arc::new(std::sync::Mutex::new(Some((
            "ses-f7".to_owned(),
            TUI_PID,
            TUI_STARTED_AT_MS,
        ))));
        let hub = pinned_window_hub(
            &fixture,
            4096,
            opened,
            Arc::new(AtomicBool::new(true)),
            Arc::new(AtomicI64::new(TUI_STARTED_AT_MS)),
            Arc::new(move |_| Some((*sha_tui).clone())),
            Arc::new(move |_| Some((*sha_svc).clone())),
        );
        for explicit in [false, true] {
            let runtime = RuntimeKey {
                service_id: "svc-f7".to_owned(),
                pid: PID,
                started_at_ms: 12_000,
            };
            let descriptor = ServiceDescriptor {
                endpoint: reqwest::Url::parse("http://127.0.0.1:4096").unwrap(),
                password: "pw".to_owned(),
                version: "2.2.5".to_owned(),
                runtime: runtime.clone(),
                explicit,
            };
            let target = NativeTarget {
                session_id: "ses-f7".to_owned(),
                directory: PathBuf::from("/tmp/f7"),
                runtime: runtime.clone(),
            };
            {
                let mut state = hub.inner.state_lock();
                state.source = Some(Arc::new(Source {
                    descriptor: descriptor.clone(),
                    client: Arc::new(NativeClient::new(descriptor).unwrap()),
                    capabilities: caps.clone(),
                    forms_readable: true,
                    permissions_readable: true,
                    contract_attachments: true,
                    contract_steer: true,
                    contract_sha256: "contract-f7".to_owned(),
                }));
                let mut entry = Entry::new();
                entry.snapshot = Some(Arc::new(Snapshot {
                    native_busy: None,
                    native_idle: None,
                    native_agent: None,
                    source_client: Arc::new(
                        NativeClient::new(ServiceDescriptor {
                            endpoint: reqwest::Url::parse("http://127.0.0.1:4096").unwrap(),
                            password: "pw".to_owned(),
                            version: "2.2.5".to_owned(),
                            runtime: runtime.clone(),
                            explicit,
                        })
                        .unwrap(),
                    ),
                    #[cfg(any(windows, target_os = "macos"))]
                    native_title: None,
                    #[cfg(any(windows, target_os = "macos"))]
                    native_updated_at_ms: None,
                    #[cfg(any(windows, target_os = "macos"))]
                    summary_state: Default::default(),
                    message_ids: BTreeMap::new(),
                    tool_call_ids: BTreeMap::new(),
                    question_answers: BTreeMap::new(),
                    session: super::super::actions::session_card("ses-f7", "/tmp/f7"),
                    target: target.clone(),
                    capabilities: caps.clone(),
                    contract_attachments: true,
                    contract_steer: true,
                    contract_sha256: "contract-f7".to_owned(),
                    #[cfg(any(windows, target_os = "macos"))]
                    local_queue_admission: None,
                    messages: Vec::new(),
                    files: BTreeMap::new(),
                    complete: true,
                    partial_reason: None,
                    pending: Vec::new(),
                    pending_unavailable: None,
                    forms_unavailable: None,
                    permissions_unavailable: None,
                    messages_unavailable: None,
                    inbox_unavailable: None,
                    agents_unavailable: None,
                    inbox: Vec::new(),
                    runtime_state: "idle".to_owned(),
                    service_url: "http://127.0.0.1:4096".to_owned(),
                    permission_rules: Vec::new(),
                    permission_rules_known: true,
                    model: None,
                    binding_token: "tok-f7".to_owned(),
                }));
                state.sessions.insert("ses-f7".to_owned(), entry);
            }

            // (a) 桥缺席不封禁，托管/显式均判定 H02 适用且未执行实时 ACK。
            let mut v_absent = make_view(caps.clone());
            let ev_absent = hub.apply_mac_admission_and_evidence(&mut v_absent, None, None);
            assert!(ev_absent.h02_applicable);
            assert_eq!(ev_absent.verification_state, "unexecuted");
            assert_eq!(ev_absent.bridge_state, "absent");
            assert!(v_absent.operation_decisions["send"].allowed);

            // (b) 桥身份明确冲突 -> 停写并透出 OC_BINDING_STALE。
            let conflict_bridge = BridgeStatus {
                attested: true,
                runtime: Some(RuntimeKey {
                    service_id: "svc-other".to_owned(),
                    pid: PID + 1,
                    started_at_ms: 99_000,
                }),
                incarnation: None,
                location: None,
                peer_pid: None,
                live_peer_count: 1,
                v1_upgrade_required: false,
                last_error: None,
            };
            let mut v_conflict = make_view(caps.clone());
            let ev_conflict =
                hub.apply_mac_admission_and_evidence(&mut v_conflict, None, Some(&conflict_bridge));
            assert_eq!(ev_conflict.bridge_state, "conflict");
            assert_eq!(
                ev_conflict.reason_code.as_deref(),
                Some(codes::OC_BINDING_STALE)
            );
            assert!(!v_conflict.operation_decisions["send"].allowed);
            assert!(v_conflict.capabilities[&NativeOperationId::ReadMessages].allowed);

            // (c) 写入身份级撤销后，后续预检必须关闭全部远端写项（保留只读项）。
            let launch_form = if explicit {
                crate::services::opencode_native::attribution_evidence::LAUNCH_EXPLICIT
            } else {
                crate::services::opencode_native::attribution_evidence::LAUNCH_MANAGED
            };
            hub.action_store()
                .record_revocation(
                    RevocationScope::Identity,
                    crate::services::opencode_native::attribution_evidence::platform_word(),
                    launch_form,
                    &sha_ok,
                    &sha_ok,
                    "",
                    "",
                    codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED,
                )
                .unwrap();
            let mut v_revoked = make_view(caps.clone());
            let ev_revoked = hub.apply_mac_admission_and_evidence(&mut v_revoked, None, None);
            assert_eq!(
                ev_revoked.reason_code.as_deref(),
                Some(codes::OC_INSTANCE_OWNERSHIP_UNVERIFIED)
            );
            assert!(!v_revoked.operation_decisions["send"].allowed);
            assert!(!v_revoked.operation_decisions["stop_session"].allowed);
            assert!(v_revoked.capabilities[&NativeOperationId::ReadMessages].allowed);
        }
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn c8_guard_macos_physical_execute_allows_pure_local_when_frozen_physical_v2() {
        let store = DeviceStore::memory();
        store
            .with(|conn| {
                conn.execute(
                    "INSERT INTO opencode_native_actions \
                     (action_id, device_id, session_id, service_id, runtime_pid, runtime_started_at_ms, \
                      directory, operation, payload_sha256, state, created_at, updated_at, attribution_track) \
                     VALUES ('act-c8-local', 'dev-1', 'ses-c8', 'svc', 1, 1, '/p', 'set_outbox_paused', 'h', 'not_sent', 1, 1, 'physical_v2')",
                    [],
                )
            })
            .unwrap();
        let hub = NativeHub::with_sources(
            store,
            DiscoveryInput {
                state_file: PathBuf::from("nonexistent-c8-state.json"),
                home: PathBuf::from("nonexistent-c8-home"),
            },
            Arc::new(|_| None),
            None,
            None,
        );
        let session = super::super::actions::session_card("ses-c8", "/p");
        let cmd_pause = super::super::types::NativeCommand {
            action_id: "act-c8-local".into(),
            session_id: "ses-c8".into(),
            binding_token: "tok".into(),
            operation: super::super::types::NativeOperation::SetOutboxPaused(
                super::super::types::OutboxPausePayload {
                    paused: true,
                    expected_revision: 0,
                },
            ),
        };
        assert!(
            hub.guard_macos_physical_execute(&session, &cmd_pause)
                .await
                .is_none(),
            "C8: 纯本地暂停在 frozen=physical_v2 且窗口关闭时绝不得被拦截"
        );
        let cmd_retract = super::super::types::NativeCommand {
            action_id: "act-c8-local".into(),
            session_id: "ses-c8".into(),
            binding_token: "tok".into(),
            operation: super::super::types::NativeOperation::RetractOutbox(
                super::super::types::OutboxRetractPayload {
                    target_action_id: "act-target".into(),
                },
            ),
        };
        assert!(
            hub.guard_macos_physical_execute(&session, &cmd_retract)
                .await
                .is_none(),
            "C8: 纯本地撤回在 frozen=physical_v2 且窗口关闭时绝不得被拦截"
        );
    }
}
