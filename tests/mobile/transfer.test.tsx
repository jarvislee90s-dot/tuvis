// 文件传输进度（Task 10 §C5）：下行流式读进度 + 上行 XHR 进度 + 通道装饰端点。
// fetch 全量 stub（盖过 setup.ts 的 msw）——transfer.test 与 api.test.ts 同款纪律。
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, afterAll, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/i18n";
import { fetchFile, uploadAttachment } from "@/mobile/api";
import { attachmentMime, isImageFile, MAX_ATTACHMENT_BYTES } from "@/mobile/attachments";
import FilePanel from "@/mobile/FilePanel";
import FilePreview from "@/mobile/FilePreview";
import { etaRemainingText, formatBytes, transferRateBps } from "@/mobile/board-logic";
import type { SessionFileEntry } from "@/mobile/api";

// 文案走 mobile.* 双语键后按 zh 断言（Board.test 同款：显式引入并固定中文）。
// 只 changeLanguage 不够：jsdom 默认 en-US 会在语言重评估时翻回 en——浏览器
// 语言一并钉到 zh（language-toggle 同款）
import { pinZhNavigator } from "./pinZhNavigator";
import {
  DEFAULT_TEST_HOST_ID,
  installConfirmedTarget,
  resetConfirmedTarget,
} from "./support/confirmedTarget";

const identity = { expectedHostId: DEFAULT_TEST_HOST_ID, agentType: "claude" };
let unpinZh: () => void;

beforeAll(async () => {
  unpinZh = await pinZhNavigator();
});

afterAll(() => {
  unpinZh();
});

// C04 / C-1：上传需完整目标身份（主机 + 工具）；未确认时按契约 fail-closed。
beforeEach(() => installConfirmedTarget({ sessions: [["s1", "claude"]] }));

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  resetConfirmedTarget();
});

/** jsdom 无 createObjectURL（图片分支落 object URL）——与 FilePreview.test.tsx 同款桩 */
Object.defineProperty(URL, "createObjectURL", {
  value: () => "blob:mock-url",
  configurable: true,
  writable: true,
});
Object.defineProperty(URL, "revokeObjectURL", {
  value: () => {},
  configurable: true,
  writable: true,
});

function pngBytes(width = 1, height = 1, totalBytes?: number): Uint8Array {
  const source = Uint8Array.from(
    atob(
      "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
    ),
    (char) => char.charCodeAt(0)
  );
  const bytes = new Uint8Array(totalBytes ?? source.byteLength);
  bytes.set(source);
  const view = new DataView(bytes.buffer);
  view.setUint32(16, width);
  view.setUint32(20, height);
  return bytes;
}

function putAscii(bytes: Uint8Array, offset: number, text: string): void {
  for (let index = 0; index < text.length; index += 1) {
    bytes[offset + index] = text.charCodeAt(index);
  }
}

describe("下行进度：fetchFile 流式读（§C5）", () => {
  it("下行按累计字节回调进度（分块流）", async () => {
    const image = pngBytes(1, 1, 250);
    const chunks = [image.subarray(0, 100), image.subarray(100)];
    const fake = {
      ok: true,
      headers: new Headers({ "content-type": "image/png", "content-length": "250" }),
      body: new ReadableStream({
        start(c) {
          chunks.forEach((x) => c.enqueue(x));
          c.close();
        },
      }),
    };
    const seen: Array<[number, number | null]> = [];
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue(fake));
    await fetchFile("s1", "/tmp/a.png", {
      identity,
      onProgress: (loaded, total) => seen.push([loaded, total]),
    });
    expect(seen).toEqual([
      [100, 250],
      [250, 250],
    ]);
  });

  it("content-length 缺失（隧道不透传）→ total 回调 null（UI 不编假百分比）", async () => {
    const fake = {
      ok: true,
      headers: new Headers({ "content-type": "image/png" }),
      body: new ReadableStream({
        start(c) {
          c.enqueue(pngBytes());
          c.close();
        },
      }),
    };
    const seen: Array<[number, number | null]> = [];
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue(fake));
    await fetchFile("s1", "/tmp/a.png", {
      identity,
      onProgress: (loaded, total) => seen.push([loaded, total]),
    });
    expect(seen).toEqual([[68, null]]);
  });

  /** FilePreview 渲染（makeSession 与 FilePreview.test.tsx 同款最小夹具） */
  function renderPreview(filePath: string) {
    const session = {
      id: "sess-1",
      agentType: "claude",
      projectName: "proj",
      projectPath: "/tmp/proj",
      title: null,
      gitBranch: null,
      githubUrl: null,
      status: "processing",
      lastMessage: null,
      lastMessageRole: null,
      lastActivityAt: "2026-09-15T00:00:00Z",
      pid: 1,
      cpuUsage: 0,
      activeSubagentCount: 0,
      form: "cli",
      jumpSupported: false,
      unread: false,
    } as SessionT;
    render(
      <FilePreview session={session} filePath={filePath} mode="fullscreen" onClose={() => {}} />
    );
  }
  type SessionT = import("@/types/session").Session;

  it("FilePreview 加载态显示已传字节 + 百分比（下行进度 UI 落点）", async () => {
    // 分块流 + 门闩：第一块到达后停在 loading（进度可见），放行后完成。
    // pull 是状态机：两块发完即 close——不 close 会被再次 pull 无限 enqueue（OOM 实锤）
    let release: (() => void) | null = null;
    const gate = new Promise<void>((r) => {
      release = r;
    });
    let sent = 0;
    const fake = {
      ok: true,
      headers: new Headers({ "content-type": "image/png", "content-length": "250" }),
      body: new ReadableStream({
        async pull(c) {
          if (sent === 0) {
            sent = 1;
            c.enqueue(pngBytes(1, 1, 250).subarray(0, 100));
          } else if (sent === 1) {
            sent = 2;
            await gate;
            c.enqueue(pngBytes(1, 1, 250).subarray(100));
          } else {
            c.close();
          }
        },
      }),
    };
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue(fake));
    renderPreview("/tmp/pic.png");
    // 第一块已计：进度文本出现（100 B / 250 B · 40%）
    const text = await screen.findByTestId("preview-progress-text");
    expect(text.textContent).toContain("100 B");
    expect(text.textContent).toContain("250 B");
    expect(text.textContent).toContain("40%");
    // 放行 → 完成 → 进度让位图片
    release!();
    await screen.findByTestId("preview-image");
  });
});

describe("图片压缩字节与解码尺寸双预算", () => {
  function jpegBytes(): Uint8Array {
    return Uint8Array.from([
      0xff, 0xd8, 0xff, 0xc0, 0x00, 0x11, 0x08, 0x00, 0x01, 0x00, 0x01, 0x03, 0x01, 0x11, 0x00,
      0x02, 0x11, 0x01, 0x03, 0x11, 0x01, 0xff, 0xd9,
    ]);
  }

  function gifBytes(): Uint8Array {
    const bytes = new Uint8Array(10);
    putAscii(bytes, 0, "GIF89a");
    const view = new DataView(bytes.buffer);
    view.setUint16(6, 1, true);
    view.setUint16(8, 1, true);
    return bytes;
  }

  function webpBytes(variant: "VP8X" | "VP8 " | "VP8L"): Uint8Array {
    const bytes = new Uint8Array(30);
    putAscii(bytes, 0, "RIFF");
    putAscii(bytes, 8, "WEBP");
    putAscii(bytes, 12, variant);
    const view = new DataView(bytes.buffer);
    if (variant === "VP8X") {
      // width/height 均为 24-bit little-endian 的 dimension−1。
      bytes[24] = 0;
      bytes[27] = 0;
    } else if (variant === "VP8 ") {
      bytes.set([0x9d, 0x01, 0x2a], 23);
      view.setUint16(26, 1, true);
      view.setUint16(28, 1, true);
    } else {
      bytes[20] = 0x2f;
      view.setUint32(21, 0, true); // 1×1：width−1 / height−1 都是 0。
    }
    return bytes;
  }

  function bmpBytes(): Uint8Array {
    const bytes = new Uint8Array(54);
    putAscii(bytes, 0, "BM");
    const view = new DataView(bytes.buffer);
    view.setUint32(14, 40, true);
    view.setInt32(18, 1, true);
    view.setInt32(22, 1, true);
    return bytes;
  }

  function icoBytes(): Uint8Array {
    const bytes = new Uint8Array(62);
    const view = new DataView(bytes.buffer);
    view.setUint16(2, 1, true); // icon
    view.setUint16(4, 1, true); // one directory entry
    bytes[6] = 1;
    bytes[7] = 1;
    view.setUint32(14, 40, true); // payload bytes
    view.setUint32(18, 22, true); // payload offset
    view.setUint32(22, 40, true); // BITMAPINFOHEADER
    view.setInt32(26, 1, true);
    view.setInt32(30, 2, true); // ICO DIB includes XOR + AND mask height.
    return bytes;
  }

  it("既有 PNG/JPEG/GIF/WebP/BMP/SVG/ICO 仍可从尺寸头安全预览", async () => {
    const fixtures: Array<[string, Uint8Array]> = [
      ["image/png", pngBytes()],
      ["image/jpeg", jpegBytes()],
      ["image/gif", gifBytes()],
      ["image/webp", webpBytes("VP8X")],
      ["image/webp", webpBytes("VP8 ")],
      ["image/webp", webpBytes("VP8L")],
      ["image/bmp", bmpBytes()],
      ["image/svg+xml", new TextEncoder().encode('<svg width="1" height="1"></svg>')],
      ["image/x-icon", icoBytes()],
    ];
    for (const [mime, bytes] of fixtures) {
      vi.stubGlobal(
        "fetch",
        vi.fn(async () => new Response(bytes, { headers: { "content-type": mime } }))
      );
      await expect(fetchFile("s1", "/tmp/image", { identity })).resolves.toMatchObject({
        kind: "image",
        mime,
        url: "blob:mock-url",
      });
    }
  });

  it("尺寸未知/畸形或像素超预算均拒绝，且恰 20 MiB 仍放行", async () => {
    const createObjectURL = vi.fn(() => "blob:budget-test");
    Object.defineProperty(URL, "createObjectURL", {
      value: createObjectURL,
      configurable: true,
      writable: true,
    });
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response("not a png", { headers: { "content-type": "image/png" } }))
    );
    await expect(fetchFile("s1", "/tmp/bad.png", { identity })).rejects.toMatchObject({
      data: { error: "image_dimensions_unknown" },
    });
    expect(createObjectURL).not.toHaveBeenCalled();

    for (const [width, height] of [
      [16_385, 1],
      [4_097, 4_096],
    ]) {
      vi.stubGlobal(
        "fetch",
        vi.fn(
          async () =>
            new Response(pngBytes(width, height), { headers: { "content-type": "image/png" } })
        )
      );
      await expect(fetchFile("s1", "/tmp/bomb.png", { identity })).rejects.toMatchObject({
        data: { error: "image_pixel_budget" },
      });
    }
    expect(createObjectURL).not.toHaveBeenCalled();

    vi.stubGlobal(
      "fetch",
      vi.fn(
        async () =>
          new Response(pngBytes(1, 1, MAX_ATTACHMENT_BYTES), {
            headers: { "content-type": "image/png" },
          })
      )
    );
    await expect(fetchFile("s1", "/tmp/exact.png", { identity })).resolves.toMatchObject({
      kind: "image",
    });
    expect(createObjectURL).toHaveBeenCalledTimes(1);

    vi.stubGlobal(
      "fetch",
      vi.fn(
        async () =>
          new Response(pngBytes(), {
            headers: {
              "content-type": "image/png",
              "content-length": String(MAX_ATTACHMENT_BYTES + 1),
            },
          })
      )
    );
    await expect(fetchFile("s1", "/tmp/over.png", { identity })).rejects.toMatchObject({
      data: { error: "too_large" },
    });
    expect(createObjectURL).toHaveBeenCalledTimes(1);

    // 无 Content-Length 时也在实际流越过上限的那一块拒绝，而非先完整聚合。
    const firstMiB = pngBytes(1, 1, 1024 * 1024);
    const repeatedMiB = new Uint8Array(1024 * 1024);
    let sentMiB = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(
        async () =>
          new Response(
            new ReadableStream({
              pull(controller) {
                if (sentMiB < 20) {
                  controller.enqueue(sentMiB === 0 ? firstMiB : repeatedMiB);
                  sentMiB += 1;
                } else {
                  controller.enqueue(new Uint8Array(1));
                  controller.close();
                }
              },
            }),
            { headers: { "content-type": "image/png" } }
          )
      )
    );
    await expect(fetchFile("s1", "/tmp/growing.png", { identity })).rejects.toMatchObject({
      data: { error: "too_large" },
    });
    expect(createObjectURL).toHaveBeenCalledTimes(1);

    Object.defineProperty(URL, "createObjectURL", {
      value: () => "blob:mock-url",
      configurable: true,
      writable: true,
    });
  });
});

describe("进度纯函数（board-logic，上下行进度 UI 共用）", () => {
  it("formatBytes：B/KB/MB 分档", () => {
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(512)).toBe("512 B");
    expect(formatBytes(1024)).toBe("1.0 KB");
    expect(formatBytes(6.4 * 1024 * 1024)).toBe("6.4 MB");
  });

  it("transferRateBps：跨度不足 / 零前进 → null（不编假速率）", () => {
    expect(transferRateBps({ loaded: 0, atMs: 0 }, { loaded: 100, atMs: 100 })).toBeNull();
    expect(transferRateBps({ loaded: 100, atMs: 0 }, { loaded: 100, atMs: 5000 })).toBeNull();
    expect(transferRateBps({ loaded: 100, atMs: 0 }, { loaded: 1100, atMs: 1000 })).toBe(1000);
  });

  it("etaRemainingText：total/rate 未知 → null；<90s 按秒，否则按分钟", () => {
    expect(etaRemainingText(100, null, 1000)).toBeNull();
    expect(etaRemainingText(100, 1100, null)).toBeNull();
    expect(etaRemainingText(100, 1100, 1000)).toBe("预计剩余 ~1 秒");
    expect(etaRemainingText(0, 300 * 1024 * 1024, 1024 * 1024)).toBe("预计剩余 ~5 分钟");
  });
});

/** FilePanel 渲染助手（FilePanel.test.tsx 同款回调 mock；mode/onModeChange/onClose 等顶栏收编 props 已删） */
function renderPanel(entries: SessionFileEntry[]) {
  render(
    <FilePanel
      entries={entries}
      truncated={false}
      scope={200}
      loading={false}
      onScopeChange={() => {}}
      onOpenFile={() => {}}
    />
  );
}

function entry(path: string): SessionFileEntry {
  return { path, lastSeq: 1, lastTs: 1_700_000_000_000, hits: 1, modified: true };
}

describe("带宽受限提示 + 满速升级指引（§C5，装饰不进安全判定）", () => {
  it("limited=true → 面板底部出现带宽提示（是通道限制不是故障 + Tailscale 升级指引）", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(
        async () =>
          new Response(
            JSON.stringify({ via: "quick", limited: true, est_mbps_down: 1.8, est_mbps_up: 0.8 }),
            {
              status: 200,
            }
          )
      )
    );
    renderPanel([entry("/p/a.rs")]);
    const note = await screen.findByTestId("panel-bw-note");
    expect(note.textContent).toContain("通道限制");
    expect(note.textContent).toContain("不是故障");
    expect(note.textContent).toContain("Tailscale");
    // 按实测速率预估耗时（20 MB 参考：下行 20*8/1.8/60≈1.5 分钟 / 上行 ≈3.3 分钟）
    expect(note.textContent).toContain("1.5");
    expect(note.textContent).toContain("3.3");
  });

  it("limited=false（局域网直连）→ 不出现提示", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(
        async () =>
          new Response(
            JSON.stringify({ via: "lan", limited: false, est_mbps_down: 0, est_mbps_up: 0 }),
            {
              status: 200,
            }
          )
      )
    );
    renderPanel([entry("/p/a.rs")]);
    await screen.findByTestId("panel-preview-help"); // 挂载拉取已落定
    expect(screen.queryByTestId("panel-bw-note")).toBeNull();
  });

  it("畸形载荷（limited=true 但 est=0）→ 不出现提示（不渲染 Infinity 分钟）", async () => {
    // 畸形/未测得速率的载荷：limited 仍真但 est 全零——按原式 (20*8)/0/60 会得出
    // 「Infinity 分钟」；守卫口径：est 任一 ≤0 一律不渲染横幅（无数据不如不提示）
    vi.stubGlobal(
      "fetch",
      vi.fn(
        async () =>
          new Response(
            JSON.stringify({ via: "quick", limited: true, est_mbps_down: 0, est_mbps_up: 0 }),
            {
              status: 200,
            }
          )
      )
    );
    renderPanel([entry("/p/a.rs")]);
    await screen.findByTestId("panel-preview-help"); // 挂载拉取已落定
    expect(screen.queryByTestId("panel-bw-note")).toBeNull();
  });

  it("拉取失败（网络异常 / 403 设备失效）→ 静默不渲染（装饰能力不阻塞面板）", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response("", { status: 403 }))
    );
    renderPanel([entry("/p/a.rs")]);
    await screen.findByTestId("panel-preview-help");
    expect(screen.queryByTestId("panel-bw-note")).toBeNull();
  });
});

describe("上行进度：uploadAttachment 换 XHR（§C5）", () => {
  it("慢速上传持续有进展可超过一分钟，收到回执后清除超时", async () => {
    vi.useFakeTimers();
    const abort = vi.fn();
    class SlowXHR {
      upload = { onprogress: null as null | ((e: ProgressEvent) => void) };
      onload: (() => void) | null = null;
      status = 200;
      responseText = JSON.stringify({ path: "/saved", size: 10 });
      open() {}
      setRequestHeader() {}
      abort = abort;
      send() {
        setTimeout(() => {
          this.upload.onprogress?.(new ProgressEvent("progress", { loaded: 5, total: 10 }));
        }, 45_000);
        setTimeout(() => this.onload?.(), 90_000);
      }
    }
    vi.stubGlobal("XMLHttpRequest", SlowXHR);
    try {
      const result = uploadAttachment("s1", new File(["1234567890"], "slow.bin"), { identity });
      await vi.advanceTimersByTimeAsync(150_000);
      await expect(result).resolves.toMatchObject({ path: "/saved" });
      expect(abort).not.toHaveBeenCalled();
    } finally {
      vi.useRealTimers();
    }
  });

  it("上传进度回调必须在 send() 之前注册（否则收不到事件）", async () => {
    const order: string[] = [];
    class FakeXHR {
      upload = { onprogress: null as null | ((e: ProgressEvent) => void) };
      onload: ((e: ProgressEvent) => void) | null = null;
      open() {
        order.push("open");
      }
      send() {
        order.push("send");
        this.upload.onprogress?.(new ProgressEvent("progress", { loaded: 5, total: 10 }));
        // 简报夹具不结算 promise 会令任何正确实现都挂起——补一发 load 结束
        this.onload?.(new ProgressEvent("load"));
      }
      setRequestHeader() {}
      get status() {
        return 200;
      }
      get responseText() {
        return "{}";
      }
    }
    vi.stubGlobal("XMLHttpRequest", FakeXHR as unknown as typeof XMLHttpRequest);
    const seen: number[] = [];
    await uploadAttachment("s1", new File([new Uint8Array(10)], "a.bin"), {
      identity,
      onProgress: (loaded) => {
        order.push("progress");
        seen.push(loaded);
      },
    });
    expect(seen).toEqual([5]);
    // 「注册早于 send」的编码修正（简报断言字面恒假，报告已披露）：progress 事件在
    // send() 内部、"send" 入栈**之后**同步触发 → indexOf("progress") 恒等于
    // indexOf("send")+1，`< indexOf("send")+1` 永不成立。改用组合表达同一意图：
    // ① seen=[5] —— 若 onprogress 注册晚于 send()，假体的 upload.onprogress 在
    //    事件触发时仍是 null，事件被丢弃、seen 为空（这是「注册早于 send」的硬证据）；
    // ② progress 在 send 之后入栈 —— 事件确实在 send 期间到达（而非事后补发）。
    expect(order.indexOf("progress")).toBeGreaterThan(order.indexOf("send"));
  });
});

describe("附件原始字节边界与 TIFF 身份", () => {
  it("limit−1 / limit 可上传，limit+1 在创建 XHR 前拒绝且不设合计限额", async () => {
    class BoundaryXHR {
      static sent: number[] = [];
      upload = { onprogress: null as null | ((event: ProgressEvent) => void) };
      onload: ((event: ProgressEvent) => void) | null = null;
      status = 200;
      responseText = JSON.stringify({ path: "/tmp/boundary", size: 1 });
      open() {}
      setRequestHeader() {}
      send(file: File) {
        BoundaryXHR.sent.push(file.size);
        this.onload?.(new ProgressEvent("load"));
      }
    }
    vi.stubGlobal("XMLHttpRequest", BoundaryXHR as unknown as typeof XMLHttpRequest);
    for (const size of [MAX_ATTACHMENT_BYTES - 1, MAX_ATTACHMENT_BYTES]) {
      await uploadAttachment("s1", new File([new Uint8Array(size)], `${size}.bin`), { identity });
    }
    expect(BoundaryXHR.sent).toEqual([MAX_ATTACHMENT_BYTES - 1, MAX_ATTACHMENT_BYTES]);
    const expectedCopy = i18n.t("mobile.composer.attachmentTooLarge");
    await expect(
      uploadAttachment("s1", new File([new Uint8Array(MAX_ATTACHMENT_BYTES + 1)], "over.bin"), {
        identity,
      })
    ).rejects.toMatchObject({
      status: 413,
      message: expectedCopy,
      data: { error: "too_large" },
    });
    expect(expectedCopy).toContain("20 MiB");
    expect(expectedCopy).toContain("20,971,520");
    expect(expectedCopy).not.toContain("too_large");
    expect(expectedCopy).not.toContain("session-attachment 413");
    expect(BoundaryXHR.sent).toHaveLength(2);
  });

  it("服务器 413 与客户端预检显示同一份本地化 20 MiB 说明", async () => {
    class Server413XHR {
      static sent = 0;
      upload = { onprogress: null as null | ((event: ProgressEvent) => void) };
      onload: ((event: ProgressEvent) => void) | null = null;
      status = 413;
      responseText = JSON.stringify({ error: "too_large" });
      open() {}
      setRequestHeader() {}
      send() {
        Server413XHR.sent += 1;
        this.onload?.(new ProgressEvent("load"));
      }
    }
    vi.stubGlobal("XMLHttpRequest", Server413XHR as unknown as typeof XMLHttpRequest);
    const error = await uploadAttachment("s1", new File(["small"], "small.bin"), {
      identity,
    }).catch((reason: unknown) => reason);
    expect(error).toMatchObject({
      status: 413,
      message: i18n.t("mobile.composer.attachmentTooLarge"),
      data: { error: "too_large" },
    });
    const message = error instanceof Error ? error.message : String(error);
    expect(message).toContain("20 MiB");
    expect(message).toContain("20,971,520");
    expect(message).not.toBe("too_large");
    expect(message).not.toContain("session-attachment 413");
    expect(Server413XHR.sent).toBe(1);
  });

  it("tif/tiff 扩展名在空或错误浏览器 MIME 下仍标 image/tiff，不新增容量档", () => {
    for (const file of [
      new File(["x"], "scan.tif", { type: "" }),
      new File(["x"], "scan.TIFF", { type: "text/plain" }),
    ]) {
      expect(attachmentMime(file)).toBe("image/tiff");
      expect(isImageFile(file)).toBe(true);
    }
    expect(attachmentMime(new File(["x"], "photo.png", { type: "image/png" }))).toBe("image/png");
    expect(isImageFile(new File(["x"], "notes.txt", { type: "" }))).toBe(false);
  });
});
