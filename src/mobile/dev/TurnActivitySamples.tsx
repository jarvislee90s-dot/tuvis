// T16 开发样板：外层执行段与内层工具详情（2026-11-26）
//
// 用途：T17 接入本地开发组件样板入口，供浅深皮肤、窄宽视口与键盘/触屏检查。
// 边界：
// - 全部消息均为 **SYNTHETIC（合成）**，不是任何真实来源的投影；页面显著标注
//   「合成样例，非真实来源」。
// - 只消费生产组件 TurnActivityGroup 与生产 mobile.css；不接 API、不读写
//   localStorage、不设置 data-skin，也不被生产入口 src/mobile/main.tsx / App.tsx 引用。
// - 产品接入按 T15 取证结论保持逐工具折叠；本样板不宣称任何来源已启用外层折叠。
import { useTranslation } from "react-i18next";
import TurnActivityGroup from "../TurnActivityGroup";
import type { TurnActivityMessage } from "../message-fold";

interface SampleMessage extends TurnActivityMessage {
  /** i18n 键：样板正文文案随语言切换。 */
  contentKey: string;
  collapsed: boolean;
}

function sampleMsg(
  overrides: Partial<SampleMessage> & Pick<SampleMessage, "seq" | "kind" | "contentKey">
): SampleMessage {
  const base: SampleMessage = {
    seq: overrides.seq,
    kind: overrides.kind,
    role: overrides.kind === "user" ? "user" : "assistant",
    ts: 1_700_000_000_000,
    contentKey: overrides.contentKey,
    collapsed: overrides.kind === "thinking" || overrides.kind === "tool-call",
  };
  return {
    ...base,
    ...overrides,
    collapsed: overrides.collapsed ?? base.collapsed,
  };
}

/** SYNTHETIC：运行中的主序列（用户 / 计划 / 执行活动 / 审批占位 / 最终正文）。 */
const MAIN_TURN: SampleMessage[] = [
  sampleMsg({
    seq: 0,
    kind: "user",
    role: "user",
    contentKey: "mobile.devSample.turnActivityUser",
    turnId: "sample-turn-main",
    turnStatus: "inProgress",
  }),
  sampleMsg({
    seq: 1,
    kind: "plan",
    contentKey: "mobile.devSample.turnActivityPlan",
    turnId: "sample-turn-main",
    turnStatus: "inProgress",
  }),
  sampleMsg({
    seq: 2,
    kind: "thinking",
    contentKey: "mobile.devSample.turnActivityThinking",
    turnId: "sample-turn-main",
    turnStatus: "inProgress",
  }),
  sampleMsg({
    seq: 3,
    kind: "tool-call",
    toolName: "Bash",
    contentKey: "mobile.devSample.turnActivityToolCall",
    turnId: "sample-turn-main",
    turnStatus: "inProgress",
  }),
  // 真实审批 / 问答卡在消息流之外渲染；这里用未知 kind 的合成占位证明
  // 「未知类别不折叠、并切断执行段」。
  sampleMsg({
    seq: 4,
    kind: "approval",
    contentKey: "mobile.devSample.turnActivityApproval",
    turnId: "sample-turn-main",
    turnStatus: "inProgress",
  }),
  sampleMsg({
    seq: 5,
    kind: "assistant",
    contentKey: "mobile.devSample.turnActivityFinal",
    turnId: "sample-turn-main",
    turnStatus: "inProgress",
  }),
];

/** SYNTHETIC：已完成回合（用于「已工作」摘要 + 可靠时长展示）。 */
const COMPLETED_TURN: SampleMessage[] = [
  sampleMsg({
    seq: 0,
    kind: "user",
    role: "user",
    contentKey: "mobile.devSample.turnActivityUser",
    turnId: "sample-turn-completed",
    turnStatus: "completed",
  }),
  sampleMsg({
    seq: 1,
    kind: "thinking",
    contentKey: "mobile.devSample.turnActivityThinking",
    turnId: "sample-turn-completed",
    turnStatus: "completed",
  }),
  sampleMsg({
    seq: 2,
    kind: "tool-call",
    toolName: "Read",
    contentKey: "mobile.devSample.turnActivityToolCall",
    turnId: "sample-turn-completed",
    turnStatus: "completed",
  }),
  sampleMsg({
    seq: 3,
    kind: "assistant",
    contentKey: "mobile.devSample.turnActivityFinal",
    turnId: "sample-turn-completed",
    turnStatus: "completed",
  }),
];

/** SYNTHETIC：缺少回合身份 → 原顺序 + 逐条工具折叠。 */
const UNKNOWN_IDENTITY: SampleMessage[] = [
  sampleMsg({
    seq: 0,
    kind: "user",
    role: "user",
    contentKey: "mobile.devSample.turnActivityUser",
  }),
  sampleMsg({ seq: 1, kind: "thinking", contentKey: "mobile.devSample.turnActivityThinking" }),
  sampleMsg({
    seq: 2,
    kind: "tool-call",
    toolName: "Bash",
    contentKey: "mobile.devSample.turnActivityToolCall",
  }),
  sampleMsg({ seq: 3, kind: "assistant", contentKey: "mobile.devSample.turnActivityFinal" }),
];

const COMPLETED_DURATION = { "sample-turn-completed": 65_000 };

export default function TurnActivitySamples() {
  const { t } = useTranslation();

  const renderBody = (message: SampleMessage) => (
    <p
      data-kind={message.kind}
      className="rounded-lg border border-[var(--cb)] bg-[var(--cbg)]/60 px-2 py-1 text-sm text-[var(--tx)]"
    >
      {t(message.contentKey)}
    </p>
  );

  return (
    <div className="space-y-5 bg-[var(--surface-canvas)] p-4 text-[var(--tx)]">
      <header className="space-y-1">
        <h1 className="text-base font-semibold">{t("mobile.devSample.turnActivityTitle")}</h1>
        <p className="text-xs text-[var(--mut)]">{t("mobile.devSample.turnActivityHint")}</p>
        <p
          data-testid="turn-activity-synthetic-badge"
          className="inline-block rounded-full border border-amber-500/40 bg-amber-500/10 px-2 py-0.5 text-[11px] font-medium text-amber-700 dark:text-amber-300"
        >
          {t("mobile.devSample.turnActivitySynthetic")}
        </p>
        <p className="text-xs text-[var(--mut)]">
          {t("mobile.devSample.turnActivitySyntheticNote")}
        </p>
      </header>

      <section data-testid="turn-activity-sample-main" className="space-y-2">
        <TurnActivityGroup
          sessionId="sample-session-main"
          messages={MAIN_TURN}
          renderBody={renderBody}
        />
      </section>

      <section data-testid="turn-activity-sample-completed" className="space-y-2">
        <TurnActivityGroup
          sessionId="sample-session-completed"
          messages={COMPLETED_TURN}
          durationByTurn={COMPLETED_DURATION}
          renderBody={renderBody}
        />
      </section>

      <section data-testid="turn-activity-sample-unknown" className="space-y-2">
        <h2 className="text-sm font-semibold">{t("mobile.devSample.turnActivityUnknownTitle")}</h2>
        <p className="text-xs text-[var(--mut)]">{t("mobile.devSample.turnActivityUnknownHint")}</p>
        <TurnActivityGroup
          sessionId="sample-session-unknown"
          messages={UNKNOWN_IDENTITY}
          renderBody={renderBody}
        />
      </section>
    </div>
  );
}
