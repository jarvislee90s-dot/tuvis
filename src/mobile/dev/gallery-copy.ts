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
}

export const GALLERY_COPY: Record<"zh" | "en", GalleryCopy> = {
  zh: {
    title: "远程 UI 组件样板",
    hint: "仅本地开发：全部区块复用生产组件与 mobile.css；固定静态夹具，不接 API。",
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
  },
  en: {
    title: "Remote UI component gallery",
    hint: "Local development only: every section reuses production components and mobile.css with fixed static fixtures; no API calls.",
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
  },
};

/** 按当前 i18n 语言取样板文案（语言切换由调用方的 useTranslation 订阅驱动重渲染）。 */
export function galleryCopyFor(language: string): GalleryCopy {
  return language.startsWith("zh") ? GALLERY_COPY.zh : GALLERY_COPY.en;
}
