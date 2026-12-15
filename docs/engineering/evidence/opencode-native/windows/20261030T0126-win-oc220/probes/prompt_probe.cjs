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
const marker = 'WIN-PROBE-PROMPT-' + Date.now();
const sessionProbe = JSON.parse(fs.readFileSync(path.join(__dirname, '..', 'logs', 'session_probe.json'), 'utf8'));
const sessA = sessionProbe.created.find((x) => x.label === 'A').id;
fs.writeFileSync(path.join(A, 'probe-file.txt'), 'WIN-FS-MARKER-1793323964564\nsecond line\n');

function call(method, reqPath, body) {
  return new Promise((resolve) => {
    const payload = body === undefined ? undefined : JSON.stringify(body);
    const headers = { authorization: auth, accept: 'application/json' };
    if (payload !== undefined) { headers['content-type'] = 'application/json'; headers['content-length'] = Buffer.byteLength(payload); }
    const r = http.request({ host, port, path: reqPath, method, headers, timeout: 30000 }, (res) => {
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
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

(async () => {
  const out = { sanitizedAt: new Date().toISOString(), marker, sessA, steps: [] };

  // Shell semantics: cat + pwd in session C.
  const sessionC = JSON.parse(fs.readFileSync(path.join(__dirname, '..', 'logs', 'w5_probe.json'), 'utf8')).sessC;
  for (const cmd of ['cat probe-file.txt', 'pwd']) {
    const r = await call('POST', `/api/session/${enc(sessionC)}/shell`, { command: cmd });
    out.steps.push({ step: 'session.shell', command: cmd, status: r.status, body: r.body });
  }
  await sleep(1200);
  const shellMsgs = await call('GET', `/api/session/${enc(sessionC)}/message?limit=20`);
  out.steps.push({ step: 'session.message.list.shell', status: shellMsgs.status, body: shellMsgs.body.slice(0, 6000) });

  // Session D with free model and ask rules.
  const create = await call('POST', '/api/session', {
    title: 'WIN-PROBE-SESSION-D',
    location: { directory: A },
    model: { id: 'big-pickle', providerID: 'opencode' },
    permissions: [{ action: 'bash', resource: '*', effect: 'ask' }, { action: 'edit', resource: '*', effect: 'ask' }],
  });
  const sessD = create.json && create.json.data && create.json.data.id;
  out.sessD = sessD;
  out.steps.push({ step: 'session.create.D', status: create.status, id: sessD, body: create.body });

  const text = `${marker}: Use the bash tool to run exactly: cat probe-file.txt . Then reply with the command output verbatim, including the marker line. Do not do anything else.`;
  const prompt = await call('POST', `/api/session/${enc(sessD)}/prompt`, { text, delivery: 'steer' });
  out.steps.push({ step: 'session.prompt', status: prompt.status, body: prompt.body });

  let pending = [];
  for (let i = 0; i < 40; i++) {
    await sleep(1000);
    const pl = await call('GET', `/api/session/${enc(sessD)}/permission`);
    if (pl.status === 200 && pl.json && Array.isArray(pl.json.data) && pl.json.data.length) {
      pending = pl.json.data;
      out.steps.push({ step: 'permission.pending.detected', attempt: i + 1, status: pl.status, body: pl.body });
      break;
    }
  }
  if (!pending.length) out.steps.push({ step: 'permission.pending.detected', status: 'none', body: 'no pending request within 40s' });

  for (const p of pending) {
    const rep = await call('POST', `/api/session/${enc(sessD)}/permission/${enc(p.id)}/reply`, { decision: 'once' });
    out.steps.push({ step: 'permission.reply.once', id: p.id, action: p.action, resources: p.resources, source: p.source, status: rep.status, body: rep.body });
  }

  let last;
  for (let i = 0; i < 90; i++) {
    await sleep(1000);
    const m = await call('GET', `/api/session/${enc(sessD)}/message?limit=100`);
    last = m;
    if (m.json && Array.isArray(m.json.data)) {
      const assistant = m.json.data.find((x) => x.type === 'assistant');
      if (assistant) break;
    }
  }
  out.steps.push({ step: 'session.message.list.D', status: last && last.status, body: last && last.body.slice(0, 12000) });
  const g = await call('GET', `/api/session/${enc(sessD)}`);
  out.steps.push({ step: 'session.get.D', status: g.status, body: g.body.slice(0, 3000) });

  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  for (const s of out.steps) console.log(`${s.step} ${s.command || ''} status=${s.status} ${(s.body || '').replace(/\n/g, ' ').slice(0, 300)}`);
})();
