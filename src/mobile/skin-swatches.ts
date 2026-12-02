// T07：六套生产皮肤的 Token 色板（桌面配置器预览与手机「远程端皮肤」摘要共用）。
//
// 唯一职责 = 视觉样本数据，避免桌面 src/components/settings/RemoteAppearanceSection
// 与手机设置页各自抄一份色值而漂移。基色与 src/mobile/mobile.css 的 :root/.dark /
// data-skin 覆写表严格同源（T01 测试锁定两者逐值一致）；键集 = 既有六套，不新增
// 第七套生产皮肤（蓝/橙/石墨强调色切换仍只在 demo/开发样板）。

export interface SkinSwatch {
  /** 页面底色 */
  pg: string;
  /** 卡片/内容面 */
  cbg: string;
  /** 描边/次级面 */
  cb: string;
  /** 主文字 */
  tx: string;
  /** 弱文字 */
  mut: string;
  /** 卡片阴影 */
  sh: string;
  /** 用户气泡 */
  bub: string;
  /** 主按钮底 */
  btnp: string;
  /** 主按钮字 */
  btnpt: string;
}

/** 键集固定为六套（T01 测试锁定）；索引类型放宽为 string 以便消费 UiConfig 的
 *  服务端字符串值（未知键由调用方回退默认纸感对，不猜新皮肤）。 */
export const SKIN_SWATCHES: Record<string, SkinSwatch> = {
  lpaper: {
    pg: "#F8F3E9",
    cbg: "#FFFDF8",
    cb: "#EAE2CF",
    tx: "#2B2417",
    mut: "#746C5B",
    sh: "0 1px 2px rgba(80,60,20,.06),0 3px 10px rgba(80,60,20,.05)",
    bub: "#EFE8D8",
    btnp: "#1A1915",
    btnpt: "#FFFFFF",
  },
  lpure: {
    pg: "#EEF1F8",
    cbg: "#FFFFFF",
    cb: "#D9DEE9",
    tx: "#202735",
    mut: "#596477",
    sh: "none",
    bub: "#EEF2FB",
    btnp: "#1A1915",
    btnpt: "#FFFFFF",
  },
  lmist: {
    pg: "#EFF3F2",
    cbg: "#FFFFFF",
    cb: "#DFE7E5",
    tx: "#1D2422",
    mut: "#63706D",
    sh: "0 1px 2px rgba(30,60,55,.05),0 3px 10px rgba(30,60,55,.04)",
    bub: "#E2EBE8",
    btnp: "#14201D",
    btnpt: "#FFFFFF",
  },
  npaper: {
    pg: "#271D0F",
    cbg: "#3A2C1A",
    cb: "#6E5836",
    tx: "#F0E9DC",
    mut: "#B0A896",
    sh: "0 1px 3px rgba(0,0,0,.35)",
    bub: "#564427",
    btnp: "#EFE9DC",
    btnpt: "#241B0E",
  },
  npure: {
    pg: "#1F2129",
    cbg: "#282B36",
    cb: "#454B60",
    tx: "#F0F1F5",
    mut: "#B8BCCB",
    sh: "none",
    bub: "#32374B",
    btnp: "#F5F5F5",
    btnpt: "#111111",
  },
  ndeep: {
    pg: "#0C201B",
    cbg: "#173229",
    cb: "#3B6353",
    tx: "#E8F0EC",
    mut: "#8AA39A",
    sh: "0 1px 3px rgba(0,0,0,.4)",
    bub: "#24453A",
    btnp: "#DDEBE3",
    btnpt: "#0C1A14",
  },
};
