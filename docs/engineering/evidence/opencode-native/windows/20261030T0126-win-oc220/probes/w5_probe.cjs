const fs = require('fs');
const path = require('path');
const http = require('http');

const root = process.argv[2];
const outFile = process.argv[3];
const reg = JSON.parse(fs.readFileSync(path.join(root, 'xdg-state', 'opencode', 'service.json'), 'utf8'));
const auth = 'Basic ' + Buffer.from(`opencode:${reg.password}`, 'utf8').toString('base64');
const port = Number(new URL(reg.url).port);
const host = new URL(reg.url).hostname;
const A = path.join(root, '测试 项目', 'proj-a');
const sessionProbe = JSON.parse(fs.readFileSync(path.join(__dirname, '..', 'logs', 'session_probe.json'), 'utf8'));
const sessA = sessionProbe.created.find((x) => x.label === 'A').id;
const fileA = path.join(A, 'probe-file.txt');
const marker = 'WIN-FS-MARKER-' + Date.now();
fs.writeFileSync(fileA, marker + '\nsecond line\n');

function call(method, reqPath, body, raw) {
  return new Promise((resolve) => {
    const payload = body === undefined ? undefined : (raw ? body : JSON.stringify(body));
    const headers = { authorization: auth, accept: '*/*' };
    if (payload !== undefined) { headers['content-type'] = raw ? 'text/plain' : 'application/json'; headers['content-length'] = Buffer.byteLength(payload); }
    const r = http.request({ host, port, path: reqPath, method, headers, timeout: 20000 }, (res) => {
      let d = '';
      res.setEncoding('utf8');
      res.on('data', (c) => { d += c; });
      res.on('end', () => {
        let json;
        try { json = d ? JSON.parse(d) : undefined; } catch { json = undefined; }
        resolve({ status: res.statusCode, headers: res.headers, body: d.split(reg.password).join('<REDACTED>'), json });
      });
    });
    r.on('error', (e) => resolve({ error: String(e) }));
    r.on('timeout', () => r.destroy());
    if (payload !== undefined) r.write(payload);
    r.end();
  });
}
const enc = encodeURIComponent;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

(async () => {
  const out = { sanitizedAt: new Date().toISOString(), sessA, fileA, marker, steps: [] };

  // Session C with an explicit ask rule (narrowing, test-only).
  const c = await call('POST', '/api/session', { title: 'WIN-PROBE-SESSION-C', location: { directory: A } });
  const sessC = c.json && c.json.data && c.json.data.id;
  out.sessC = sessC;
  out.steps.push({ step: 'session.create.C', status: c.status, id: sessC, body: c.body });
  const patch = await call('PATCH', `/api/session/${enc(sessC)}`, { permissions: [{ action: 'edit', resource: '*', effect: 'ask' }, { action: 'bash', resource: '*', effect: 'ask' }] });
  out.steps.push({ step: 'session.patch.permissions', status: patch.status, body: patch.body });
  const getC = await call('GET', `/api/session/${enc(sessC)}`);
  out.steps.push({ step: 'session.get.C', status: getC.status, body: getC.body });

  // Permission ask via edit.
  const pc = await call('POST', `/api/session/${enc(sessC)}/permission`, { action: 'edit', resources: [fileA], source: { type: 'tool', messageID: 'msg_win_w5', id: 'tool_win_w5' } });
  out.steps.push({ step: 'permission.create.ask', status: pc.status, body: pc.body });
  const permID = pc.json && pc.json.data && pc.json.data.id;
  const pl = await call('GET', `/api/session/${enc(sessC)}/permission`);
  out.steps.push({ step: 'permission.list.pending', status: pl.status, body: pl.body });
  const ll = await call('GET', `/api/permission/request?location%5Bdirectory%5D=${enc(A)}`);
  out.steps.push({ step: 'location.permission.list.pending', status: ll.status, body: ll.body });
  if (permID) {
    const rep = await call('POST', `/api/session/${enc(sessC)}/permission/${enc(permID)}/reply`, { decision: 'once' });
    out.steps.push({ step: 'permission.reply.once', status: rep.status, body: rep.body });
    const after = await call('GET', `/api/session/${enc(sessC)}/permission/${enc(permID)}`);
    out.steps.push({ step: 'permission.get.after-once', status: after.status, body: after.body });
    const lst = await call('GET', `/api/session/${enc(sessC)}/permission`);
    out.steps.push({ step: 'permission.list.after-once', status: lst.status, body: lst.body });
  }
  // Second ask then reject.
  const pc2 = await call('POST', `/api/session/${enc(sessC)}/permission`, { action: 'edit', resources: [fileA], source: { type: 'tool', messageID: 'msg_win_w5_2', id: 'tool_win_w5_2' } });
  out.steps.push({ step: 'permission.create.ask2', status: pc2.status, body: pc2.body });
  const permID2 = pc2.json && pc2.json.data && pc2.json.data.id;
  if (permID2) {
    const rep2 = await call('POST', `/api/session/${enc(sessC)}/permission/${enc(permID2)}/reply`, { decision: 'reject' });
    out.steps.push({ step: 'permission.reply.reject', status: rep2.status, body: rep2.body });
    const lst2 = await call('GET', `/api/session/${enc(sessC)}/permission`);
    out.steps.push({ step: 'permission.list.after-reject', status: lst2.status, body: lst2.body });
  }

  // fs read variants.
  const fsVariants = [
    ['relative', `/api/fs/read/probe-file.txt?location%5Bdirectory%5D=${enc(A)}`],
    ['absolute-backslash', `/api/fs/read/${enc(fileA)}?location%5Bdirectory%5D=${enc(A)}`],
    ['absolute-forward', `/api/fs/read/${enc(fileA.replace(/\\/g, '/'))}?location%5Bdirectory%5D=${enc(A)}`],
    ['absolute-lowercase-drive', `/api/fs/read/${enc(fileA.replace(/^E:/, 'e:'))}?location%5Bdirectory%5D=${enc(A)}`],
    ['file-uri', `/api/fs/read/${enc('file:///' + fileA.replace(/\\/g, '/').replace(/ /g, '%20'))}?location%5Bdirectory%5D=${enc(A)}`],
    ['no-location-relative', '/api/fs/read/probe-file.txt'],
  ];
  for (const [name, p] of fsVariants) {
    const r = await call('GET', p);
    out.steps.push({ step: 'fs.read', name, status: r.status, contentType: r.headers && r.headers['content-type'], body: r.body.slice(0, 300) });
  }

  // Shell command in session C (bash ask rule may create a permission request).
  const sh = await call('POST', `/api/session/${enc(sessC)}/shell`, { command: 'type probe-file.txt' });
  out.steps.push({ step: 'session.shell', status: sh.status, body: sh.body });
  await sleep(1500);
  const shPerm = await call('GET', `/api/session/${enc(sessC)}/permission`);
  out.steps.push({ step: 'permission.list.after-shell', status: shPerm.status, body: shPerm.body });
  const shPermJson = shPerm.json;
  if (shPermJson && Array.isArray(shPermJson.data)) {
    for (const p of shPermJson.data) {
      const rep = await call('POST', `/api/session/${enc(sessC)}/permission/${enc(p.id)}/reply`, { decision: 'once' });
      out.steps.push({ step: 'permission.reply.shell', id: p.id, action: p.action, status: rep.status, body: rep.body });
    }
  }
  await sleep(2000);
  const msgs = await call('GET', `/api/session/${enc(sessC)}/message?limit=50`);
  out.steps.push({ step: 'session.message.list.C', status: msgs.status, body: msgs.body.slice(0, 8000) });

  // Models available without user credentials.
  const models = await call('GET', '/api/model');
  out.steps.push({ step: 'model.list', status: models.status, body: models.body.slice(0, 3000) });

  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  for (const s of out.steps) console.log(`${s.step} ${s.name || ''} status=${s.status} ${(s.body || '').replace(/\n/g, ' ').slice(0, 260)}`);
})();
