// C14：单行工具摘要与结构化参数（纯函数契约）。
//
// 摘要只读白名单短字段：Skill → 技能名；Agent → 子 Agent + 描述；未知工具只允许
// description，绝不带整段命令/原始参数。详情投影只美化合法且尺寸合适的 JSON，
// 复制用的 original 始终是授权可显示的原串。
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { collapsedLabel } from "@/mobile/message-fold";
import { formatToolArgs, TOOL_ARGS_PRETTY_MAX_CHARS } from "@/mobile/message-render";
import { pinZhNavigator } from "./pinZhNavigator";

let unpinZh: () => void;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

describe("C14 单行工具摘要", () => {
  it("未证脱敏的工具参数即使在描述字段也不出现在摘要中", () => {
    expect(
      collapsedLabel({
        kind: "tool-call",
        toolName: "Bash",
        toolArgs: '{"description":"secret-token"}',
      })
    ).toBe("调用 Bash");
    expect(
      collapsedLabel({ kind: "tool-call", toolName: "Skill", toolArgs: '{"skill":"secret-token"}' })
    ).toBe("调用 Skill");
  });

  it("Skill：skill 字段 → 「技能 + 名字」", () => {
    expect(
      collapsedLabel({
        kind: "tool-call",
        toolName: "Skill",
        toolArgs: '{"skill":"frontend-design"}',
      })
    ).toBe("调用 Skill");
  });

  it("Agent：subagent_type + description → 子 Agent 摘要", () => {
    expect(
      collapsedLabel({
        kind: "tool-call",
        toolName: "Agent",
        toolArgs: JSON.stringify({
          subagent_type: "Architect",
          description: "复核设计与修复的边界",
        }),
      })
    ).toBe("调用 Agent");
  });

  it("未知工具只带白名单 description，不带 command/原始参数；无证据仅动作名", () => {
    const summary = collapsedLabel({
      kind: "tool-call",
      toolName: "Bash",
      toolArgs: '{"command":"rm -rf /tmp/x","description":"列出目录"}',
    });
    expect(summary).toBe("调用 Bash");
    expect(summary).not.toContain("rm -rf");
    expect(
      collapsedLabel({ kind: "tool-call", toolName: "Bash", toolArgs: '{"command":"ls"}' })
    ).toBe("调用 Bash");
  });

  it("摘要中的换行和制表符压成单行空格", () => {
    expect(
      collapsedLabel({
        kind: "tool-call",
        toolName: "Skill",
        toolArgs: JSON.stringify({ skill: "front\nend\tdesign" }),
      })
    ).toBe("调用 Skill");
  });

  it("非法/超长参数不参与摘要（不猜字段）", () => {
    expect(collapsedLabel({ kind: "tool-call", toolName: "Skill", toolArgs: '{"skill":' })).toBe(
      "调用 Skill"
    );
    const huge = `{"skill":"${"x".repeat(21_000)}"}`;
    expect(collapsedLabel({ kind: "tool-call", toolName: "Skill", toolArgs: huge })).toBe(
      "调用 Skill"
    );
  });
});

describe("C14 结构化参数投影", () => {
  it("合法 JSON 两空格缩进；original 保留原串（复制逐字一致）", () => {
    const original = '{"b":2,"a":[1,2]}';
    const view = formatToolArgs(original);
    expect(view.format).toBe("json");
    expect(view.display).toBe('{\n  "b": 2,\n  "a": [\n    1,\n    2\n  ]\n}');
    expect(view.original).toBe(original);
  });

  it("非法 JSON / 普通文本 / 超长 JSON 如实降级为原文", () => {
    expect(formatToolArgs('{"a":')).toEqual({
      format: "text",
      original: '{"a":',
      display: '{"a":',
    });
    expect(formatToolArgs("hello").format).toBe("text");
    const huge = `{"x":"${"y".repeat(TOOL_ARGS_PRETTY_MAX_CHARS)}"}`;
    expect(formatToolArgs(huge)).toEqual({ format: "text", original: huge, display: huge });
  });

  it("JSON 原始类型（字符串/数字）不当作结构化对象美化", () => {
    expect(formatToolArgs('"just-text"').format).toBe("text");
    expect(formatToolArgs("42").format).toBe("text");
  });
});

describe("C14 原生执行项摘要（脱敏有界，保守回退）", () => {
  it("commandExecution 用服务端已脱敏 command 生成单行摘要", () => {
    expect(
      collapsedLabel({
        kind: "commandExecution",
        commandExecution: {
          command: "npm   test\n --watch",
          redacted: false,
          truncated: false,
        },
      })
    ).toBe("执行 npm test --watch");
  });

  it("redacted / truncated 如实附注，且摘要封顶 60 字符", () => {
    const label = collapsedLabel({
      kind: "commandExecution",
      commandExecution: { command: "rm -rf /secret", redacted: true, truncated: true },
    });
    expect(label).toBe("执行 rm -rf /secret · 已脱敏 · 已截断");
    const long = collapsedLabel({
      kind: "commandExecution",
      commandExecution: { command: "x".repeat(200), redacted: false, truncated: false },
    });
    expect(long).toBe(`执行 ${"x".repeat(60)}`);
  });

  it("缺 command / 缺结构化执行项时回退动作名（不解析正文猜命令）", () => {
    expect(
      collapsedLabel({
        kind: "commandExecution",
        commandExecution: { command: null, redacted: false, truncated: false },
      })
    ).toBe("工具调用");
    expect(
      collapsedLabel({ kind: "commandExecution", commandExecution: { command: "   \n\t " } })
    ).toBe("工具调用");
    expect(collapsedLabel({ kind: "commandExecution" })).toBe("工具调用");
  });
});
