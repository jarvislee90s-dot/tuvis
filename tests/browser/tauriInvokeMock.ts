// 仅供 tests/browser 的 Vite alias；生产移动/桌面包都不引用本文件。
export async function invoke(command: string): Promise<unknown> {
  const calls = ((window as unknown as { __saveCalls: number }).__saveCalls ?? 0) as number;
  if (command === "get_setting") return null;
  if (command === "set_setting") {
    (window as unknown as { __saveCalls: number }).__saveCalls = calls + 1;
    if ((window as unknown as { __saveShouldFail?: boolean }).__saveShouldFail !== false) {
      throw new Error("disk full");
    }
  }
  return null;
}

// 其他被测模块若经同一 core 包导入事件 API，也保持无害的测试替身。
export async function addPluginListener(): Promise<() => void> {
  return () => {};
}
