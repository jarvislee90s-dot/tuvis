import { useMemo, useSyncExternalStore } from "react";
import i18n from "@/i18n";
import { CopyButton } from "./CopyableTextBlock";
import type { SessionMessage } from "./api";
import type { ProjectedMessage } from "./codexIpcApi";
import type { PublicNativeView } from "./opencodeNativeApi";
import { currentRemotePreferences, subscribeRemotePreferences } from "./remote-preferences";

type Side = "user" | "assistant";
type Message = SessionMessage | ProjectedMessage;

interface MessageActionRowProps {
  side: Side;
  copyText: string;
  timestampMs: number | null;
  showTime: boolean;
  showRole: boolean;
  label: string;
  testId?: string;
}

function pad(value: number) {
  return String(value).padStart(2, "0");
}

function messageTime(ms: number | null, role: string) {
  if (ms === null || !Number.isSafeInteger(ms) || ms <= 0) return null;
  const date = new Date(ms);
  if (!Number.isFinite(date.getTime())) return null;
  const now = new Date();
  const day = `${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
  const year = date.getFullYear();
  const clock = `${pad(date.getHours())}:${pad(date.getMinutes())}`;
  const full = `${role} · ${year}-${day} ${clock}:${pad(date.getSeconds())}`;
  const prefix =
    year !== now.getFullYear()
      ? `${year}-${day} `
      : date.toDateString() !== now.toDateString()
        ? `${day} `
        : "";
  return (
    <time
      dateTime={date.toISOString()}
      title={full}
      aria-label={full}
      className="shrink-0 whitespace-nowrap tabular-nums"
    >
      {prefix && <span className="@max-[15rem]:hidden">{prefix}</span>}
      {clock}
    </time>
  );
}

/** 操作行占用原复制键的高度，气泡是兄弟节点，行内日期不参与气泡宽度计算。 */
export function MessageActionRow({
  side,
  copyText,
  timestampMs,
  showTime,
  showRole,
  label,
  testId,
}: MessageActionRowProps) {
  const role = i18n.t(`mobile.msgRender.${side}`);
  const time = showTime ? messageTime(timestampMs, role) : null;
  const copy = <CopyButton text={copyText} label={label} variant="ghost" failureBelow />;
  return (
    <div
      data-testid={testId}
      data-message-actions={side}
      className={`@container flex w-full min-w-0 flex-wrap items-center gap-1 text-[length:var(--read-meta,12px)] leading-none text-[var(--mut)] ${side === "user" ? "mt-1 justify-end text-right" : "mt-1.5 justify-start"}`}
    >
      {side === "assistant" && copy}
      {side === "assistant" && time}
      {showRole && (
        <span data-testid="message-role" className="min-w-0 truncate">
          {role}
        </span>
      )}
      {side === "user" && time}
      {side === "user" && copy}
    </div>
  );
}

// 角色相同的工具、思考和系统提醒均不是正文。空占位不占用「各方最后一条」。
function messageSide(message: Message): Side | null {
  if (
    message.role === "user" &&
    ["user", "userMessage", "steeringUserMessage"].includes(message.kind)
  )
    return "user";
  if (message.role === "assistant" && ["assistant", "agentMessage"].includes(message.kind))
    return "assistant";
  return null;
}

interface ActionScope {
  tailKnown?: boolean;
  nativeIds?: PublicNativeView["messageIds"];
  nativeFiles?: PublicNativeView["files"];
}

/** 每个读取窗口仅订阅一次。通用页是含尾部的整页替换，Codex 已按 ID 合并历史与流式帧。
 *  OpenCode 会把同一原生记录拆成多个正文块，只在最后一个正文块后放整条操作行。 */
export function useMessageActions(
  messages: readonly Message[] | null | undefined,
  { tailKnown = true, nativeIds, nativeFiles }: ActionScope = {}
) {
  const preferences = useSyncExternalStore(
    subscribeRemotePreferences,
    currentRemotePreferences,
    currentRemotePreferences
  );
  const { rows, last } = useMemo(() => {
    type Row = { side: Side; text: string; anchor?: Message };
    const rows = new Map<Message, Row>();
    const last: Partial<Record<Side, Row>> = {};
    const blocks = new Map<string, Row>();
    for (const message of messages ?? []) {
      const side = messageSide(message);
      if (!side) continue;
      const text = "content" in message ? message.content : message.text;
      const id = "seq" in message ? nativeIds?.[message.seq] : undefined;
      const key = id ? `${side}:${id}` : undefined;
      const row: Row = (key && blocks.get(key)) || { side, text: "" };
      if (key) blocks.set(key, row);
      // 纯空白块可以是原始段落间隔，复制必须保留，但不能自成一行或移动末条位置。
      row.text += text;
      if (!text.trim()) {
        // 纯附件也是对话，但没有正文可复制。只看消息级附件，回合级图片总数不能作证。
        const hasAttachment =
          "seq" in message
            ? !!message.media?.length || !!nativeFiles?.[message.seq]?.length
            : !!message.artifacts?.length || (message.omittedArtifactCount ?? 0) > 0;
        if (hasAttachment) last[side] = row;
        continue;
      }
      if (row.anchor) rows.delete(row.anchor);
      row.anchor = message;
      rows.set(message, row);
      last[side] = row;
    }
    return { rows, last };
  }, [messages, nativeIds, nativeFiles]);

  return (message: Message) => {
    const row = rows.get(message);
    if (!row) return null;
    const { side, text } = row;
    const targeted = preferences.messageTime === "both" || preferences.messageTime === side;
    const inRange = preferences.messageTimeRange === "each" || (tailKnown && last[side] === row);
    return (
      <MessageActionRow
        side={side}
        copyText={text}
        timestampMs={message.ts}
        showTime={targeted && inRange}
        showRole={preferences.showMessageRole}
        label={i18n.t("mobile.msgRender.copy")}
        testId={
          "seq" in message
            ? `${side}-message-copy-${message.seq}`
            : `codex-${side}-copy-${message.id}`
        }
      />
    );
  };
}
