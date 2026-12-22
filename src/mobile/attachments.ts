/**
 * 附件上传的跨面板共享件（三轮 C）：MessageComposer 与 ZcodeControlPanel 共用
 * 同一上传管线（api.uploadAttachment → /m/api/v1/session-attachment）、同一附件
 * 条目形状与同一正文引用约定。只抽「形状 + 纯函数」，各面板保留自己的编排
 * （MessageComposer 有速率估算/排队语义，ZCode 面板面小，不强行合一）。
 */

/** 在途附件条目（上传中/就绪/失败；取消=移除 chip 并中断 XHR，无独立状态）。 */
/** 单个附件的原始内容上限；HTTP 包装不计入文件字节。 */
export const MAX_ATTACHMENT_BYTES = 20 * 1024 * 1024;

export type PendingAttachment = {
  id: string;
  /** ZCode 附件的配对、会话与项目目录归属。 */
  zcodeOwner?: { pairingEpoch: number; sessionId: string; projectPath: string };
  /** 本次 ZCode 上传的不可复用标识，用于拒绝旧回调。 */
  zcodeUploadAttempt?: string;
  name: string;
  /** 浏览器 MIME；TIFF 在空/错误浏览器 MIME 时由扩展名补全。 */
  mime?: string;
  isImage: boolean;
  status: "uploading" | "ready" | "failed";
  /** 上传成功后的服务端落盘绝对路径（ready 才有；Tuvis 自管隔离暂存不下发本机路径）。 */
  path?: string;
  objectId?: string;
  expiresAt?: number;
  submitted?: { actionId: string; index: number };
  /** P1-UPLOAD：Tuvis 自管隔离暂存的不透明引用（按设备/会话核权预览，不含本机路径）。 */
  attachmentId?: string;
  /** 失败原因（服务端错误码或本地化文案；failed 才有）。 */
  error?: string;
  loaded?: number;
  total?: number | null;
  /** 瞬时速率估算（字节/秒；仅 MessageComposer 使用，ZCode 面板不带）。 */
  rateBps?: number | null;
  /** 上传成功但本地排除规则未确认追加（服务端回执给的提示文本；缺省 = 无告警）。 */
  excludeWarning?: string;
  /** P1-UPLOAD：仅暂存上传（未启用远程发送时，附件只落暂存、不上送消息）。 */
  uploadOnly?: boolean;
};

/** 附件 MIME 身份：扩展名明确为 TIFF 时不依赖浏览器可能为空或误报的 MIME。 */
export function attachmentMime(file: File): string {
  const extension = /\.([^.]+)$/.exec(file.name)?.[1].toLowerCase();
  if (extension === "tif" || extension === "tiff") return "image/tiff";
  return file.type;
}

/** 图片判定只决定附件引用/图标，不授予解码或内嵌预览能力。 */
export const isImageFile = (file: File): boolean => attachmentMime(file).startsWith("image/");

/** 新附件条目 id（时间基 + 随机尾巴，进程内唯一即可）。 */
export const newAttachmentId = (): string =>
  `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;

/**
 * 正文引用约定（唯一实现）：就绪附件按类型拼 `<image path>` / `<file path>`，
 * 默认换行连接；macOS Claude CLI 使用单行空格分隔。空列表返回空串。
 */
export const attachmentMarkup = (attachments: PendingAttachment[], separator = "\n"): string =>
  attachments
    .filter((a) => a.status === "ready" && a.path)
    .map((a) => (a.isImage ? `<image path="${a.path}">` : `<file path="${a.path}">`))
    .join(separator);

export function readyIds(items: PendingAttachment[]): string[] | null {
  if (
    items.length > 32 ||
    items.some((f) => f.status !== "ready" || !f.objectId?.trim() || !f.path?.trim())
  )
    return null;
  const ids = items.map((f) => f.objectId!);
  return new Set(ids).size === ids.length ? ids : null;
}
