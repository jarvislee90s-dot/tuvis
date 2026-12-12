import { afterEach, describe, expect, it, vi } from "vitest";
import { attachmentMime, isImageFile, MAX_ATTACHMENT_BYTES } from "@/mobile/attachments";
import { uploadAttachment } from "@/mobile/api";

afterEach(() => vi.unstubAllGlobals());
const identity = { agentType: "claude", expectedHostId: "host" };

describe("附件上传大小与图片身份", () => {
  it.each([-1, 0])("上限偏移 %i 字节时允许发送", async (offset) => {
    const send = vi.fn();
    class MockXhr {
      upload = {};
      open = vi.fn();
      setRequestHeader = vi.fn();
      send = send;
    }
    vi.stubGlobal("XMLHttpRequest", MockXhr);
    const file = new File([], "file.txt");
    Object.defineProperty(file, "size", { value: MAX_ATTACHMENT_BYTES + offset });
    void uploadAttachment("session", file, { identity });
    expect(MAX_ATTACHMENT_BYTES).toBe(20 * 1024 * 1024);
    expect(send).toHaveBeenCalledOnce();
  });

  it("超过上限一字节时拒绝且不创建请求", async () => {
    const xhr = vi.fn();
    vi.stubGlobal("XMLHttpRequest", xhr);
    const file = new File([], "file.txt");
    Object.defineProperty(file, "size", { value: MAX_ATTACHMENT_BYTES + 1 });
    await expect(uploadAttachment("session", file, { identity })).rejects.toMatchObject({
      status: 413,
    });
    expect(xhr).not.toHaveBeenCalled();
  });

  it.each(["scan.tif", "scan.tiff", "SCAN.TIF", "scan.TIFF"])(
    "缺少 MIME 时 %s 仍是 TIFF 图片",
    (name) => {
      const file = new File([], name);
      expect(attachmentMime(file)).toBe("image/tiff");
      expect(isImageFile(file)).toBe(true);
    }
  );

  it("普通文件不被识别为图片", () => {
    expect(isImageFile(new File([], "notes.txt", { type: "text/plain" }))).toBe(false);
  });
});
