// T17：开发组件样板的浏览器入口（仅本地开发；生产 mobile.html 不引用本文件）。
//
// 与 src/mobile/main.tsx 的差异：
// - 不注册 PWA / 不拉 /host / /ui-config / 不解析配对；只应用浏览器镜像里的主题，
//   让样板首帧就落在外观配置上；
// - 不渲染 App，只渲染 RemoteUiGallery；所有区块共用生产 mobile.css。
import React from "react";
import ReactDOM from "react-dom/client";
import "../mobile.css";
import "@/i18n";
import { applyInitialTheme, applyInitialUiConfig } from "../theme";
import RemoteUiGallery from "./RemoteUiGallery";

applyInitialTheme();
applyInitialUiConfig();

const root = document.getElementById("root");
if (root !== null) {
  ReactDOM.createRoot(root).render(
    <React.StrictMode>
      <RemoteUiGallery />
    </React.StrictMode>
  );
}
