const fs = require('fs');
const path = require('path');
const http = require('http');

const root = process.argv[2];
const outFile = process.argv[3];
const reg = JSON.parse(fs.readFileSync(path.join(root, 'xdg-state', 'opencode', 'service.json'), 'utf8'));
const auth = 'Basic ' + Buffer.from(`opencode:${reg.password}`, 'utf8').toString('base64');
const host = new URL(reg.url).hostname;
const port = Number(new URL(reg.url).port);
const DIR = path.join(root, 'project');

function call(method, reqPath, body) {
  return new Promise((resolve) => {
    const payload = body === undefined ? undefined : JSON.stringify(body);
    const headers = { authorization: auth, accept: 'application/json' };
    if (payload !== undefined) { headers['content-type'] = 'application/json'; headers['content-length'] = Buffer.byteLength(payload); }
    const started = Date.now();
    const r = http.request({ host, port, path: reqPath, method, headers, timeout: 20000 }, (res) => {
      let d = ''; res.setEncoding('utf8'); res.on('data', (c) => { d += c; });
      res.on('end', () => { let json; try { json = d ? JSON.parse(d) : undefined; } catch { json = undefined; } resolve({ status: res.statusCode, ms: Date.now() - started, json }); });
    });
    r.on('error', (e) => resolve({ error: String(e) }));
    r.on('timeout', () => r.destroy());
    if (payload !== undefined) r.write(payload);
    r.end();
  });
}
const enc = encodeURIComponent;
const qloc = (dir) => encodeURIComponent('location[directory]') + '=' + enc(dir);
const out = { runId: 'EXT2B-' + Date.now(), startedAt: new Date().toISOString(), steps: [] };

async function session(perms) {
  const r = await call('POST', '/api/session', { title: 'ext2b', location: { directory: DIR }, permissions: perms || [{ action: 'shell', resource: '*', effect: 'ask' }] });
  return r.json.data;
}
const pending = async (sid) => { const r = await call('GET', `/api/session/${enc(sid)}/permission?` + qloc(DIR)); return r.json && r.json.data ? r.json.data : r; };
const create = (sid, b) => call('POST', `/api/session/${enc(sid)}/permission`, b);
const saved = (pid) => (pid ? call('GET', '/api/permission/saved?projectID=' + enc(pid)) : call('GET', '/api/permission/saved'));

(async () => {
  const s = await session();
  const sid = s.id, pid = s.projectID;
  out.session = { id: sid, projectID: pid };

  // 1) reject 是否落持久 deny
  let c = await create(sid, { action: 'shell', resources: ['cat rej.txt'], save: ['cat rej.txt'] });
  let p = await pending(sid);
  out.steps.push({ name: 'reject-flow', create: c.json, pendingCount: p.length });
  if (p.length) {
    const r = await call('POST', `/api/session/${enc(sid)}/permission/${enc(p[0].id)}/reply`, { decision: 'reject' });
    const sv = await saved(pid);
    const c2 = await create(sid, { action: 'shell', resources: ['cat rej.txt'], save: ['cat rej.txt'] });
    out.steps.push({ name: 'after-reject', reply: r.status, savedList: sv.json, nextCreate: c2.json });
  }

  // 2) once 是否落持久规则
  c = await create(sid, { action: 'shell', resources: ['cat once.txt'], save: ['cat once.txt'] });
  p = await pending(sid);
  if (p.length) {
    const r = await call('POST', `/api/session/${enc(sid)}/permission/${enc(p[0].id)}/reply`, { decision: 'once' });
    const sv = await saved(pid);
    const c2 = await create(sid, { action: 'shell', resources: ['cat once.txt'], save: ['cat once.txt'] });
    out.steps.push({ name: 'after-once', reply: r.status, savedList: sv.json, nextCreate: c2.json });
  }
  // 清理 once 遗留的 pending
  p = await pending(sid);
  for (const it of p) await call('POST', `/api/session/${enc(sid)}/permission/${enc(it.id)}/reply`, { decision: 'reject' });

  // 3) save[] 与 resources[] 不同时，always 保存的是哪一个
  c = await create(sid, { action: 'shell', resources: ['cat EXACT-A.txt'], save: ['cat GLOB-B *'] });
  p = await pending(sid);
  out.steps.push({ name: 'save-vs-resources-pending', pending: p });
  if (p.length) {
    await call('POST', `/api/session/${enc(sid)}/permission/${enc(p[0].id)}/reply`, { decision: 'always' });
    const sv = await saved(pid);
    out.steps.push({ name: 'always-saves-which', savedList: sv.json });
    const rule = sv.json.data && sv.json.data[0];
    const sameExact = await create(sid, { action: 'shell', resources: ['cat EXACT-A.txt'], save: ['cat EXACT-A.txt'] });
    const globHit = await create(sid, { action: 'shell', resources: ['cat GLOB-B hello.txt'], save: ['cat GLOB-B hello.txt'] });
    const unrelated = await create(sid, { action: 'shell', resources: ['rm -rf /tmp/zz'], save: ['rm *'] });
    out.steps.push({ name: 'coverage-after-always', sameExactResource: sameExact.json, globPrefixed: globHit.json, unrelated: unrelated.json });
    if (rule) { const d = await call('DELETE', `/api/permission/saved/${enc(String(rule.id))}`); out.steps.push({ name: 'cleanup-delete', status: d.status }); }
  }
  // 清掉这些 create 遗留的 pending
  p = await pending(sid);
  out.leftoverPending = p.length;
  for (const it of p) await call('POST', `/api/session/${enc(sid)}/permission/${enc(it.id)}/reply`, { decision: 'reject' });

  // 4) 非法 decision / 缺 decision
  c = await create(sid, { action: 'shell', resources: ['cat bad.txt'] });
  p = await pending(sid);
  if (p.length) {
    const bad = await call('POST', `/api/session/${enc(sid)}/permission/${enc(p[0].id)}/reply`, { decision: 'sometimes' });
    out.steps.push({ name: 'invalid-decision', status: bad.status, body: bad.json });
    const none = await call('POST', `/api/session/${enc(sid)}/permission/${enc(p[0].id)}/reply`, {});
    out.steps.push({ name: 'missing-decision', status: none.status, body: none.json });
    const extra = await call('POST', `/api/session/${enc(sid)}/permission/${enc(p[0].id)}/reply`, { decision: 'once', junk: 1 });
    out.steps.push({ name: 'extra-field-decision', status: extra.status, body: extra.json });
  }

  // 5) 未知 requestID / 跨会话 requestID
  const s2 = await session();
  const cross = await call('POST', `/api/session/${enc(sid)}/permission/per_000000000000zzzzzzzzzzzz/reply`, { decision: 'once' });
  out.steps.push({ name: 'unknown-request-id', status: cross.status, body: cross.json });
  const p2 = await pending(s2.id);
  if (p2.length) {
    const wrong = await call('POST', `/api/session/${enc(sid)}/permission/${enc(p2[0].id)}/reply`, { decision: 'once' });
    out.steps.push({ name: 'cross-session-reply', status: wrong.status, body: wrong.json });
    await call('POST', `/api/session/${enc(s2.id)}/permission/${enc(p2[0].id)}/reply`, { decision: 'reject' });
  }
  out.steps.push({ name: 'session2-pending-count', count: p2.length });

  // 6) 删会话时 pending 会怎样
  const s3 = await session();
  await create(s3.id, { action: 'shell', resources: ['cat del-me.txt'] });
  const before = await pending(s3.id);
  const del = await call('DELETE', `/api/session/${enc(s3.id)}`);
  const afterList = await call('GET', `/api/session/${enc(s3.id)}/permission?` + qloc(DIR));
  const g = await call('GET', '/api/permission/request?' + qloc(DIR));
  out.steps.push({ name: 'delete-session-with-pending', pendingBefore: before.length, deleteStatus: del.status, readAfterStatus: afterList.status, globalAfterCount: g.json && g.json.data ? g.json.data.length : g.json });

  // 7) saved 不带 projectID
  const all = await saved();
  out.steps.push({ name: 'saved-no-project', status: all.status, body: JSON.stringify(all.json).slice(0, 600) });

  // 8) ruleset 变体：allow 规则 / deny 规则 / 更具体 resource 覆盖
  const sAllow = await session([{ action: 'shell', resource: '*', effect: 'allow' }]);
  const a1 = await create(sAllow.id, { action: 'shell', resources: ['cat anything.txt'] });
  const sDeny = await session([{ action: 'shell', resource: '*', effect: 'deny' }]);
  const d1 = await create(sDeny.id, { action: 'shell', resources: ['cat anything.txt'] });
  const sSpecific = await session([{ action: 'shell', resource: '*', effect: 'ask' }, { action: 'shell', resource: 'cat ok.txt', effect: 'allow' }]);
  const sp1 = await create(sSpecific.id, { action: 'shell', resources: ['cat ok.txt'] });
  const sp2 = await create(sSpecific.id, { action: 'shell', resources: ['cat no.txt'] });
  out.rulesetVariants = { allow: a1.json, deny: d1.json, specificAllow: sp1.json, specificDefault: sp2.json };
  // other action 不受 shell 规则影响
  const sOnly = await session([{ action: 'shell', resource: '*', effect: 'ask' }]);
  out.rulesetVariants.otherActionEdit = (await create(sOnly.id, { action: 'edit', resources: ['some/file.ts'] })).json;
  out.rulesetVariants.unknownAction = (await create(sOnly.id, { action: 'totally-unknown', resources: ['x'] })).json;
  for (const ss of [sAllow, sDeny, sSpecific, sOnly, s2]) {
    const pp = await pending(ss.id);
    for (const it of pp) await call('POST', `/api/session/${enc(ss.id)}/permission/${enc(it.id)}/reply`, { decision: 'reject' });
    await call('DELETE', `/api/session/${enc(ss.id)}`);
  }
  const pEnd = await pending(sid);
  for (const it of pEnd) await call('POST', `/api/session/${enc(sid)}/permission/${enc(it.id)}/reply`, { decision: 'reject' });
  await call('DELETE', `/api/session/${enc(sid)}`);
  out.finalSaved = (await saved(pid)).json;
  out.endedAt = new Date().toISOString();
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log('steps=' + out.steps.length);
})();
