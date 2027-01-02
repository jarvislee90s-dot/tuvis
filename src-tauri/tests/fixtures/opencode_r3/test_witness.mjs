import assert from "node:assert/strict";
import { pendingTrace, replyIds } from "./witness.mjs";
const text = "isolated stub response";
const block = { type: "text", text };
const row = { type: "assistant", id: "one", content: [block] };
assert.deepEqual(replyIds([row]), ["one"]);
for (const bad of [
  [{ ...row, content: [], metadata: text }],
  [{ ...row, content: [{ ...block, text: text + "!" }] }],
  [{ ...row, content: [{ ...block, text: " " }] }],
  [{ ...row, content: [block, block] }],
  [{ ...row, content: [{ ...block, type: "metadata" }] }],
  [row, { ...row, id: "two", content: [] }],
])
  assert.deepEqual(replyIds(bad), []);

const one = [{ id: "one", sessionID: "x" }];
for (const incorrect of [
  [...one, ...one],
  [{ id: "two", sessionID: "x" }],
  [{ id: "one", sessionID: "y" }],
  undefined,
  "invalid",
]) {
  const observe = pendingTrace();
  observe("x", "form", one);
  observe("x", "form", incorrect);
  assert.equal(observe("x", "form", one).invalid, true);
}
const observe = pendingTrace();
assert.deepEqual(observe("x", "form", undefined), { seen: [], invalid: false });
assert.deepEqual(observe("x", "form", one), { seen: ["form"], invalid: false });
assert.deepEqual(observe("x", "form", []), { seen: ["form"], invalid: false });
assert.equal(observe("x", "form", one).invalid, true);
