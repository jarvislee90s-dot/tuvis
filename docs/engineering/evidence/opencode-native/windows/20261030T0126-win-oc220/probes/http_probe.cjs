const fs = require('fs');
const path = require('path');
const http = require('http');

const root = process.argv[2];
const outDir = process.argv[3];
const stateFile = path.join(root, 'xdg-state', 'opencode', 'service.json');
const reg = JSON.parse(fs.readFileSync(stateFile, 'utf8'));
const pass = reg.password;
const port = Number(new URL(reg.url).port);
const host = new URL(reg.url).hostname;

function req(method, pathname, headers = {}) {
  return new Promise((resolve) => {
    const started = Date.now();
    const r = http.request({ host, port, path: pathname, method, headers, timeout: 5000 }, (res) => {
      let body = '';
      res.setEncoding('utf8');
      res.on('data', (c) => { body += c; });
      res.on('end', () => resolve({ status: res.statusCode, headers: res.headers, body, ms: Date.now() - started }));
    });
    r.on('timeout', () => { r.destroy(new Error('timeout')); });
    r.on('error', (e) => resolve({ error: String(e), ms: Date.now() - started }));
    r.end();
  });
}

function basic(user, password) {
  return 'Basic ' + Buffer.from(`${user}:${password}`, 'utf8').toString('base64');
}

function sanitize(body) {
  if (!body) return body;
  let b = body;
  if (pass) b = b.split(pass).join('<REDACTED_PASSWORD>');
  return b.length > 4000 ? b.slice(0, 4000) + '…<truncated>' : b;
}

(async () => {
  const cases = [
    { name: 'no-auth', headers: {} },
    { name: 'wrong-password', headers: { authorization: basic('opencode', 'wrong-' + 'x'.repeat(20)) } },
    { name: 'wrong-user-correct-password', headers: { authorization: basic('not-opencode', pass) } },
    { name: 'correct-opencode', headers: { authorization: basic('opencode', pass) } },
    { name: 'bearer-correct-password', headers: { authorization: 'Bearer ' + pass } },
  ];
  const out = { sanitizedAt: new Date().toISOString(), endpoint: { host, port }, registration: { idPrefix: reg.id.slice(0, 8), version: reg.version, pid: reg.pid }, cases: [] };
  for (const c of cases) {
    const r = await req('GET', '/api/info', c.headers);
    out.cases.push({
      name: c.name,
      status: r.status,
      ms: r.ms,
      error: r.error,
      headers: r.headers ? {
        'content-type': r.headers['content-type'],
        'www-authenticate': r.headers['www-authenticate'],
        server: r.headers.server,
      } : undefined,
      body: sanitize(r.body),
    });
  }
  fs.writeFileSync(path.join(outDir, 'http_auth.json'), JSON.stringify(out, null, 2));
  console.log(JSON.stringify(out, null, 2));
})();
