// Node 22 提供 Web Stream API，但当前 Vitest/jsdom worker 不会把这些全局值
// 复制到测试环境；MSW 3 在模块加载时即读取它们。仅补齐缺失值，不覆盖 jsdom/Node 26 已有实现。
import * as streams from "node:stream/web";

const globals = globalThis as Record<string, unknown>;
const implementations = streams as unknown as Record<string, unknown>;
for (const key of ["ReadableStream", "WritableStream", "TransformStream"]) {
  if (typeof globals[key] === "undefined") {
    Object.defineProperty(globalThis, key, {
      configurable: true,
      writable: true,
      value: implementations[key],
    });
  }
}
