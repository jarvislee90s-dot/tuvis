// TC14-01 独立入口。模块没有顶层动作。
// 仅由专用隔离宿主显式调用。宿主在 CLI 外部边界阻塞写入，负责核验账本和实际进程。
// 任何一步失败立即抛出，不重投。调用者只记阶段短码，不记录异常对象或原始请求。
import assert from "node:assert/strict";

export async function runIsolatedWhole({ page, origin, session, host, release, settled, capture }) {
  assert(/^http:\/\/127\.0\.0\.1:[1-9]\d{0,4}$/.test(origin));
  assert(/^agy:cli:\d+:\d+:window-a$/.test(session) && host);
  assert(new URL(page.url()).origin === origin && new URL(page.url()).pathname === "/m/");
  assert([release, settled, capture].every((fn) => typeof fn === "function"));
  const editor = page.locator("footer textarea");
  const send = page.locator("footer").getByRole("button", { name: "发送", exact: true });
  const confirmed = page.getByTestId("agy-confirm-observed");
  const ids = new Set();
  const writes = [];
  const observe = (req) => {
    if (!["GET", "HEAD"].includes(req.method())) writes.push(req);
  };
  page.on("request", observe);
  const endpoint = (r, path) =>
    r.url() === origin + "/m/api/v1/antigravity/" + path && r.request().method() === "POST";
  const conversation = page.getByTestId("message-area");
  const checkTarget = (receipt, id) =>
    receipt.hostId === host && receipt.sessionId === session && receipt.actionId === id;
  try {
    for (const sequence of [1, 2]) {
      const draft = "r6-a-" + sequence;
      await conversation.filter({ hasText: "r6-A-answer" }).waitFor();
      const body = await conversation.innerText();
      assert(body.includes("r6-A-answer") && !body.includes("r6-B-question"));
      await page.waitForFunction(
        () => document.querySelector("footer textarea")?.value === "",
        undefined,
        { timeout: 15000 }
      );
      await editor.fill(draft);
      // 此处只等待第一次可操作状态，不通过重试恢复已尝试的提交。
      await send.and(page.locator("button:enabled")).waitFor({ timeout: 20000 });
      await send.hover({ trial: true, timeout: 5000 });
      assert(await send.isEnabled());
      await capture(sequence, "ready");
      const [initial] = await Promise.all([
        page.waitForResponse((r) => endpoint(r, "actions"), { timeout: 15000 }),
        send.click({ timeout: 5000 }),
      ]);
      assert(
        initial.ok() && writes.length === 2 * sequence - 1 && writes.at(-1) === initial.request()
      );
      const submitted = initial.request().postDataJSON();
      const id = submitted.actionId;
      assert(typeof id === "string" && id.length > 0 && !ids.has(id));
      ids.add(id);
      assert(
        submitted.kind === "send" &&
          submitted.text === draft &&
          submitted.sessionId === session &&
          submitted.expectedHostId === host
      );
      const first = await initial.json();
      assert(checkTarget(first, id) && first.state === "checking");
      await page.locator("footer").getByText("正在核对送达情况", { exact: true }).first().waitFor();
      await capture(sequence, "checking");
      const observed = page.waitForResponse(
        async (r) => {
          const u = new URL(r.url());
          if (
            u.origin !== origin ||
            u.pathname !== "/m/api/v1/antigravity/receipt" ||
            r.request().method() !== "GET" ||
            u.searchParams.get("action_id") !== id ||
            u.searchParams.get("session_id") !== session ||
            !r.ok()
          )
            return false;
          const receipt = await r.json();
          return receipt.state === "observed" && checkTarget(receipt, id);
        },
        { timeout: 30000 }
      );
      // 匿名管道仅将本次动作交给测试宿主核验。先登记监听，避免快速响应漏采。
      await Promise.all([observed, release(sequence, id)]);
      await confirmed.waitFor();
      await capture(sequence, "observed");
      const [result] = await Promise.all([
        page.waitForResponse((r) => endpoint(r, "confirm"), { timeout: 15000 }),
        confirmed.click({ timeout: 5000 }),
      ]);
      assert(result.ok() && writes.length === 2 * sequence && writes.at(-1) === result.request());
      const choice = result.request().postDataJSON();
      const receipt = await result.json();
      assert(
        choice.actionId === id &&
          choice.kind === "observed" &&
          choice.sessionId === session &&
          choice.expectedHostId === host
      );
      assert(
        checkTarget(receipt, id) && receipt.state === "observed" && receipt.manualConfirmed === true
      );
      // 每次核销后必须拿到同一动作的正式记录、真实退出和资源回收证据。
      const proof = await settled(sequence, id);
      assert(
        proof.actionId === id &&
          proof.started === sequence &&
          proof.exited === sequence &&
          proof.active === 0 &&
          proof.holds === 0 &&
          proof.leases === 0 &&
          proof.addedInputs === sequence &&
          proof.addedAnswers === sequence &&
          proof.bDelta === 0 &&
          proof.cards === 2 &&
          proof.peak === 1
      );
      await conversation.filter({ hasText: draft }).waitFor({ timeout: 25000 });
      await conversation.filter({ hasText: "r6-answer-" + sequence }).waitFor({ timeout: 25000 });
      await capture(sequence, "settled");
    }
    assert(ids.size === 2 && writes.length === 4);
  } finally {
    page.off("request", observe);
  }
}
