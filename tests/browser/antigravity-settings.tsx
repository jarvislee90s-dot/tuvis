// 仅供脱敏渲染截图使用：模拟 Tauri IPC，渲染简化后的 Antigravity 远程设置卡。
import ReactDOM from "react-dom/client";
import i18n from "@/i18n";
import "@/index.css";

const status = {
  shared: "auto-start",
  sharedEnabled: true,
  statusline: "managed",
  listener: "present",
  window: "verified",
  peer: "connected",
  body: "readable",
  send: "dev_test",
  owned: true,
  supported: true,
};
const instances = [
  {
    pid: 0,
    generation: 0,
    live: false,
    officialUrl: "https://antigravity.google.com/r/demo-instance",
  },
];
(window as unknown as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {
  invoke: async (cmd: string) => {
    if (cmd === "read_antigravity_cli_setup") return status;
    if (cmd === "read_antigravity_dev_test")
      return { buildAllowed: true, enabled: true, deviceKey: "", hostId: "demo", sessionId: "" };
    if (cmd === "list_antigravity_instances") return instances;
    return null;
  },
  transformCallback: () => 0,
  unregisterCallback: () => {},
  convertFileSrc: (p: string) => p,
};

void i18n.changeLanguage("zh").then(async () => {
  const { AntigravityRemoteSettingsCard } =
    await import("@/components/settings/AntigravityRemoteSettingsCard");
  ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
    <div className="mx-auto max-w-2xl bg-[var(--pg)] p-6 text-[var(--tx)]">
      <AntigravityRemoteSettingsCard />
    </div>
  );
  setTimeout(() => {
    document
      .querySelector('[data-testid="tool-config-header-antigravity"]')
      ?.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  }, 300);
});
