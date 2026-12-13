// C04 / C-1 测试夹具：预置「已确认目标身份」。
//
// 生产契约（2026-12 C04）：附件上传 / Codex 线程读面必须带完整目标
// (expected_host_id, agent_type, session_id)——身份未知时 fail-closed
// （抛 HostNotConfirmedError / `host_required`），绝不发只有 session_id 的请求。
//
// 因此任何**渲染上传/投影 UI 的测试**都必须先声明「这台测试主机已被确认」，
// 否则会在上传/订阅入口被拒。本 helper 是唯一入口，避免各测试各写一遍
// 模块级状态操作（那会漏 reset，导致用例间串味）。
//
// 用法（组件级测试）：
//   import { installConfirmedTarget, resetConfirmedTarget } from "./support/confirmedTarget";
//   beforeEach(() => installConfirmedTarget());
//   afterEach(() => resetConfirmedTarget());
//   // 需要精确会话工具时：installConfirmedTarget({ sessions: [["sess-1", "codex"]] })
import {
  rememberConfirmedHostId,
  rememberSessionTool,
  resetConfirmedHostIdForTests,
} from "@/mobile/api";

/** 测试默认主机（同一文件内所有用例共用即可；跨主机用例显式传别的值）。 */
export const DEFAULT_TEST_HOST_ID = "test-confirmed-host";

/** 会话工具登记条目：[sessionId, agentType] */
export type ConfirmedSessionTool = readonly [sessionId: string, agentType: string];

export interface ConfirmedTargetOptions {
  /** 已确认主机；缺省 {@link DEFAULT_TEST_HOST_ID}。传 null 表示「未确认」。 */
  hostId?: string | null;
  /** 需要额外登记的会话工具（只拿得到 sessionId 的入口据此派生身份）。 */
  sessions?: readonly ConfirmedSessionTool[];
}

/**
 * 安装已确认目标：清空旧状态后写入主机 + 会话工具登记。
 *
 * `hostId: null` = 显式模拟「尚未确认主机」（测 fail-closed 分支用）。
 */
export function installConfirmedTarget(options: ConfirmedTargetOptions = {}): void {
  const hostId = options.hostId === undefined ? DEFAULT_TEST_HOST_ID : options.hostId;
  resetConfirmedHostIdForTests();
  if (hostId === null) return;
  rememberConfirmedHostId(hostId);
  for (const [sessionId, agentType] of options.sessions ?? []) {
    rememberSessionTool({ hostId, sessionId, agentType });
  }
}

/** 清空已确认目标（主机 + 会话工具登记），用例间防串味。 */
export function resetConfirmedTarget(): void {
  resetConfirmedHostIdForTests();
}
