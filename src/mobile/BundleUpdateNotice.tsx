import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

const CHECK_INTERVAL = 60_000;

// 只认当前 Vite 移动入口。开发脚本、多个入口或代理返回的其他页面都不提示。
function entryScript(root: ParentNode) {
  const scripts = root.querySelectorAll<HTMLScriptElement>('script[type="module"][src]');
  if (scripts.length !== 1) return null;
  const path = scripts[0].getAttribute("src");
  return path && /^\/m\/assets\/mobile-[\w-]+\.js$/.test(path) ? path : null;
}

export default function BundleUpdateNotice({
  reload = () => window.location.reload(),
}: {
  reload?: () => void;
}) {
  const { t } = useTranslation();
  const [available, setAvailable] = useState<string | null>(null);
  const [dismissed, setDismissed] = useState<string | null>(null);

  useEffect(() => {
    const loaded = entryScript(document);
    if (!loaded) return;
    let lastCheck = -Infinity;
    let active: AbortController | undefined;

    async function check() {
      if (document.hidden || active || performance.now() - lastCheck < CHECK_INTERVAL) return;
      lastCheck = performance.now();
      const request = new AbortController();
      active = request;
      const timeout = window.setTimeout(() => request.abort(), 8000);
      try {
        const response = await fetch("/m/", {
          mode: "same-origin",
          cache: "no-store",
          redirect: "error",
          signal: request.signal,
        });
        if (
          !response.ok ||
          response.headers.get("content-type")?.split(";")[0].trim() !== "text/html"
        )
          return;
        // template 内容保持惰性，不执行脚本，也不加载其中的资源。
        const template = document.createElement("template");
        template.innerHTML = await response.text();
        if (request.signal.aborted) return;
        const latest = entryScript(template.content);
        if (latest) setAvailable(latest === loaded ? null : latest);
      } catch {
        // 断网或代理错误不干扰会话及配对状态。
      } finally {
        window.clearTimeout(timeout);
        active = undefined;
      }
    }
    document.addEventListener("visibilitychange", check);
    window.addEventListener("online", check);
    return () => {
      active?.abort();
      document.removeEventListener("visibilitychange", check);
      window.removeEventListener("online", check);
    };
  }, []);

  if (!available || dismissed === available) return null;
  return (
    <aside
      role="status"
      className="fixed inset-x-2 top-[calc(env(safe-area-inset-top,0px)+0.5rem)] z-[110] mx-auto flex max-w-sm flex-wrap items-center gap-2 rounded-xl border border-[var(--cb)] bg-[var(--cbg)] px-3 py-2 text-sm text-[var(--tx)] shadow-lg"
    >
      <span className="min-w-0 flex-1">{t("mobile.bundleUpdate.available")}</span>
      <button className="ui-button" onClick={() => setDismissed(available)}>
        {t("mobile.bundleUpdate.later")}
      </button>
      <button
        className="ui-button"
        onClick={() => {
          if (window.confirm(t("mobile.bundleUpdate.confirm"))) reload();
        }}
      >
        {t("mobile.bundleUpdate.reload")}
      </button>
    </aside>
  );
}
