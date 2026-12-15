import { invoke } from "@tauri-apps/api/core";
export async function getSetting(key: string) {
  return await invoke<string | null>("get_setting", { key });
}
export async function setSetting(key: string, value: string) {
  return await invoke("set_setting", { key, value });
}
export async function detectTools() {
  return await invoke("detect_tools");
}
export interface SubagentDetection {
  supported: boolean;
  agents: string[];
}
export async function detectSubagents(toolId: string) {
  return await invoke<SubagentDetection>("detect_subagents", { toolId });
}
export async function listSubAgents(toolId: string) {
  return await invoke("list_sub_agents", { toolId });
}

/** 程序定位详情（四家 CLI；桌面临时刷新用，非轮询） */
export interface ToolProgramView {
  toolId: string;
  resolved: boolean;
  source: "explicitSetting" | "opencodeBinaryEnv" | "knownPath" | "path" | null;
  launchEntry: string | null;
  binary: string | null;
  wrapper: boolean;
  version: string | null;
  explicitPath: string | null;
  error: { code: string; message: string } | null;
}
export async function getToolProgram(toolId: string, probeVersion = false) {
  return await invoke<ToolProgramView | null>("get_tool_program", { toolId, probeVersion });
}
export async function setToolProgram(toolId: string, path: string | null) {
  return await invoke("set_tool_program", { toolId, path });
}
