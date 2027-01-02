import fs from "node:fs";
import net from "node:net";
import os from "node:os";

// 仅建立一条无数据的回环连接。不接触 TUI API、会话或服务配置。
export default {
  id: "tuvis-test-local-extra",
  setup() {
    const root = process.env.R3_LIVE_ROOT;
    const port = Number(process.env.R3_EXTRA_PORT);
    if (
      !root ||
      !/^\/private\/tmp\/r3oc\.[a-zA-Z0-9]{6}$/.test(root) ||
      os.homedir() !== root + "/h" ||
      fs.readFileSync(root + "/.r3-owner", "utf8").trim() !== "isolated-r3-only" ||
      !Number.isInteger(port) ||
      port <= 0 ||
      port > 65535
    )
      return () => {};
    const peer = net.connect({ host: "127.0.0.1", port });
    peer.on("error", () => peer.destroy());
    return () => peer.destroy();
  },
};
