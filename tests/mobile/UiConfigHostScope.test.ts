// @vitest-environment node
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { installUiConfigTestDom } from "./uiConfigTestDom";
import {
  REMOTE_PREFERENCES_PENDING_SCOPE,
  remotePreferencesHostScope,
  setRemotePreferencesScope,
} from "@/mobile/remote-preferences";
import {
  applyInitialUiConfig,
  applyRemoteTheme,
  applyUiConfig,
  currentUiConfig,
  currentUiConfigSource,
  resetUiConfigForTests,
  type UiConfig,
} from "@/mobile/theme";

const ORIGIN = "http://127.0.0.1:4177";
const config = (daySkin: string, nightSkin: string): UiConfig => ({
  daySkin,
  nightSkin,
  font: "std",
  radius: 12,
  accent: "edge",
});
const hostA = config("lpure", "npure");
const hostB = config("lmist", "ndeep");

function useHost(hostId: string): void {
  setRemotePreferencesScope(remotePreferencesHostScope(ORIGIN, hostId));
  applyRemoteTheme("light");
}

beforeEach(() => {
  installUiConfigTestDom();
  localStorage.clear();
  setRemotePreferencesScope(REMOTE_PREFERENCES_PENDING_SCOPE);
  resetUiConfigForTests();
  delete document.documentElement.dataset.skin;
  delete document.documentElement.dataset.fontTheme;
  delete document.documentElement.dataset.radius;
});

afterEach(() => {
  setRemotePreferencesScope(REMOTE_PREFERENCES_PENDING_SCOPE);
  resetUiConfigForTests();
});

describe("UI-C：UiConfig 镜像按已核对主机隔离", () => {
  it("pending 不读同地址上一主机的全局镜像", () => {
    localStorage.setItem("mam-ui-config", JSON.stringify(hostA));
    applyInitialUiConfig();
    expect(currentUiConfig()).toBeNull();
    expect(currentUiConfigSource()).toBe("default");
    expect(document.documentElement.dataset.skin).toBeUndefined();
  });

  it("A→B 不复用 A；B→A 恢复 A 自己的镜像", () => {
    useHost("host-a");
    applyUiConfig(hostA);
    expect(localStorage.getItem("mam-ui-config")).toBeNull();

    useHost("host-b");
    applyInitialUiConfig();
    expect(currentUiConfig()).toBeNull();
    expect(currentUiConfigSource()).toBe("default");
    expect(document.documentElement.dataset.skin).toBeUndefined();

    applyUiConfig(hostB);
    useHost("host-a");
    applyInitialUiConfig();
    expect(currentUiConfig()).toEqual(hostA);
    expect(currentUiConfigSource()).toBe("mirror");

    useHost("host-b");
    applyInitialUiConfig();
    expect(currentUiConfig()).toEqual(hostB);
  });

  it("mobile.html 首帧脚本也不读取未归属的全局镜像", () => {
    localStorage.setItem("mam-ui-config", JSON.stringify(hostA));
    const html = readFileSync(resolve(__dirname, "../../mobile.html"), "utf8");
    const script = html.match(/<script>([\s\S]*?)<\/script>/)?.[1];
    expect(script).toBeTruthy();
    new Function(script as string)();
    expect(document.documentElement.dataset.skin).toBeUndefined();
  });

  it("断连只降低当前主机来源，不把另一主机的配置标成最近收到", () => {
    useHost("host-a");
    applyUiConfig(hostA);
    useHost("host-b");
    applyUiConfig(null);
    expect(currentUiConfig()).toBeNull();
    expect(currentUiConfigSource()).toBe("default");
  });
});
