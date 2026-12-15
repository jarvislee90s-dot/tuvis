const fs = require('fs');
const path = require('path');
const http = require('http');

const root = process.argv[2];
const outFile = process.argv[3];
const reg = JSON.parse(fs.readFileSync(path.join(root, 'xdg-state', 'opencode', 'service.json'), 'utf8'));
const u = new URL(reg.url);
const auth = 'Basic ' + Buffer.from(`opencode:${reg.password}`, 'utf8').toString('base64');
const DIR = path.join(root, 'project');

function call(method, reqPath, body) {
  return new Promise((resolve) => {
    const payload = body === undefined ? undefined : JSON.stringify(body);
    const headers = { authorization: auth, accept: 'application/json' };
    if (payload !== undefined) { headers['content-type'] = 'application/json'; headers['content-length'] = Buffer.byteLength(payload); }
    const started = Date.now();
    const r = http.request({ host: u.hostname, port: Number(u.port), path: reqPath, method, headers, timeout: 30000 }, (res) => {
      let d = ''; res.setEncoding('utf8'); res.on('data', (c) => { d += c; });
      res.on('end', () => { let j; try { j = d ? JSON.parse(d) : undefined; } catch { j = undefined; } resolve({ status: res.statusCode, ms: Date.now() - started, json: j, text: d.slice(0, 500) }); });
    });
    r.on('error', (e) => resolve({ error: String(e) }));
    if (payload !== undefined) r.write(payload);
    r.end();
  });
}
const enc = encodeURIComponent;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const tok = (o) => Buffer.from(JSON.stringify(o)).toString('base64');
const dec = (t) => { try { return JSON.parse(Buffer.from(t, 'base64').toString('utf8')); } catch { return null; } };
const out = { runId: 'EXT6B-PAGING-' + Date.now(), startedAt: new Date().toISOString() };

(async () => {
  const s = await call('POST', '/api/session', { title: 'ext6b-paging', location: { directory: DIR } });
  const sid = s.json.data.id;
  out.session = sid;
  for (let i = 0; i < 10; i++) { await call('POST', `/api/session/${enc(sid)}/synthetic`, { text: 'P-HIST-' + String(i).padStart(2, '0') }); await sleep(120); }
  await sleep(6000);
  const full = await call('GET', `/api/session/${enc(sid)}/message?limit=200&order=asc`);
  const allIds = full.json.data.map((m) => m.id);
  out.groundTruth = { total: allIds.length, ascIds: allIds };

  async function walk(name, startQs, stepFn, maxPages) {
    const pages = [];
    let qs = startQs;
    const seen = new Set();
    for (let i = 0; i < maxPages; i++) {
      const r = await call('GET', `/api/session/${enc(sid)}/message?${qs}`);
      if (r.status !== 200) { pages.push({ page: i, qs, status: r.status, error: String(r.text).slice(0, 140) }); break; }
      const ids = r.json.data.map((m) => m.id);
      ids.forEach((x) => seen.add(x));
      pages.push({ page: i, qs: qs.slice(0, 130), count: ids.length, first: ids[0], last: ids[ids.length - 1], tokens: r.json.cursor ? { previous: dec(r.json.cursor.previous), next: dec(r.json.cursor.next) } : null });
      const nq = stepFn(r.json, ids);
      if (!nq) { pages.push({ page: i + 1, note: 'stop: no next qs' }); break; }
      if (nq === qs) { pages.push({ page: i + 1, note: 'stop: qs unchanged' }); break; }
      qs = nq;
    }
    return { name, pages, unique: seen.size, coverageOfAll: allIds.filter((x) => seen.has(x)).length };
  }

  const L = 3;
  const walks = [];
  // A: return server's next token in cursor[next]
  walks.push(await walk('A-cursor[next]=server-next', `limit=${L}&order=asc`,
    (j) => (j.cursor && j.cursor.next ? `limit=${L}&cursor[next]=${j.cursor.next}` : null), 12));
  // B: return server's next token in cursor[previous]
  walks.push(await walk('B-cursor[previous]=server-next', `limit=${L}&order=asc`,
    (j) => (j.cursor && j.cursor.previous ? `limit=${L}&cursor[previous]=${j.cursor.previous}` : null), 12));
  // C: hand-built asc/next from last id of page (keep order=asc too)
  walks.push(await walk('C-handmade-asc-next-with-order', `limit=${L}&order=asc`,
    (j, ids) => (ids.length ? `limit=${L}&order=asc&cursor[next]=${tok({ id: ids[ids.length - 1], order: 'asc', direction: 'next' })}` : null), 12));
  // D: hand-built asc/next without order param
  walks.push(await walk('D-handmade-asc-next-no-order', `limit=${L}&order=asc`,
    (j, ids) => (ids.length ? `limit=${L}&cursor[next]=${tok({ id: ids[ids.length - 1], order: 'asc', direction: 'next' })}` : null), 12));
  // E: hand-built desc/previous (walk backwards from newest), starting order=desc
  walks.push(await walk('E-handmade-desc-previous', `limit=${L}&order=desc`,
    (j, ids) => (ids.length ? `limit=${L}&cursor[previous]=${tok({ id: ids[ids.length - 1], order: 'desc', direction: 'previous' })}` : null), 12));
  // F: server next token, but re-encode with direction flipped to previous
  walks.push(await walk('F-server-next-flip-prev', `limit=${L}&order=asc`,
    (j) => (j.cursor && j.cursor.next ? `limit=${L}&cursor[previous]=${j.cursor.next}` : null), 12));

  out.walks = walks;
  out.verdict = walks.map((w) => ({ name: w.name, unique: w.unique, coverage: w.coverageOfAll, pages: w.pages.filter((p) => p.count).length, of: out.groundTruth.total }));

  // does limit have a max? and does an oversized limit error?
  const limits = [];
  for (const l of [1, 100, 101, 500, 1000, 5000, 0, -1, 1.5]) {
    const r = await call('GET', `/api/session/${enc(sid)}/message?limit=${l}&order=asc`);
    limits.push({ limit: l, status: r.status, count: r.json && r.json.data ? r.json.data.length : null, error: r.json && r.json._tag ? r.json.message : String(r.text).slice(0, 90) });
  }
  out.limitBounds = limits;

  // order variants
  const orders = [];
  for (const o of ['asc', 'desc', 'ASC', 'bogus']) {
    const r = await call('GET', `/api/session/${enc(sid)}/message?limit=2&order=${o}`);
    orders.push({ order: o, status: r.status, ids: r.json && r.json.data ? r.json.data.map((m) => m.id) : null, error: r.json && r.json._tag ? r.json._tag : null });
  }
  out.orderVariants = orders;

  // type filter on message list
  const typeFilter = [];
  for (const t of ['user', 'assistant', 'idle', 'synthetic', 'nope']) {
    const r = await call('GET', `/api/session/${enc(sid)}/message?limit=50&order=asc&types=${enc(t)}`);
    typeFilter.push({ type: t, status: r.status, got: r.json && r.json.data ? r.json.data.map((m) => m.type) : null, error: r.json && r.json._tag ? r.json._tag + ':' + r.json.message : null });
  }
  const r2 = await call('GET', `/api/session/${enc(sid)}/message?limit=50&order=asc&${enc('types[]')}=${enc('user')}`);
  typeFilter.push({ type: 'types[]=user', status: r2.status, got: r2.json && r2.json.data ? r2.json.data.map((m) => m.type) : null, error: r2.json && r2.json._tag ? r2.json._tag : null });
  out.typeFilter = typeFilter;

  await sleep(500);
  await call('DELETE', `/api/session/${enc(sid)}`);
  out.endedAt = new Date().toISOString();
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log(JSON.stringify(out.verdict, null, 1));
})();
