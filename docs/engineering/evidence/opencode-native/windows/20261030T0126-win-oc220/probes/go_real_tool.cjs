const fs = require('fs');
const path = require('path');
const http = require('http');

const root = 'E:/LLMproject/oc-probe-go-20261030';
const proj = path.join(root, 'proj');
const outFile = process.argv[2];
const stateFile = path.join(process.env.USERPROFILE, '.local', 'state', 'opencode', 'service.json');
const reg = JSON.parse(fs.readFileSync(stateFile, 'utf8'));
const auth = 'Basic ' + Buffer.from(`opencode:${reg.password}`, 'utf8').toString('base64');
const host = new URL(reg.url).hostname;
const port = Number(new URL(reg.url).port);
const marker = fs.readFileSync(path.join(proj, 'probe-file.txt'), 'utf8').split('\n')[0];
const title = 'TU-GO-REAL-TOOL-' + Date.now();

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
  const out = { startedAt: new Date().toISOString(), title, proj, marker, steps: [] };
  const create = await call('POST', '/api/session', {
    title,
    location: { directory: proj },
    model: { id: 'deepseek-v4.1-flash', providerID: 'opencode-go', variant: 'max' },
    permissions: [{ action: 'bash', resource: '*', effect: 'ask' }],
  });
  const sid = create.json && create.json.data && create.json.data.id;
  out.sessionID = sid;
  out.steps.push({ step: 'session.create', status: create.status, body: create.body });
  if (!sid) { fs.writeFileSync(outFile, JSON.stringify(out, null, 2)); console.log(JSON.stringify(out, null, 2)); return; }

  const text = `Use the bash tool to run exactly: cat probe-file.txt . Then reply with the command output verbatim, including the marker line "${marker}". Do not do anything else.`;
  const prompt = await call('POST', `/api/session/${enc(sid)}/prompt`, { text, delivery: 'steer' });
  out.steps.push({ step: 'prompt', status: prompt.status, body: prompt.body });

  let pending = [];
  for (let i = 0; i < 60; i++) {
    await sleep(1000);
    const pl = await call('GET', `/api/session/${enc(sid)}/permission`);
    if (pl.status === 200 && pl.json && Array.isArray(pl.json.data) && pl.json.data.length) {
      pending = pl.json.data;
      out.steps.push({ step: 'permission.pending', attempt: i + 1, body: pl.body });
      break;
    }
  }
  if (!pending.length) out.steps.push({ step: 'permission.pending', status: 'none', body: 'no pending within 60s' });
  for (const p of pending) {
    const rep = await call('POST', `/api/session/${enc(sid)}/permission/${enc(p.id)}/reply`, { decision: 'once' });
    out.steps.push({ step: 'permission.reply.once', id: p.id, action: p.action, resources: p.resources, source: p.source, status: rep.status, body: rep.body });
  }

  let last;
  for (let i = 0; i < 180; i++) {
    await sleep(1000);
    last = await call('GET', `/api/session/${enc(sid)}/message?limit=100`);
    if (last.json && Array.isArray(last.json.data)) {
      const assistant = last.json.data.find((x) => x.type === 'assistant' && (x.finish === 'stop' || x.finish === 'error'));
      if (assistant) break;
    }
  }
  out.steps.push({ step: 'messages', status: last && last.status, body: last && last.body.slice(0, 20000) });
  const sg = await call('GET', `/api/session/${enc(sid)}`);
  out.steps.push({ step: 'session.get', status: sg.status, body: sg.body.slice(0, 4000) });
  const del = await call('DELETE', `/api/session/${enc(sid)}`);
  out.steps.push({ step: 'session.delete', status: del.status, body: del.body });
  out.finishedAt = new Date().toISOString();
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log(JSON.stringify({ sessionID: sid, steps: out.steps.map((s) => ({ step: s.step, status: s.status, action: s.action })) }, null, 2));
})();
