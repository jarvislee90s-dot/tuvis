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
  realComponents: string;
  realComponentsHint: string;
  realComposerTitle: string;
  realComposerHint: string;
  realComposerDisabledTitle: string;
  realComposerDisabledHint: string;
  composerDisabledReason: string;
  realOptionsTitle: string;
  realOptionsHint: string;
  realOptionsSessionLabel: string;
  realOptionsWidenedTitle: string;
  realOptionsWidenedHint: string;
  realQuestionsTitle: string;
  realQuestionsHint: string;
  realQuestionSingle: string;
  realQuestionSingleHint: string;
  realQuestionMulti: string;
  realQuestionMultiHint: string;
  realQuestionGroup: string;
  realQuestionGroupHint: string;
  groupSecondPrompt: string;
  realQuestionFree: string;
  realQuestionFreeHint: string;
  realQuestionReadonly: string;
  realQuestionReadonlyHint: string;
  realQuestionError: string;
  realQuestionErrorHint: string;
  questionErrorText: string;
  questionHeader: string;
  optionDisabled: string;
  optionDisabledDesc: string;
  optionModel: string;
  optionModelCurrent: string;
  optionModelAlt: string;
  optionThought: string;
  optionThoughtCurrent: string;
  optionThoughtAlt: string;
  optionCollab: string;
  optionCollabCurrent: string;
  optionCollabWidened: string;
  optionPermission: string;
  optionPermissionCurrent: string;
  optionPermissionReason: string;
  optionProvider: string;
  optionProviderReason: string;
  freetextAnswer: string;
  multiOptionADesc: string;
  multiOptionBDesc: string;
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
      "自由作答 / Review / 失败 / 未知 / 成功为组合样例（复用生产组件与 CSS 类），不是生产 QuestionCard 内部实现；真实 QuestionCard 的单选题组、多选、自由输入与错误态见下方「真实组件对照」。",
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
    realComponents: "真实组件对照（同一份浅/深数据）",
    realComponentsHint:
      "以下直接渲染生产 MessageComposer、SessionOptionsSlot 与 QuestionCard；只在浏览器 Gallery 用固定静态夹具喂 GET 数据，不连宿主、不写存储。",
    realComposerTitle: "输入框与附件入口（真实 MessageComposer）",
    realComposerHint:
      "空稿、未聚焦：输入框有可辨边界，＋附件与摘要同一行，发送主位唯一。聚焦后检查焦点环。",
    realComposerDisabledTitle: "不可注入（真实 MessageComposer 禁用态）",
    realComposerDisabledHint:
      "send-info 返回不可注入：输入框禁用并就地说明原因；＋附件与发送主位同样不可用。",
    composerDisabledReason: "该工具尚未完成远程注入实测。",
    realOptionsTitle: "会话选项摘要（真实 SessionOptionsSlot）",
    realOptionsHint:
      "收起态摘要同时是唯一设置入口：模型 · 思考强度 · 协作模式；长值省略但可访问名称保留完整值。",
    realOptionsSessionLabel: "远程组件对照 · tuvis",
    realOptionsWidenedTitle: "高权限放宽提示（真实 SessionOptionsSlot）",
    realOptionsWidenedHint:
      "当前协作模式为完全访问：摘要附高权限提示，普通态与放宽态可区分；只读/不可用字段在宽容器中另述原因。",
    realQuestionsTitle: "问答单选/多选/自由文本（真实 QuestionCard）",
    realQuestionsHint:
      "同一份题干与选项数据，分别覆盖单选选中、多选勾选、自由作答（已填）、工具只读与错误反馈。",
    realQuestionSingle: "单选 · 屏读选中第 2 项",
    realQuestionSingleHint: "单选圆标；选中行有明确填充、边框与勾选标记，非选中行仍是可点表面。",
    realQuestionMulti: "多选 · 已勾选第 1 项",
    realQuestionMultiHint: "多选方标与 [✓] 字形；选项行、提交与取消均来自生产卡。",
    realQuestionGroup: "题组单选 · 屏读选中第 2 项",
    realQuestionGroupHint:
      "多题卡的单题分支：选中行由真实 QuestionCard 的 mqSelected 回显，导航与进度同卡。",
    groupSecondPrompt: "第二题：是否把结果写入会话记录？",
    realQuestionFree: "自由作答 · 已填内容",
    realQuestionFreeHint: "单选 + 自由输入框；输入框未聚焦就有边界，focus 后出现强调色焦点环。",
    realQuestionReadonly: "工具只读 · 引导终端作答",
    realQuestionReadonlyHint: "answerable=false：选项仅阅读，不给可点按钮，并说明去终端完成。",
    realQuestionError: "错误态 · 点击任一选项触发",
    realQuestionErrorHint:
      "静态夹具让作答请求返回失败；点击选项后由真实 QuestionCard 渲染错误反馈（不伪造成功）。",
    questionErrorText: "静态样板：终端写入失败，保留原题可重试。",
    questionHeader: "远程组件对照",
    optionDisabled: "不可用选项",
    optionDisabledDesc: "当前工具不支持该动作。",
    optionModel: "模型",
    optionModelCurrent: "Claude Sonnet 4.5",
    optionModelAlt: "Claude Opus 4.1",
    optionThought: "思考强度",
    optionThoughtCurrent: "标准",
    optionThoughtAlt: "扩展",
    optionCollab: "协作模式",
    optionCollabCurrent: "默认",
    optionCollabWidened: "完全访问",
    optionPermission: "权限",
    optionPermissionCurrent: "完全访问",
    optionPermissionReason: "只在宽容器显示字段级原因。",
    optionProvider: "提供方",
    optionProviderReason: "当前来源不提供该字段。",
    freetextAnswer: "先执行测试并汇总失败项。",
    multiOptionADesc: "覆盖单元与集成用例。",
    multiOptionBDesc: "同步更新使用说明。",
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
      "Free-text / Review / failure / unknown / success are composition samples reusing production components and CSS classes, not the internal production QuestionCard implementation; the real QuestionCard single-choice group, multi-select, free input and error states are in the “Real components” section below.",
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
    realComponents: "Real components (same light/dark data)",
    realComponentsHint:
      "Production MessageComposer, SessionOptionsSlot and QuestionCard are rendered directly; GET data comes from fixed static fixtures only in the browser Gallery, with no host connection and no storage writes.",
    realComposerTitle: "Input and attachment entry (real MessageComposer)",
    realComposerHint:
      "Empty draft, unfocused: the input keeps a visible edge, + attachment sits on the same row as the summary, and the send primary is unique. Focus it to check the focus ring.",
    realComposerDisabledTitle: "Not injectable (real MessageComposer disabled state)",
    realComposerDisabledHint:
      "send-info reports not injectable: the input is disabled with an inline reason; + attachment and the send primary are unavailable too.",
    composerDisabledReason: "Remote injection has not been verified for this tool.",
    realOptionsTitle: "Session options summary (real SessionOptionsSlot)",
    realOptionsHint:
      "The collapsed summary is the only settings entry: model · thought effort · collaboration mode; long values truncate while the accessible name keeps the full value.",
    realOptionsSessionLabel: "Remote component comparison · tuvis",
    realOptionsWidenedTitle: "Widened permission hint (real SessionOptionsSlot)",
    realOptionsWidenedHint:
      "The current collaboration mode is full access: the summary carries a widened-permission hint, distinguishable from the normal state; read-only/unavailable fields explain themselves in wider containers.",
    realQuestionsTitle: "Question single/multi/free text (real QuestionCard)",
    realQuestionsHint:
      "The same prompt and option data covers single-choice selected, multi-choice checked, free text (filled), tool read-only and error feedback.",
    realQuestionSingle: "Single choice · second option selected by screen read",
    realQuestionSingleHint:
      "Radio marker; the selected row has a clear fill, border and mark, while unselected rows remain clickable surfaces.",
    realQuestionMulti: "Multi-select · first option checked",
    realQuestionMultiHint:
      "Checkbox marker plus [✓] glyph; the option rows, submit and cancel come from the production card.",
    realQuestionGroup: "Grouped single choice · second option selected by screen read",
    realQuestionGroupHint:
      "The multi-question card's single-choice branch: the selected row is reflected from the real QuestionCard mqSelected state, with navigation and progress in the same card.",
    groupSecondPrompt: "Question 2: should the result be written to the session record?",
    realQuestionFree: "Free text · filled content",
    realQuestionFreeHint:
      "Single choice plus a free-text input; the input has an edge before focus and an accent focus ring after focus.",
    realQuestionReadonly: "Tool read-only · answer in terminal",
    realQuestionReadonlyHint:
      "answerable=false: options are read-only with no clickable buttons and a terminal instruction.",
    realQuestionError: "Error state · click any option to trigger",
    realQuestionErrorHint:
      "The static fixture makes the answer request fail; after clicking an option the real QuestionCard renders the error feedback (never fakes success).",
    questionErrorText: "Static gallery: terminal write failed; the question is kept for retry.",
    questionHeader: "Remote component comparison",
    optionDisabled: "Unavailable option",
    optionDisabledDesc: "The current tool does not support this action.",
    optionModel: "Model",
    optionModelCurrent: "Claude Sonnet 4.5",
    optionModelAlt: "Claude Opus 4.1",
    optionThought: "Thought effort",
    optionThoughtCurrent: "Standard",
    optionThoughtAlt: "Extended",
    optionCollab: "Collaboration",
    optionCollabCurrent: "Default",
    optionCollabWidened: "Full access",
    optionPermission: "Permission",
    optionPermissionCurrent: "Full access",
    optionPermissionReason: "Field-level reason shown only in wide containers.",
    optionProvider: "Provider",
    optionProviderReason: "The current source does not expose this field.",
    freetextAnswer: "Run the tests first and summarize the failures.",
    multiOptionADesc: "Cover unit and integration cases.",
    multiOptionBDesc: "Update the usage documentation in sync.",
  },
};

/** 按当前 i18n 语言取样板文案（语言切换由调用方的 useTranslation 订阅驱动重渲染）。 */
export function galleryCopyFor(language: string): GalleryCopy {
  return language.startsWith("zh") ? GALLERY_COPY.zh : GALLERY_COPY.en;
}
