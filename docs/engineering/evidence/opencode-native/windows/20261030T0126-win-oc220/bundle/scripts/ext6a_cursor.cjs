const fs = require('fs');
const path = require('path');
const http = require('http');

const root = process.argv[2];
const outFile = process.argv[3];
const reg = JSON.parse(fs.readFileSync(path.join(root, 'xdg-state', 'opencode', 'service.json'), 'utf8'));
const auth = 'Basic ' + Buffer.from(`opencode:${reg.password}`, 'utf8').toString('base64');
const u = new URL(reg.url);
const DIR = path.join(root, 'project');

function call(method, reqPath, body) {
  return new Promise((resolve) => {
    const payload = body === undefined ? undefined : JSON.stringify(body);
    const headers = { authorization: auth, accept: 'application/json' };
    if (payload !== undefined) { headers['content-type'] = 'application/json'; headers['content-length'] = Buffer.byteLength(payload); }
    const started = Date.now();
    const r = http.request({ host: u.hostname, port: Number(u.port), path: reqPath, method, headers, timeout: 30000 }, (res) => {
      let d = ''; res.setEncoding('utf8'); res.on('data', (c) => { d += c; });
      res.on('end', () => { let json; try { json = d ? JSON.parse(d) : undefined; } catch { json = undefined; } resolve({ status: res.statusCode, ms: Date.now() - started, json, text: d }); });
    });
    r.on('error', (e) => resolve({ error: String(e) }));
    if (payload !== undefined) r.write(payload);
    r.end();
  });
}
const enc = encodeURIComponent;
const out = { runId: 'EXT6A-' + Date.now(), steps: [] };

(async () => {
  const s = await call('POST', '/api/session', { title: 'cursor-shape', location: { directory: DIR } });
  const sid = s.json.data.id;
  out.session = sid;
  for (let i = 0; i < 12; i++) await call('POST', `/api/session/${enc(sid)}/synthetic`, { text: 'HIST-' + String(i).padStart(2, '0') });

  const p0 = await call('GET', `/api/session/${enc(sid)}/message?limit=3&order=asc`);
  out.firstPage = { status: p0.status, topKeys: Object.keys(p0.json), count: p0.json.data.length, ids: p0.json.data.map((m) => m.id), cursor: p0.json.cursor, cursorType: typeof p0.json.cursor };

  const c = p0.json.cursor;
  const forms = [];
  const tries = [
    ['json-escaped', `limit=3&cursor=${enc(JSON.stringify(c))}`],
    ['object-literal-raw', `limit=3&cursor=${JSON.stringify(c)}`],
    ['scalar-if-string', `limit=3&cursor=${enc(String(c))}`],
  ];
  if (c && typeof c === 'object') {
    for (const k of Object.keys(c)) tries.push(['deepObject-' + k, `limit=3&cursor[${k}]=${enc(String(c[k]))}`]);
    tries.push(['all-deepObject', `limit=3&` + Object.entries(c).map(([k, v]) => `cursor[${k}]=${enc(String(v))}`).join('&')]);
    tries.push(['bracket-no-enc', `limit=3&cursor[directory]=${c.directory}&cursor[n]=${c.n}`]);
  }
  for (const [name, qs] of tries) {
    let safe;
    try { safe = encodeURI(qs).replace(/%5B/g, '[').replace(/%5D/g, ']'); } catch { safe = qs; }
    const r = await call('GET', `/api/session/${enc(sid)}/message?${qs}`);
    forms.push({ name, qs: qs.slice(0, 160), status: r.status, ids: r.json && r.json.data ? r.json.data.map((m) => m.id) : null, error: r.json && r.json._tag ? r.json.message : (r.text ? String(r.text).slice(0, 100) : r.error) });
  }
  out.forms = forms;

  // walk using whichever worked
  const good = forms.find((f) => f.status === 200 && f.ids && f.ids.length);
  if (good) {
    const pages = [];
    let cursor = c;
    for (let page = 0; page < 8; page++) {
      const qs = good.name === 'json-escaped' ? `limit=3&cursor=${enc(JSON.stringify(cursor))}`
        : good.name.startsWith('all-deepObject') ? `limit=3&` + Object.entries(cursor).map(([k, v]) => `cursor[${k}]=${enc(String(v))}`).join('&')
          : `limit=3&cursor=${enc(String(cursor))}`;
      const r = await call('GET', `/api/session/${enc(sid)}/message?${qs}`);
      if (r.status !== 200) { pages.push({ page, status: r.status, error: String(r.text).slice(0, 140) }); break; }
      pages.push({ page, ids: r.json.data.map((m) => m.id), cursor: r.json.cursor });
      if (!r.json.cursor) break;
      if (JSON.stringify(r.json.cursor) === JSON.stringify(cursor)) { pages.push({ page, note: 'cursor-unchanged-stop' }); break; }
      cursor = r.json.cursor;
    }
    out.walk = { using: good.name, pages };
    const flat = out.walk.pages.flatMap((p) => p.ids || []);
    out.walk.summary = { collected: flat.length, unique: new Set(flat).size };
  }
  await call('DELETE', `/api/session/${enc(sid)}`);
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log('cursorType=' + out.firstPage.cursorType + ' good=' + (good ? good.name : 'none'));
})();
