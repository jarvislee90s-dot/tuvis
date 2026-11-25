// T17：开发组件样板自己的中英文文案（仅 dev 入口/测试引用）。
//
// 为什么不在 src/i18n/locales/*.json：样板不得进入任何生产构建，而 locale 资源会
// 全量打进 mobile bundle。把样板文案留在 dev 模块里，`pnpm build:mobile` 的输出
// 才真正不含 gallery 标识（组件、入口、键、字符串）。语言仍由应用 i18n 实例驱动，
// 中英两份逐条对齐；生产文案键的检查（check:i18n）不覆盖本文件。

export interface GalleryCopy {
  title: string;
  hint: string;
  surfaces: string;
  composer: string;
  questions: string;
  turnActivity: string;
  theme: string;
  themeLight: string;
  themeDark: string;
  skin: string;
  skinDefault: string;
  language: string;
  questionStatic: string;
  questionCompositionNote: string;
  singleTitle: string;
  singlePrompt: string;
  optionA: string;
  optionADesc: string;
  optionB: string;
  optionBDesc: string;
  optionC: string;
  optionCDesc: string;
  multiTitle: string;
  multiPrompt: string;
  multiOptionA: string;
  multiOptionB: string;
  waiting: string;
  history: string;
  navHost: string;
  navSteps: string;
  navReadonly: string;
  composerStates: string;
  sendingTitle: string;
  sendingHint: string;
  nativeSteerTitle: string;
  nativeSteerHint: string;
  nativeSteerPreview: string;
  relayTitle: string;
  relayState: string;
  relaySent: string;
  relayNext: string;
  relayHint: string;
  freetextTitle: string;
  freetextPrompt: string;
  freetextLabel: string;
  freetextPlaceholder: string;
  freetextSend: string;
  freetextWaiting: string;
  reviewTitle: string;
  reviewHint: string;
  reviewAnswer1: string;
  reviewAnswer2: string;
  reviewSubmit: string;
  reviewBack: string;
  reviewCancel: string;
  failureTitle: string;
  failureText: string;
  failureHint: string;
  unknownTitle: string;
  unknownText: string;
  unknownHint: string;
  successTitle: string;
  successText: string;
  successHint: string;
}

export const GALLERY_COPY: Record<"zh" | "en", GalleryCopy> = {
  zh: {
    title: "远程 UI 组件样板",
    hint: "仅本地开发：区块复用生产组件或生产 CSS；固定静态夹具，不接 API。",
    surfaces: "表面与主题角色",
    composer: "发送／终止主位与队列",
    questions: "问答卡骨架与导航",
    turnActivity: "外层执行段（合成样例）",
    theme: "日夜",
    themeLight: "白天",
    themeDark: "夜间",
    skin: "六皮肤",
    skinDefault: "跟随默认纸感对",
    language: "语言",
    questionStatic: "静态夹具：只展示骨架与导航，不含答题、提交或屏读链路。",
    questionCompositionNote:
      "自由作答 / Review / 失败 / 未知 / 成功为组合样例（复用生产组件与 CSS 类），不是生产 QuestionCard 内部实现；真实提交链路以生产卡为准。",
    singleTitle: "单选 · 等待回执",
    singlePrompt: "选择要执行的处理方式",
    optionA: "立即执行",
    optionADesc: "按当前会话设置直接处理。",
    optionB: "先查看计划",
    optionBDesc: "先展示步骤，再决定是否执行。",
    optionC: "在终端处理",
    optionCDesc: "保持终端为唯一操作面。",
    multiTitle: "多选 · 带题组导航",
    multiPrompt: "选择需要包含的文件范围",
    multiOptionA: "包含测试",
    multiOptionB: "包含文档",
    waiting: "等待终端回执…",
    history: "历史回看：只读题号，不提供提交动作。",
    navHost: "宿主逐题：只显示上一题／下一题",
    navSteps: "长题组：题号可直接跳转",
    navReadonly: "已答历史：无任何按钮",
    composerStates: "发送在途、原生插队与逐回合接力",
    sendingTitle: "发送在途",
    sendingHint:
      "HTTP 投递中：主位保持唯一，标签切换为「发送中…」；入队、插队与撤回由来源在途闸保护。",
    nativeSteerTitle: "原生插队（steer）",
    nativeSteerHint:
      "宿主已验证原生 steer：点击「插队」直接送入当前回合，不先打断，也不弹确认；未验证来源必须禁用并说明。",
    nativeSteerPreview: "插队：把这条送入当前回合",
    relayTitle: "自然结束后的逐回合接力",
    relayState: "上一回合自然结束，当前可接收普通消息",
    relaySent: "已送达：第一条（上一回合）",
    relayNext: "待接力：队首一条",
    relayHint:
      "只自动派发队首一条；等该条开启的回合自然结束再派下一条。审批、答题、失败或断连不构成接力。",
    freetextTitle: "自由作答",
    freetextPrompt: "补充说明（可选）",
    freetextLabel: "作为回答发送",
    freetextPlaceholder: "输入自由作答内容",
    freetextSend: "作为回答发送",
    freetextWaiting: "等待终端回执…",
    reviewTitle: "Review / 确认",
    reviewHint: "终端 Review 页为准；核对答案后再提交，未确认前不显示已提交。",
    reviewAnswer1: "1. 选择执行方式 → 先查看计划",
    reviewAnswer2: "2. 补充说明 → 已填写自由作答",
    reviewSubmit: "提交回答",
    reviewBack: "返回上一题",
    reviewCancel: "取消并中断",
    failureTitle: "答题失败",
    failureText: "写入终端失败：提交阶段未通过屏读核对。",
    failureHint: "保留原题与已填内容；可在终端重试或重新核对，不假装成功。",
    unknownTitle: "结果未知",
    unknownText: "回执未知：不能确认终端是否已收到。",
    unknownHint: "不自动重发、不假装成功；保留当前状态，等待下一次核对。",
    successTitle: "已提交",
    successText: "已提交并完成屏读核对。",
    successHint: "历史回看只显示结果，不再提供提交动作。",
  },
  en: {
    title: "Remote UI component gallery",
    hint: "Local development only: sections reuse production components or production CSS with fixed static fixtures; no API calls.",
    surfaces: "Surfaces and theme roles",
    composer: "Send / stop primary and queue",
    questions: "Question card skeleton and navigation",
    turnActivity: "Outer work segment (synthetic sample)",
    theme: "Day / night",
    themeLight: "Day",
    themeDark: "Night",
    skin: "Six skins",
    skinDefault: "Default paper pair",
    language: "Language",
    questionStatic:
      "Static fixture: skeleton and navigation only; no answering, submission or screen-read chain.",
    questionCompositionNote:
      "Free-text / Review / failure / unknown / success are composition samples reusing production components and CSS classes, not the internal production QuestionCard implementation; the real submit chain remains owned by the production card.",
    singleTitle: "Single choice · waiting for receipt",
    singlePrompt: "Choose how to proceed",
    optionA: "Run now",
    optionADesc: "Handle it directly with the current session settings.",
    optionB: "Review the plan first",
    optionBDesc: "Show the steps before deciding to run.",
    optionC: "Handle it in the terminal",
    optionCDesc: "Keep the terminal as the only action surface.",
    multiTitle: "Multi-select · with group navigation",
    multiPrompt: "Choose which file scopes to include",
    multiOptionA: "Include tests",
    multiOptionB: "Include docs",
    waiting: "Waiting for terminal receipt…",
    history: "History view: read-only question numbers, no submission action.",
    navHost: "Host-stepped: previous / next only",
    navSteps: "Long group: jump directly by question number",
    navReadonly: "Answered history: no buttons",
    composerStates: "Sending, native steer and per-turn relay",
    sendingTitle: "Sending in flight",
    sendingHint:
      "HTTP delivery in flight: the primary stays single, its label switches to “Sending…”, and enqueue/steer/withdraw actions are gated by the source.",
    nativeSteerTitle: "Native steer",
    nativeSteerHint:
      "The host has verified native steer: “Steer” sends the selected item into the current turn directly, without interrupting first or asking for confirmation. Unverified sources must keep it disabled with a reason.",
    nativeSteerPreview: "Steer: send this item into the current turn",
    relayTitle: "Per-turn relay after a natural end",
    relayState: "The previous turn ended naturally; the session can accept a normal message",
    relaySent: "Delivered: item 1 (previous turn)",
    relayNext: "Next relay: queue head",
    relayHint:
      "Only the queue head is auto-dispatched; wait for the turn it opens to end naturally before the next one. Approval, questions, failure or disconnect do not count as a natural handoff.",
    freetextTitle: "Free-text answer",
    freetextPrompt: "Additional note (optional)",
    freetextLabel: "Send as answer",
    freetextPlaceholder: "Type a free-text answer",
    freetextSend: "Send as answer",
    freetextWaiting: "Waiting for terminal receipt…",
    reviewTitle: "Review / confirm",
    reviewHint:
      "The terminal Review screen is authoritative; confirm only after checking the answers. Nothing is shown as submitted before confirmation.",
    reviewAnswer1: "1. Execution mode → review the plan first",
    reviewAnswer2: "2. Additional note → free-text answer provided",
    reviewSubmit: "Submit answers",
    reviewBack: "Back to previous question",
    reviewCancel: "Cancel and interrupt",
    failureTitle: "Answer failed",
    failureText: "Terminal write failed: the submit stage did not pass screen verification.",
    failureHint:
      "The question and entered answers are kept; retry in the terminal or recheck. Never fake success.",
    unknownTitle: "Unknown result",
    unknownText: "Receipt unknown: the terminal may or may not have received it.",
    unknownHint:
      "Never resend automatically or fake success; keep the current state and wait for the next recheck.",
    successTitle: "Submitted",
    successText: "Submitted and verified against the screen.",
    successHint: "History view shows the result only; no submit action.",
  },
};

/** 按当前 i18n 语言取样板文案（语言切换由调用方的 useTranslation 订阅驱动重渲染）。 */
export function galleryCopyFor(language: string): GalleryCopy {
  return language.startsWith("zh") ? GALLERY_COPY.zh : GALLERY_COPY.en;
}
