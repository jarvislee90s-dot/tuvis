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

function get(p) {
  return new Promise((resolve) => {
    const r = http.request({ host, port, path: p, headers: { authorization: auth }, timeout: 8000 }, (res) => {
      let d = '';
      res.setEncoding('utf8');
      res.on('data', (c) => { d += c; });
      res.on('end', () => resolve({ status: res.statusCode, body: d }));
    });
    r.on('error', (e) => resolve({ error: String(e) }));
    r.on('timeout', () => r.destroy());
    r.end();
  });
}

function locQuery(dir) {
  return 'location%5Bdirectory%5D=' + encodeURIComponent(dir);
}

(async () => {
  const variants = [
    ['exact', A],
    ['forward', A.replace(/\\/g, '/')],
    ['lowercase-drive', A.replace(/^E:/, 'e:')],
    ['trailing-backslash', A + '\\'],
    ['file-uri', 'file:///' + A.replace(/\\/g, '/').replace(/ /g, '%20')],
    ['B', B],
  ];
  const out = { sanitizedAt: new Date().toISOString(), A, B, results: [] };
  for (const [name, dir] of variants) {
    for (const base of ['/api/location', '/api/form', '/api/permission/request']) {
      const p = `${base}?${locQuery(dir)}`;
      const r = await get(p);
      out.results.push({ base, name, status: r.status, body: (r.body || r.error || '').slice(0, 800) });
    }
  }
  for (const base of ['/api/location', '/api/form', '/api/permission/request']) {
    const r = await get(base);
    out.results.push({ base, name: 'no-param', status: r.status, body: (r.body || r.error || '').slice(0, 800) });
  }
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  for (const r of out.results) console.log(`${r.base} ${r.name} status=${r.status} ${r.body.replace(/\n/g, ' ').slice(0, 240)}`);
})();
