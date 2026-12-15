const fs = require('fs');
const path = require('path');
const http = require('http');
const crypto = require('crypto');

const root = process.argv[2];
const outFile = process.argv[3];
const reg = JSON.parse(fs.readFileSync(path.join(root, 'xdg-state', 'opencode', 'service.json'), 'utf8'));
const pass = reg.password;
const port = Number(new URL(reg.url).port);
const host = new URL(reg.url).hostname;
const auth = 'Basic ' + Buffer.from(`opencode:${pass}`, 'utf8').toString('base64');
const runId = 'WIN-' + new Date().toISOString().replace(/[-:.TZ]/g, '').slice(0, 14);

const projA = path.join(root, '测试 项目', 'proj-a');
const projB = path.join(root, '测试 项目', 'proj-b');

function call(method, reqPath, body) {
  return new Promise((resolve) => {
    const payload = body === undefined ? undefined : JSON.stringify(body);
    const headers = { authorization: auth, accept: 'application/json' };
    if (payload !== undefined) { headers['content-type'] = 'application/json'; headers['content-length'] = Buffer.byteLength(payload); }
    const started = Date.now();
    const r = http.request({ host, port, path: reqPath, method, headers, timeout: 30000 }, (res) => {
      let data = '';
      res.setEncoding('utf8');
      res.on('data', (c) => { data += c; });
      res.on('end', () => {
        let parsed;
        try { parsed = data ? JSON.parse(data) : undefined; } catch { parsed = undefined; }
        resolve({ status: res.statusCode, ms: Date.now() - started, body: data.split(pass).join('<REDACTED>'), json: parsed });
      });
    });
    r.on('timeout', () => r.destroy(new Error('timeout')));
    r.on('error', (e) => resolve({ error: String(e), ms: Date.now() - started }));
    if (payload !== undefined) r.write(payload);
    r.end();
  });
}

function q(params) {
  return new URLSearchParams(params).toString();
}

(async () => {
  fs.mkdirSync(projA, { recursive: true });
  fs.mkdirSync(projB, { recursive: true });
  const out = { runId, sanitizedAt: new Date().toISOString(), projA, projB, steps: [] };

  const variants = [
    { name: 'no-param', query: undefined },
    { name: 'exact-backslash', directory: projA },
    { name: 'lowercase-drive', directory: projA.replace(/^E:/, 'e:') },
    { name: 'forward-slash', directory: projA.replace(/\\/g, '/') },
    { name: 'trailing-backslash', directory: projA + '\\' },
    { name: 'file-uri', directory: 'file:///' + projA.replace(/\\/g, '/').replace(/ /g, '%20') },
    { name: 'home', directory: process.env.USERPROFILE },
    { name: 'proj-b', directory: projB },
  ];

  for (const v of variants) {
    const query = v.query !== undefined ? v.query : (v.directory ? { location: v.directory } : undefined);
    const p = '/api/location' + (query ? '?' + q(query) : '');
    const r = await call('GET', p);
    out.steps.push({ step: 'location', variant: v.name, requestPath: p.replace(projA, '<PROJ_A>').replace(projB, '<PROJ_B>'), status: r.status, body: r.body });
  }

  for (const v of variants) {
    const query = v.directory ? { directory: v.directory } : undefined;
    const p = '/api/session' + (query ? '?' + q(query) : '');
    const r = await call('GET', p);
    out.steps.push({ step: 'session.list', variant: v.name, requestPath: p.replace(projA, '<PROJ_A>').replace(projB, '<PROJ_B>'), status: r.status, count: r.json && r.json.data ? r.json.data.length : undefined, cursor: r.json && r.json.cursor, body: r.body.slice(0, 1500) });
  }

  const created = [];
  for (const [label, dir] of [['A', projA], ['B', projB]]) {
    const body = { title: `${runId}-session-${label}`, location: { directory: dir } };
    const r = await call('POST', '/api/session', body);
    const id = r.json && r.json.data && r.json.data.id;
    created.push({ label, dir, id, status: r.status, body: r.body });
    out.steps.push({ step: 'session.create', label, requestBody: { title: body.title, location: { directory: '<LOCATION>' } }, status: r.status, id, body: r.body });
  }

  for (const c of created) {
    if (!c.id) continue;
    const g = await call('GET', `/api/session/${encodeURIComponent(c.id)}`);
    out.steps.push({ step: 'session.get', label: c.label, status: g.status, body: g.body });
    const m = await call('GET', `/api/session/${encodeURIComponent(c.id)}/message`);
    out.steps.push({ step: 'session.message.list', label: c.label, status: m.status, body: m.body });
    const i = await call('GET', `/api/session/${encodeURIComponent(c.id)}/inbox`);
    out.steps.push({ step: 'session.inbox.list', label: c.label, status: i.status, body: i.body });
    const f = await call('GET', `/api/session/${encodeURIComponent(c.id)}/form`);
    out.steps.push({ step: 'session.form.list', label: c.label, status: f.status, body: f.body });
    const p = await call('GET', `/api/session/${encodeURIComponent(c.id)}/permission`);
    out.steps.push({ step: 'session.permission.list', label: c.label, status: p.status, body: p.body });
  }

  for (const v of variants.filter((x) => x.directory)) {
    const p = '/api/session' + '?' + q({ directory: v.directory });
    const r = await call('GET', p);
    out.steps.push({ step: 'session.list.after-create', variant: v.name, status: r.status, count: r.json && r.json.data ? r.json.data.length : undefined, body: r.body.slice(0, 2000) });
  }

  out.created = created.map((c) => ({ label: c.label, id: c.id, status: c.status, dir: c.dir }));
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log('runId=' + runId);
  for (const c of out.created) console.log(`session ${c.label}: ${c.id} (${c.status}) dir=${c.dir}`);
  for (const s of out.steps) console.log(`${s.step} ${s.variant || s.label || ''} status=${s.status} count=${s.count === undefined ? '' : s.count} id=${s.id || ''}`);
})();
