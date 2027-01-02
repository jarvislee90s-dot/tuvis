// invokeError 泛化解析的单测（#123/#150/#157 错误码全量迁移的机制基座）。
// 约定：形态 A `CODE: 原句` / 形态 B `CODE:机器参数: 原句` / 未知码回退原文。
// fake t 模拟 i18next：键存在则插值渲染，不存在返回键本身（真实行为）。
import { describe, expect, it } from "vitest";
import { formatInvokeError } from "@/lib/invokeError";
import zh from "@/i18n/locales/zh.json";
import en from "@/i18n/locales/en.json";

const dict: Record<string, string> = {
  "errors.toolDisabled": "工具 {{tools}} 未启用",
  "errors.applyInProgress": "保存中",
  "errors.presetActive": "预设 {{param}} 正在激活",
  "errors.presetNativeInUniversal": "通用预设不得含原生技能 {{param}}",
  "errors.remoteNoTunnelToken": "Custom domain needs a Tunnel Token",
  "errors.sessionPidGone": "Process {{param}} no longer exists",
};
const t = (key: string, opts?: Record<string, unknown>) => {
  const tpl = dict[key];
  if (tpl === undefined) return key;
  if (!opts) return tpl;
  return tpl.replace(/\{\{(\w+)\}\}/g, (_, k) => String(opts[k] ?? ""));
};

describe("formatInvokeError（错误码解析）", () => {
  it("legacy 三码保持原口径（含参数捕获）", () => {
    expect(formatInvokeError("W5_TOOL_DISABLED:claude", t)).toBe("工具 claude 未启用");
    expect(formatInvokeError("W5_APPLY_IN_PROGRESS: task", t)).toBe("保存中");
    expect(formatInvokeError("PRESET_ACTIVE:p1", t)).toBe("预设 p1 正在激活");
    expect(formatInvokeError("PRESET_NATIVE_IN_UNIVERSAL:skill-x", t)).toBe(
      "通用预设不得含原生技能 skill-x"
    );
  });

  it("形态 A：已知码整句替换（en 语义句）", () => {
    expect(formatInvokeError("REMOTE_NO_TUNNEL_TOKEN: 自有域名缺少 Tunnel Token", t)).toBe(
      "Custom domain needs a Tunnel Token"
    );
  });

  it("形态 B：机器参数经 {{param}} 插值", () => {
    expect(formatInvokeError("SESSION_PID_GONE:12345: 进程 12345 不存在", t)).toBe(
      "Process 12345 no longer exists"
    );
  });

  it("未知码 / 无码 / 纯英文错误一律原文回退（不静默吞）", () => {
    expect(formatInvokeError("SOME_FUTURE_CODE: 还没迁移的域", t)).toBe(
      "SOME_FUTURE_CODE: 还没迁移的域"
    );
    expect(formatInvokeError("纯中文错误没有码", t)).toBe("纯中文错误没有码");
    expect(formatInvokeError("Failed to fetch", t)).toBe("Failed to fetch");
  });

  it("legacy 键缺失的中间态也走原文回退", () => {
    const tEmpty = (key: string) => key;
    expect(formatInvokeError("PRESET_ACTIVE:p1", tEmpty)).toBe("PRESET_ACTIVE:p1");
  });

  it("非字符串输入先 String 化再判定", () => {
    expect(formatInvokeError({ msg: "x" } as unknown, t)).toBe("[object Object]");
    expect(formatInvokeError(42, t)).toBe("42");
  });
});

describe("OpenCode 与设备迁移错误的双语提示", () => {
  it.each([
    "MIGRATE_DEVICE_VALIDITY_FAIL",
    "MIGRATE_OPENCODE_ANSWER_CONTEXT_FAIL",
    "MIGRATE_OPENCODE_WINDOW_SCOPE_FAIL",
    "OC_GENERATION_MISMATCH",
    "OC_READ_BUSY",
    "OPENCODE_BRIDGE_DIR_INVALID",
    "OPENCODE_BRIDGE_DIR_OWNER_MISMATCH",
    "OPENCODE_BRIDGE_ENDPOINT_NOT_SOCKET",
    "OPENCODE_BRIDGE_ENDPOINT_OWNED",
    "OPENCODE_BRIDGE_SOCKET_PATH_TOO_LONG",
  ])("%s 整句替换，不泄漏底层错误", (code) => {
    const render = (errors: Record<string, string>) =>
      formatInvokeError(`${code}: internal detail`, (key) => errors[key.slice(7)] ?? key);
    const chinese = render(zh.errors);
    const english = render(en.errors);
    expect(chinese).toMatch(/[\u3400-\u9fff]/);
    expect(english).toMatch(/[a-z]/i);
    expect(english).not.toMatch(/[\u3400-\u9fff]/);
    for (const message of [chinese, english]) {
      expect(message).not.toMatch(/internal detail|^errors\.|\{\{/);
    }
  });

  it.each([
    ["zh", zh.errors, "OpenCode 桥接套接字已被占用。"],
    ["en", en.errors, "The OpenCode bridge socket is already in use."],
  ] as const)("%s 只提示桥接套接字被占用，不推断监听方身份", (_, errors, expected) => {
    const raw = "OPENCODE_BRIDGE_ENDPOINT_OWNED: another live bridge owns this socket";
    const dict: Record<string, string> = errors;
    expect(formatInvokeError(raw, (key) => dict[key.slice(7)] ?? key)).toBe(expected);
  });

  it("D26 是规则编号，不注册为错误码", () => {
    for (const errors of [zh.errors, en.errors]) {
      expect(errors).not.toHaveProperty("d26");
    }
  });
});
