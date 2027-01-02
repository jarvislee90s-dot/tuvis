const { test } = require("node:test");
const assert = require("node:assert/strict");
const { matchesBoard, allows, matchesView } = require("./browser.cjs");
const rows = ["x", "y", "x"].map((id, i) => ({ id, pid: i + 1, windowIdentity: "w" + i }));
const cards = rows.map(({ id, pid, windowIdentity }) => ({
  id,
  label: "窗口 " + pid,
  windowIdentity,
}));
test("同会话双窗必须能从可见标签逐一对应 SSE 和列表", () => {
  assert.ok(matchesBoard(rows, cards));
  for (const bad of [{ label: null }, { label: "窗口 3" }, { windowIdentity: "w2" }, { id: "y" }]) {
    assert.ok(!matchesBoard(rows, [{ ...cards[0], ...bad }, ...cards.slice(1)]));
  }
  assert.ok(!matchesBoard(rows.slice(1), cards));
  assert.ok(
    !matchesBoard(
      rows.map((r) => ({ ...r, id: "x" })),
      cards.map((r) => ({ ...r, id: "x" }))
    )
  );
});
test("仅放行同源 /m 读取与首次配对", () => {
  const o = "http://127.0.0.1:1234",
    pair = o + "/m/api/v1/pair/pin";
  assert.ok(allows(o, "GET", o + "/m/", 0));
  assert.ok(allows(o, "POST", pair, 0));
  for (const [method, url, n] of [
    ["GET", o + "1/m/", 0],
    ["GET", o + "/more", 0],
    ["POST", pair, 1],
    ["POST", pair + "?x", 0],
    ["POST", o + "/m/api/v1/opencode/action", 0],
    ["DELETE", pair, 0],
  ])
    assert.ok(!allows(o, method, url, n));
});
test("详情请求的原窗和会话、原生共享归属均须成立", () => {
  const url = "http://127.0.0.1:1234/m/api/v1/opencode/view?session_id=x&windowIdentity=w0";
  const v = {
    route: "opencode_native",
    sessionId: "x",
    attributionTrack: "physical_v2",
    admissionEvidence: { sharedSession: true },
    bindingToken: "fixture",
  };
  assert.ok(matchesView(cards[0], url, v));
  assert.ok(!matchesView(cards[2], url, v));
  for (const bad of [
    { sessionId: "y" },
    { route: "legacy" },
    { bindingToken: "" },
    { admissionEvidence: {} },
    { attributionTrack: null },
  ])
    assert.ok(!matchesView(cards[0], url, { ...v, ...bad }));
});
test("异常诊断只保留白名单类别和本树资产栈坐标", () => {
  const { classify } = require("./browser.cjs");
  const assets = new Map([["http://example.invalid/m/assets/bundle.js", true]]);
  assert.deepEqual(
    classify(
      {
        name: "PRIVATE",
        message: "PRIVATE",
        stack:
          "PRIVATE\n    at PRIVATE (http://example.invalid/m/assets/bundle.js:14:1234)\n    at http://example.invalid/other.js:1:9",
      },
      assets
    ),
    { name: "other", reason: "other", frames: [[14, 1234]] }
  );
  assert.deepEqual(
    classify(
      {
        name: "Error",
        message: "Protocol error (Fetch.continueRequest): Invalid InterceptionId. PRIVATE",
      },
      assets
    ),
    { name: "Error", reason: "invalid-interception", frames: [] }
  );
});
test("仅同源已取消的只读响应无需继续，重定向始终拦截", () => {
  const { responseAction } = require("./browser.cjs");
  const origin = "http://127.0.0.1:1234";
  const request = { method: "GET", url: origin + "/m/api/v1/opencode/events" };
  const aborted = { request, responseErrorReason: "Aborted", networkId: "stream" };
  assert.equal(responseAction(origin, aborted), "invalid");
  for (const bad of [
    { responseErrorReason: "Failed" },
    { networkId: null },
    { request: { ...request, method: "POST" } },
    { request: { ...request, url: origin + "1/m/" } },
  ])
    assert.equal(responseAction(origin, { ...aborted, ...bad }), "invalid");
  assert.equal(responseAction(origin, { ...aborted, responseStatusCode: 302 }), "block");
  assert.equal(responseAction(origin, { request, responseStatusCode: 200 }), "continue");
});
test("网络诊断只输出确切同源 API 枚举，不含查询、身份和未知原因", () => {
  const { networkDiagnostic } = require("./browser.cjs");
  const origin = "http://127.0.0.1:1234";
  const request = { method: "GET", url: origin + "/m/api/v1/opencode/view?private=secret" };
  assert.deepEqual(networkDiagnostic(origin, { request, responseErrorReason: "Failed" }), {
    endpoint: "opencode/view",
    method: "GET",
    reason: "Failed",
  });
  for (const url of [origin + "1/m/api/v1/opencode/view", request.url.split("?")[0] + "/private"]) {
    assert.deepEqual(
      networkDiagnostic(origin, {
        request: { method: "private", url },
        responseErrorReason: "private",
      }),
      { endpoint: "other", method: "other", reason: "other" }
    );
  }
});

test("只有确切策略 SSE 有序收尾能解释无状态 Failed", () => {
  const { responseAction } = require("./browser.cjs");
  const origin = "http://127.0.0.1:1234";
  const request = { method: "GET", url: origin + "/m/api/v1/opencode/policy/events" };
  const event = { request, networkId: "a", responseErrorReason: "Failed" };
  const proof = {
    requested: { order: 1, policy: true },
    received: { order: 2, status: 200, policy: true, sse: true },
    failed: { order: 5, canceled: true, kind: "net::ERR_ABORTED" },
    paused: { order: 6 },
  };
  const stream = {
    requestUrl: request.url,
    responseUrl: request.url,
    card: cards[0],
    binding: "test",
    reload: 3,
    leaving: 4,
  };
  const decide = (e, p) => responseAction(origin, e, new Map([["a", p]]), new Map([["a", stream]]));
  assert.equal(decide(event, proof), "cancelled");
  assert.equal(decide(event, { ...proof, failed: { ...proof.failed, order: 7 } }), "cancelled");
  for (const bad of [
    { networkId: "b" },
    { request: { ...request, url: request.url + "?x" } },
    { request: { ...request, url: origin + "1/m/api/v1/opencode/policy/events" } },
    { request: { ...request, method: "POST" } },
    { responseErrorReason: "Aborted" },
    { responseStatusCode: 200 },
  ]) {
    assert.equal(decide({ ...event, ...bad }, proof), "invalid");
  }
  for (const bad of [
    { requested: null },
    { failed: null },
    { finished: {} },
    { received: { ...proof.received, sse: false } },
    { received: null },
    { received: { ...proof.received, status: 403 } },
    { failed: { ...proof.failed, canceled: false } },
    { failed: { ...proof.failed, kind: "net::ERR_FAILED" } },
    { failed: { ...proof.failed, order: 4 } },
    { paused: null },
    { paused: { order: 3 } },
    { duplicate: true },
  ]) {
    assert.equal(decide(event, { ...proof, ...bad }), "invalid");
  }
});
test("原窗流必须与已完成的绑定重读一致且已开始离开详情", () => {
  const { responseAction } = require("./browser.cjs");
  const origin = "http://127.0.0.1:1234";
  const url =
    origin + "/m/api/v1/opencode/events?session_id=x&expected_binding_token=test&windowIdentity=w0";
  const request = { method: "GET", url };
  const event = { request, networkId: "a", responseErrorReason: "Failed" };
  const proof = {
    requested: { order: 1 },
    received: { order: 2, status: 200, sse: true },
    failed: { order: 5, canceled: true, kind: "net::ERR_ABORTED" },
    paused: { order: 6 },
  };
  const stream = {
    requestUrl: url,
    responseUrl: url,
    card: cards[0],
    binding: "test",
    reload: 3,
    leaving: 4,
  };
  const decide = (s, e = event) =>
    responseAction(origin, e, new Map([["a", proof]]), new Map([["a", s]]));
  assert.equal(decide(stream), "cancelled");
  for (const bad of [
    { requestUrl: "other" },
    { responseUrl: "other" },
    { binding: "other" },
    { card: cards[1] },
    { card: cards[2] },
    { reload: undefined },
    { reload: 1 },
    { leaving: undefined },
    { leaving: 5 },
    { leaving: 2 },
  ])
    assert.equal(decide({ ...stream, ...bad }), "invalid");
  for (const bad of [
    url + "&extra=x",
    url.replace("1234", "1235"),
    url.replace("events", "view"),
    url.replace("session_id=x", "session_id=y"),
  ]) {
    assert.equal(
      decide(
        { ...stream, requestUrl: bad, responseUrl: bad },
        { ...event, request: { ...request, url: bad } }
      ),
      "invalid"
    );
  }
});

test("逐次审核详情读取，允许额外同窗绑定重读，拒绝第五次旁观窗读取和漏验", () => {
  const { validReads } = require("./browser.cjs");
  const origin = "http://127.0.0.1:1234";
  const clicks = [
    { card: cards[0], binding: "first", start: 1, end: 10 },
    { card: cards[2], binding: "second", start: 11, end: 20 },
  ];
  const read = (i, n) => {
    const { card, binding, start } = clicks[i];
    return {
      order: start + n,
      url: origin + "/m/api/v1/opencode/view?session_id=x&windowIdentity=" + card.windowIdentity,
      header: n === 1 ? undefined : binding,
      view: {
        route: "opencode_native",
        sessionId: "x",
        attributionTrack: "physical_v2",
        admissionEvidence: { sharedSession: true },
        bindingToken: binding,
      },
    };
  };
  const normal = [read(0, 1), read(0, 2), read(1, 1), read(1, 2)];
  const extra = read(1, 3);
  const accepts = (rows) => validReads(origin, clicks, rows);
  assert.equal(accepts(normal), true);
  assert.equal(accepts([...normal, extra]), true);
  for (const bad of [
    { url: origin + "/m/api/v1/opencode/view?session_id=y&windowIdentity=w1" },
    { url: read(0, 2).url },
    { header: undefined },
    { header: "first" },
    { view: null },
    { view: { ...extra.view, bindingToken: "first" } },
    { order: 0 },
    { order: 10 },
    { order: 21 },
    { url: extra.url + "&session_id=y" },
  ]) {
    assert.equal(accepts([...normal, { ...extra, ...bad }]), false);
  }
  assert.equal(accepts([{ ...normal[0], header: "first" }, ...normal.slice(1)]), false);
  assert.equal(accepts(normal.slice(1)), false);
});
