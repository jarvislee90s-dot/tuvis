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
const B = path.join(root, '测试 项目', 'proj-b');
const sessionProbe = JSON.parse(fs.readFileSync(path.join(__dirname, '..', 'logs', 'session_probe.json'), 'utf8'));
const sessA = sessionProbe.created.find((x) => x.label === 'A').id;
const sessB = sessionProbe.created.find((x) => x.label === 'B').id;
fs.writeFileSync(path.join(A, 'probe-file.txt'), 'WIN permission probe A\n');
fs.writeFileSync(path.join(B, 'probe-file.txt'), 'WIN permission probe B\n');

function call(method, reqPath, body) {
  return new Promise((resolve) => {
    const payload = body === undefined ? undefined : JSON.stringify(body);
    const headers = { authorization: auth, accept: 'application/json' };
    if (payload !== undefined) { headers['content-type'] = 'application/json'; headers['content-length'] = Buffer.byteLength(payload); }
    const r = http.request({ host, port, path: reqPath, method, headers, timeout: 15000 }, (res) => {
      let d = '';
      res.setEncoding('utf8');
      res.on('data', (c) => { d += c; });
      res.on('end', () => {
        let json;
        try { json = d ? JSON.parse(d) : undefined; } catch { json = undefined; }
        resolve({ status: res.statusCode, body: d.split(reg.password).join('<REDACTED>'), json });
      });
    });
    r.on('error', (e) => resolve({ error: String(e) }));
    r.on('timeout', () => r.destroy());
    if (payload !== undefined) r.write(payload);
    r.end();
  });
}
const enc = encodeURIComponent;

(async () => {
  const out = { sanitizedAt: new Date().toISOString(), sessA, sessB, steps: [] };
  const trials = [
    ['read-a', sessA, { action: 'read', resources: [path.join(A, 'probe-file.txt')] }],
    ['edit-a', sessA, { action: 'edit', resources: [path.join(A, 'probe-file.txt')] }],
    ['write-a', sessA, { action: 'write', resources: [path.join(A, 'probe-file.txt')] }],
    ['bash-a', sessA, { action: 'bash', resources: ['echo WIN-PERM-PROBE'] }],
    ['external-dir-a', sessA, { action: 'external_directory', resources: [path.join(root, '外部 目录')] }],
    ['edit-b', sessB, { action: 'edit', resources: [path.join(B, 'probe-file.txt')] }],
  ];
  const pending = [];
  for (const [name, sess, body] of trials) {
    const r = await call('POST', `/api/session/${enc(sess)}/permission`, body);
    const effect = r.json && r.json.data && r.json.data.effect;
    const id = r.json && r.json.data && r.json.data.id;
    out.steps.push({ step: 'permission.evaluate', name, status: r.status, effect, id, body: r.body });
    if (effect === 'ask' && id) pending.push({ name, sess, id });
  }
  for (const [label, sess] of [['A', sessA], ['B', sessB]]) {
    const r = await call('GET', `/api/session/${enc(sess)}/permission`);
    out.steps.push({ step: 'permission.list.after-evaluate', label, status: r.status, body: r.body });
  }
  for (const [label, dir] of [['A', A], ['B', B]]) {
    const r = await call('GET', `/api/permission/request?location%5Bdirectory%5D=${enc(dir)}`);
    out.steps.push({ step: 'location.permission.list.after-evaluate', label, status: r.status, body: r.body });
  }
  const global = await call('GET', '/api/permission/request');
  out.steps.push({ step: 'global.permission.list.after-evaluate', status: global.status, body: global.body });

  const aPending = pending.filter((p) => p.sess === sessA);
  const bPending = pending.filter((p) => p.sess === sessB);
  if (aPending.length) {
    const p0 = aPending[0];
    const g = await call('GET', `/api/session/${enc(sessA)}/permission/${enc(p0.id)}`);
    out.steps.push({ step: 'permission.get.pending', name: p0.name, status: g.status, body: g.body });
    const rep = await call('POST', `/api/session/${enc(sessA)}/permission/${enc(p0.id)}/reply`, { decision: 'once' });
    out.steps.push({ step: 'permission.reply.once', name: p0.name, status: rep.status, body: rep.body });
    const after = await call('GET', `/api/session/${enc(sessA)}/permission/${enc(p0.id)}`);
    out.steps.push({ step: 'permission.get.after-once', name: p0.name, status: after.status, body: after.body });
    const again = await call('POST', `/api/session/${enc(sessA)}/permission/${enc(p0.id)}/reply`, { decision: 'once' });
    out.steps.push({ step: 'permission.reply.again', name: p0.name, status: again.status, body: again.body });
  }
  if (bPending.length) {
    const p0 = bPending[0];
    const rep = await call('POST', `/api/session/${enc(sessB)}/permission/${enc(p0.id)}/reply`, { decision: 'reject' });
    out.steps.push({ step: 'permission.reply.reject', name: p0.name, status: rep.status, body: rep.body });
    const after = await call('GET', `/api/session/${enc(sessB)}/permission/${enc(p0.id)}`);
    out.steps.push({ step: 'permission.get.after-reject', name: p0.name, status: after.status, body: after.body });
  }
  // Resolve any remaining pending asks so cleanup is complete.
  for (const p of pending.slice(1)) {
    const rep = await call('POST', `/api/session/${enc(p.sess)}/permission/${enc(p.id)}/reply`, { decision: 'reject' });
    out.steps.push({ step: 'permission.reply.cleanup-reject', name: p.name, status: rep.status, body: rep.body });
  }
  for (const [label, sess] of [['A', sessA], ['B', sessB]]) {
    const r = await call('GET', `/api/session/${enc(sess)}/permission`);
    out.steps.push({ step: 'permission.list.final', label, status: r.status, body: r.body });
  }
  out.pendingFound = pending.map((p) => ({ name: p.name, sess: p.sess === sessA ? 'A' : 'B' }));
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  for (const s of out.steps) console.log(`${s.step} ${s.name || s.label || ''} status=${s.status} effect=${s.effect || ''} ${(s.body || '').replace(/\n/g, ' ').slice(0, 300)}`);
})();
