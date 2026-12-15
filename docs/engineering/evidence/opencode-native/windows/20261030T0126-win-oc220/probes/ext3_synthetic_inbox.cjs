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
fs.mkdirSync(DIR, { recursive: true });

function call(method, reqPath, body) {
  return new Promise((resolve) => {
    const payload = body === undefined ? undefined : JSON.stringify(body);
    const headers = { authorization: auth, accept: 'application/json' };
    if (payload !== undefined) { headers['content-type'] = 'application/json'; headers['content-length'] = Buffer.byteLength(payload); }
    const started = Date.now();
    const r = http.request({ host, port, path: reqPath, method, headers, timeout: 25000 }, (res) => {
      let d = ''; res.setEncoding('utf8'); res.on('data', (c) => { d += c; });
      res.on('end', () => { let json; try { json = d ? JSON.parse(d) : undefined; } catch { json = undefined; } resolve({ status: res.statusCode, ms: Date.now() - started, json, text: d }); });
    });
    r.on('error', (e) => resolve({ error: String(e), ms: Date.now() - started }));
    r.on('timeout', () => r.destroy());
    if (payload !== undefined) r.write(payload);
    r.end();
  });
}
const enc = encodeURIComponent;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const out = { runId: 'EXT-SYN-' + Date.now(), startedAt: new Date().toISOString(), steps: [] };

async function newSession(t) {
  const r = await call('POST', '/api/session', { title: t, location: { directory: DIR } });
  return r.json.data;
}
const inbox = async (sid) => { const r = await call('GET', `/api/session/${enc(sid)}/inbox`); return Array.isArray(r.json && r.json.data) ? r.json.data : { nonArray: r.status, raw: String(r.text).slice(0, 200) }; };
const messages = async (sid) => { const r = await call('GET', `/api/session/${enc(sid)}/message?limit=50&order=asc`); return Array.isArray(r.json && r.json.data) ? r.json.data : []; };

(async () => {
  const s = await newSession('ext-syn');
  const sid = s.id;
  out.session = { id: sid };

  // 1) synthetic idle, no resume, no delivery
  let r = await call('POST', `/api/session/${enc(sid)}/synthetic`, { text: 'SYN-A plain' });
  out.steps.push({ name: 'synthetic-idle-default', status: r.status, body: r.json });
  out.steps.push({ name: 'synthetic-idle-inbox', inbox: await inbox(sid) });
  out.steps.push({ name: 'synthetic-idle-messages', types: (await messages(sid)).map((m) => m.type) });

  // 2) synthetic with explicit id + metadata + description
  const myId = 'msg_' + Date.now().toString(16) + 'extsyn01';
  r = await call('POST', `/api/session/${enc(sid)}/synthetic`, { id: myId, text: 'SYN-B with-id', description: 'desc-B', metadata: { src: 'ext', n: 1 } });
  out.steps.push({ name: 'synthetic-with-id', requestedId: myId, status: r.status, body: r.json });
  const msgs = await messages(sid);
  const hit = msgs.find((m) => m.id === myId);
  out.steps.push({ name: 'synthetic-id-echo', found: !!hit, record: hit ? { type: hit.type, payloadText: hit.payload && hit.payload.text, text: hit.text, metadata: hit.metadata } : null, allTypes: msgs.map((m) => m.type) });

  // 3) synthetic delivery queue/steer while idle
  for (const delivery of ['queue', 'steer']) {
    const rr = await call('POST', `/api/session/${enc(sid)}/synthetic`, { text: 'SYN-delivery-' + delivery, delivery });
    const ib = await inbox(sid);
    out.steps.push({ name: 'synthetic-' + delivery + '-idle', status: rr.status, body: rr.json, inboxCount: Array.isArray(ib) ? ib.length : ib, inbox: ib });
  }

  // 4) id reuse -> 409?
  r = await call('POST', `/api/session/${enc(sid)}/synthetic`, { id: myId, text: 'SYN-dup-id' });
  out.steps.push({ name: 'synthetic-duplicate-id', status: r.status, body: r.json });

  // 5) synthetic on unknown session / empty text
  r = await call('POST', `/api/session/ses_nonexistent000000000000/synthetic`, { text: 'x' });
  out.steps.push({ name: 'synthetic-unknown-session', status: r.status, body: r.json });
  r = await call('POST', `/api/session/${enc(sid)}/synthetic`, { text: '' });
  out.steps.push({ name: 'synthetic-empty-text', status: r.status, body: r.json });
  r = await call('POST', `/api/session/${enc(sid)}/synthetic`, {});
  out.steps.push({ name: 'synthetic-no-text-field', status: r.status, body: r.json });

  // 6) resume:true while idle — does it start a turn? (no model configured on this instance)
  r = await call('POST', `/api/session/${enc(sid)}/synthetic`, { text: 'SYN-resume-idle', resume: true });
  out.steps.push({ name: 'synthetic-resume-idle', status: r.status, body: r.json });
  await sleep(1500);
  out.steps.push({ name: 'synthetic-resume-idle-active', active: (await call('GET', `/api/session/active?${enc('location[directory]')}=${enc(DIR)}`)).json });
  out.steps.push({ name: 'synthetic-resume-idle-messages', types: (await messages(sid)).map((m) => m.type) });
  out.steps.push({ name: 'synthetic-resume-idle-inbox', inbox: await inbox(sid) });

  // 7) inbox PATCH delivery on the items that are sitting in inbox
  let ib = await inbox(sid);
  out.steps.push({ name: 'inbox-snapshot', count: Array.isArray(ib) ? ib.length : ib, items: ib });
  if (Array.isArray(ib) && ib.length) {
    const item = ib[0];
    const target = item.delivery === 'queue' ? 'steer' : 'queue';
    const pr = await call('PATCH', `/api/session/${enc(sid)}/inbox/${enc(item.id)}`, { delivery: target });
    const after = await inbox(sid);
    const same = after.find((x) => x.id === item.id);
    out.steps.push({ name: 'inbox-patch-delivery', itemId: item.id, from: item.delivery, to: target, status: pr.status, body: pr.json, deliveryAfter: same ? same.delivery : 'GONE', inboxCount: after.length });
    const bad = await call('PATCH', `/api/session/${enc(sid)}/inbox/${enc(item.id)}`, { delivery: 'bogus' });
    out.steps.push({ name: 'inbox-patch-invalid', status: bad.status, body: bad.json });
    const unknown = await call('PATCH', `/api/session/${enc(sid)}/inbox/msg_0000000000000000000000unknown`, { delivery: 'queue' });
    out.steps.push({ name: 'inbox-patch-unknown-id', status: unknown.status, body: unknown.json });
    const delUnknown = await call('DELETE', `/api/session/${enc(sid)}/inbox/msg_0000000000000000000000unknown`);
    out.steps.push({ name: 'inbox-delete-unknown-id', status: delUnknown.status, body: delUnknown.json });
    const del = await call('DELETE', `/api/session/${enc(sid)}/inbox/${enc(item.id)}`);
    const afterDel = await inbox(sid);
    out.steps.push({ name: 'inbox-delete-known', status: del.status, stillPresent: !!afterDel.find((x) => x.id === item.id), inboxCount: afterDel.length });
    const delAgain = await call('DELETE', `/api/session/${enc(sid)}/inbox/${enc(item.id)}`);
    out.steps.push({ name: 'inbox-delete-twice', status: delAgain.status, body: delAgain.json });
  }

  // 8) session.move
  const s2 = await newSession('ext-move');
  const DIR2 = path.join(root, 'project2');
  fs.mkdirSync(DIR2, { recursive: true });
  r = await call('POST', `/api/session/${enc(s2.id)}/move`, { directory: DIR2 });
  out.steps.push({ name: 'session-move', status: r.status, body: r.json });
  const after2 = await call('GET', `/api/session/${enc(s2.id)}`);
  out.steps.push({ name: 'session-after-move', location: after2.json && after2.json.data ? after2.json.data.location : after2.json, inbox: await inbox(s2.id) });
  r = await call('POST', `/api/session/${enc(s2.id)}/move`, { directory: path.join(root, 'no-such-dir-xyz') });
  out.steps.push({ name: 'session-move-nonexistent-dir', status: r.status, body: r.json });

  // 9) session.view
  r = await call('POST', `/api/session/${enc(sid)}/view`, { idle: 0 });
  const sv = await call('GET', `/api/session/${enc(sid)}`);
  out.steps.push({ name: 'session-view', status: r.status, body: r.json, timeViewed: sv.json && sv.json.data ? sv.json.data.time : null });

  // 10) background / interrupt on idle
  out.steps.push({ name: 'background-idle', result: await call('POST', `/api/session/${enc(sid)}/background`) });
  out.steps.push({ name: 'interrupt-idle', result: await call('POST', `/api/session/${enc(sid)}/interrupt`) });
  out.steps.push({ name: 'interrupt-idle-resume', result: await call('POST', `/api/session/${enc(sid)}/interrupt?resume=true`) });

  // 11) command endpoint (slash) without model
  out.steps.push({ name: 'command-no-model', result: await call('POST', `/api/session/${enc(sid)}/command`, { command: 'help', agent: 'build', model: { id: 'big-pickle', providerID: 'opencode' } }) });
  // compact
  out.steps.push({ name: 'compact-idle', result: await call('POST', `/api/session/${enc(sid)}/compact`) });
  // context / diff / log
  out.steps.push({ name: 'context', result: (await call('GET', `/api/session/${enc(sid)}/context`)).status });
  out.steps.push({ name: 'diff', result: (await call('GET', `/api/session/${enc(sid)}/diff?` + enc('location[directory]') + '=' + enc(DIR))).status });
  out.steps.push({ name: 'experimental-log', status: (await call('GET', `/api/experimental/session/${enc(sid)}/log`)).status });
  const term = await call('GET', `/api/experimental/session/${enc(sid)}/terminal/read?lines=20`);
  out.steps.push({ name: 'terminal-read', status: term.status, text: String(term.text).slice(0, 300) });

  await call('DELETE', `/api/session/${enc(sid)}`);
  await call('DELETE', `/api/session/${enc(s2.id)}`);
  out.endedAt = new Date().toISOString();
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log('steps=' + out.steps.length);
})();
