const fs = require('fs');
const path = require('path');
const http = require('http');

const root = process.argv[2];
const method = (process.argv[3] || 'GET').toUpperCase();
let reqPath = process.argv[4] || '/api/info';
if (!reqPath.startsWith('/')) reqPath = '/' + reqPath;
const bodyArg = process.argv[5];
const reg = JSON.parse(fs.readFileSync(path.join(root, 'xdg-state', 'opencode', 'service.json'), 'utf8'));
const pass = reg.password;
const port = Number(new URL(reg.url).port);
const host = new URL(reg.url).hostname;
const auth = 'Basic ' + Buffer.from(`opencode:${pass}`, 'utf8').toString('base64');

const body = bodyArg ? bodyArg : undefined;
const headers = { authorization: auth, accept: 'application/json' };
if (body !== undefined) {
  headers['content-type'] = 'application/json';
  headers['content-length'] = Buffer.byteLength(body);
}

const started = Date.now();
const r = http.request({ host, port, path: reqPath, method, headers, timeout: 30000 }, (res) => {
  let data = '';
  res.setEncoding('utf8');
  res.on('data', (c) => { data += c; });
  res.on('end', () => {
    let sanitized = data.split(pass).join('<REDACTED_PASSWORD>');
    if (sanitized.length > 20000) sanitized = sanitized.slice(0, 20000) + '…<truncated>';
    console.log(JSON.stringify({ request: { method, path: reqPath, hasBody: body !== undefined }, status: res.statusCode, ms: Date.now() - started, headers: { 'content-type': res.headers['content-type'] }, body: sanitized }, null, 2));
  });
});
r.on('timeout', () => r.destroy(new Error('timeout')));
r.on('error', (e) => { console.log(JSON.stringify({ request: { method, path: reqPath }, error: String(e), ms: Date.now() - started }, null, 2)); });
if (body !== undefined) r.write(body);
r.end();
