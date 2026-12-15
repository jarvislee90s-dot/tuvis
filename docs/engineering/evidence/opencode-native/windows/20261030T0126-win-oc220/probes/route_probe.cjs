const fs = require('fs');
const path = require('path');
const http = require('http');

const root = process.argv[2];
const outDir = process.argv[3];
const reg = JSON.parse(fs.readFileSync(path.join(root, 'xdg-state', 'opencode', 'service.json'), 'utf8'));
const pass = reg.password;
const port = Number(new URL(reg.url).port);
const host = new URL(reg.url).hostname;

function req(method, pathname) {
  return new Promise((resolve) => {
    const r = http.request({
      host, port, path: pathname, method, timeout: 8000,
      headers: { authorization: 'Basic ' + Buffer.from(`opencode:${pass}`, 'utf8').toString('base64') },
    }, (res) => {
      let body = '';
      res.setEncoding('utf8');
      res.on('data', (c) => { body += c; });
      res.on('end', () => resolve({ status: res.statusCode, headers: res.headers, body }));
    });
    r.on('timeout', () => r.destroy(new Error('timeout')));
    r.on('error', (e) => resolve({ error: String(e) }));
    r.end();
  });
}

(async () => {
  const candidates = ['/openapi.json', '/doc', '/api/openapi.json', '/api/doc', '/api', '/api/info.pid', '/api/info/pid', '/api/session', '/api/sessions'];
  const out = { sanitizedAt: new Date().toISOString(), probes: [] };
  for (const p of candidates) {
    const r = await req('GET', p);
    let summary;
    if (r.body) {
      const ct = r.headers && r.headers['content-type'];
      if (ct && ct.includes('json')) {
        try {
          const j = JSON.parse(r.body);
          summary = { jsonKeys: Object.keys(j).slice(0, 20), openapi: j.openapi, info: j.info, pathCount: j.paths ? Object.keys(j.paths).length : undefined };
        } catch { summary = { bodyPrefix: r.body.slice(0, 200) }; }
      } else {
        summary = { bodyPrefix: r.body.replace(new RegExp(pass, 'g'), '<REDACTED>').slice(0, 200) };
      }
    }
    out.probes.push({ path: p, status: r.status, error: r.error, contentType: r.headers && r.headers['content-type'], summary });
    if (p === '/openapi.json' && r.status === 200 && r.body) {
      fs.writeFileSync(path.join(outDir, 'openapi.json'), r.body);
      out.probes[out.probes.length - 1].saved = 'openapi.json';
    }
  }
  fs.writeFileSync(path.join(outDir, 'route_probe.json'), JSON.stringify(out, null, 2));
  console.log(JSON.stringify(out, null, 2));
})();
