import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import path from "path";

// T17：开发组件样板专用 Vite 配置（仅本地）。
//
// 与生产入口的隔离方式：
// - 生产移动构建仍由 vite.config.mobile.ts 固定输入 mobile.html；
// - 桌面构建 vite.config.ts 固定输入 index.html；
// - 本配置只构建 src/mobile/dev/gallery.html 到 dist-gallery/，不被任何发布脚本引用。
// 用法：pnpm dev:gallery（浏览器打开控制台输出的 /src/mobile/dev/gallery.html）。
export default defineConfig({
  plugins: [react(), tailwindcss()],
  // 样板不需要桌面 public/ 的提示音与图标（约 9.5MB）；只复用源码与 mobile.css。
  publicDir: false,
  resolve: { alias: { "@": path.resolve(import.meta.dirname, "./src") } },
  optimizeDeps: { entries: ["src/mobile/dev/gallery.html"] },
  server: { port: 4175, strictPort: false },
  build: {
    outDir: "dist-gallery",
    emptyOutDir: true,
    rollupOptions: {
      input: path.resolve(import.meta.dirname, "src/mobile/dev/gallery.html"),
    },
  },
});
