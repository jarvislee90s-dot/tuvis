import { afterEach, beforeEach, describe, expect, it } from "vitest";
import {
  beginRemoteAppearanceSave,
  currentRemoteAppearanceState,
  DEFAULT_REMOTE_APPEARANCE,
  finishRemoteAppearanceSave,
  resetRemoteAppearanceForTests,
  setRemoteAppearanceScope,
  updateRemoteAppearance,
} from "@/mobile/remote-appearance";
import { remotePreferencesHostScope, setRemotePreferencesScope } from "@/mobile/remote-preferences";
import { startRemoteUiConfigSync } from "@/mobile/ui-config-sync";

const hostA = remotePreferencesHostScope("http://localhost", "host-a");
const hostB = remotePreferencesHostScope("http://localhost", "host-b");

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

beforeEach(() => {
  resetRemoteAppearanceForTests();
  setRemotePreferencesScope(hostA);
  setRemoteAppearanceScope(hostA);
});
afterEach(() => {
  setRemotePreferencesScope(null);
  resetRemoteAppearanceForTests();
});

describe("外观读取竞态", () => {
  it("切换主机后旧主机的迟到读回应被丢弃", async () => {
    const pending = deferred<typeof DEFAULT_REMOTE_APPEARANCE & { hostId: string }>();
    const sync = startRemoteUiConfigSync({ immediate: false, fetchConfig: () => pending.promise });
    const request = sync.refresh();
    setRemoteAppearanceScope(hostB);
    setRemotePreferencesScope(hostB);
    pending.resolve({ ...DEFAULT_REMOTE_APPEARANCE, theme: "dark", hostId: "host-a" });
    expect(await request).toBe(false);
    expect(currentRemoteAppearanceState().draft).toEqual(DEFAULT_REMOTE_APPEARANCE);
    sync.stop();
  });

  it("保存成功后迟到的旧读取不能覆盖已保存基线", async () => {
    const pending = deferred<typeof DEFAULT_REMOTE_APPEARANCE & { hostId: string }>();
    const sync = startRemoteUiConfigSync({ immediate: false, fetchConfig: () => pending.promise });
    const request = sync.refresh();
    updateRemoteAppearance({ theme: "dark" });
    const ticket = beginRemoteAppearanceSave();
    expect(ticket).not.toBeNull();
    expect(finishRemoteAppearanceSave(ticket!, "saved", ticket!.snapshot)).toBe(true);
    pending.resolve({ ...DEFAULT_REMOTE_APPEARANCE, theme: "light", hostId: "host-a" });
    expect(await request).toBe(false);
    expect(currentRemoteAppearanceState()).toMatchObject({
      draft: { theme: "dark" },
      saved: { theme: "dark" },
      saveState: "saved",
    });
    sync.stop();
  });
});
