// Round 6 (closeout minimal evidence gap): the multi-file attachment budget.
// Earlier rounds only ever sent ONE file per prompt, so the reviewer's open question
// "单文件 / 多文件 / 整页预算是否一致" had no data. Runs on THIS round's isolated
// instance only (autoupdate disabled, isolation proven via opencode debug paths).
const fs = require('fs');
const path = require('path');
const http = require('http');

const root = process.argv[2];
const outFile = process.argv[3];
const reg = JSON.parse(fs.readFileSync(path.join(root, 'xdg-state', 'opencode', 'service.json'), 'utf8'));
const u = new URL(reg.url);
const auth = 'Basic ' + Buffer.from(`opencode:${reg.password}`, 'utf8').toString('base64');
const DIR = path.join(root, 'project');
fs.mkdirSync(DIR, { recursive: true });

function call(method, reqPath, bodyArg) {
  return new Promise((resolve) => {
    const raw = bodyArg === undefined ? undefined : JSON.stringify(bodyArg);
    const headers = { authorization: auth, accept: 'application/json' };
    if (raw !== undefined) { headers['content-type'] = 'application/json'; headers['content-length'] = Buffer.byteLength(raw); }
    const started = Date.now();
    const r = http.request({ host: u.hostname, port: Number(u.port), path: reqPath, method, headers, timeout: 180000 }, (res) => {
      let d = ''; res.setEncoding('utf8'); res.on('data', (c) => { d += c; });
      res.on('end', () => {
        let j; try { j = d ? JSON.parse(d) : undefined; } catch { j = undefined; }
        // keep only shapes/lengths, never the base64 content
        let files = null, text = null, id = null;
        if (j && j.data && j.data.payload) {
          id = j.data.id; text = j.data.payload.text;
          files = (j.data.payload.files || []).map((f) => ({ mime: f.mime, b64: (f.data || '').length, src: f.source ? f.source.type : null }));
          j = { data: { id, type: j.data.type, text, files, delivery: j.data.delivery } };
        }
        resolve({ status: res.statusCode, ms: Date.now() - started, json: j, responseBytes: Buffer.byteLength(d) });
      });
    });
    r.on('error', (e) => resolve({ error: String(e), ms: Date.now() - started }));
    r.on('timeout', () => { r.destroy(); resolve({ error: 'timeout', ms: Date.now() - started }); });
    if (raw !== undefined) r.write(raw);
    r.end();
  });
}
const enc = encodeURIComponent;
const uri = (p) => 'file:///' + p.replace(/\\/g, '/');
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const out = { runId: 'R6-MULTI-ATTACH-' + Date.now(), startedAt: new Date().toISOString(), version: reg.version, cases: [] };

function makeFile(name, mib) {
  const p = path.join(DIR, name);
  fs.writeFileSync(p, 'M'.repeat(mib * 1024 * 1024));
  return { path: p, bytes: mib * 1024 * 1024 };
}

(async () => {
  const s = (await call('POST', '/api/session', { title: 'r6-multi-attach', location: { directory: DIR } })).json.data;
  out.session = { id: s.id, projectID: s.projectID, location: s.location };

  const f8a = makeFile('r6-a8.txt', 8), f8b = makeFile('r6-b8.txt', 8);
  const f1 = makeFile('r6-c1.txt', 1);
  const f24 = makeFile('r6-big24.txt', 24);

  async function run(name, files, note) {
    const r = await call('POST', `/api/session/${enc(out.session.id)}/prompt`, { text: name, files: files.map((f) => ({ uri: uri(f.path) })), delivery: 'steer' });
    const rec = {
      name, note,
      fileCount: files.length,
      totalRawBytes: files.reduce((a, f) => a + f.bytes, 0),
      status: r.status, ms: r.ms,
      responseBytes: r.responseBytes,
      inlineFiles: r.json && r.json.data ? r.json.data.files : null,
      messageCreated: !!(r.json && r.json.data && r.json.data.id),
      messageId: r.json && r.json.data ? r.json.data.id : null,
      error: r.json && r.json._tag ? r.json._tag + ':' + r.json.message : (r.error || null),
    };
    // did a rejected request leave any trace in the message list?
    if (r.status !== 200) {
      await sleep(200);
      const probe = r.json && r.json.data ? null : null;
      rec.listCheck = (await call('GET', `/api/session/${enc(out.session.id)}/message?limit=3&order=desc`)).json.data.map((m) => ({ type: m.type, text: String((m.payload && m.payload.text) || m.text || '').slice(0, 24) }));
    }
    out.cases.push(rec);
    return rec;
  }

  await run('two-8MiB', [f8a, f8b], '两个 8 MiB（合计 16 MiB，单文件均 < 20 MiB）：上限是每文件还是每请求？');
  await run('ten-2MiB', Array.from({ length: 10 }, (_, i) => makeFile(`r6-t${i}.txt`, 2)), '十个 2 MiB（合计 20 MiB，正好等于上限）');
  await run('mixed-oversize', [f1, f24, f8a], '合规+超限混发（1+24+8 MiB）：整请求失败还是部分接受？');
  await run('same-file-twice', [f1, f1], '同一文件挂两次：是否去重/是否各存一份 base64');
  await run('many-small-50', Array.from({ length: 50 }, (_, i) => { const p = path.join(DIR, `r6-s${i}.txt`); fs.writeFileSync(p, 'x'.repeat(1024)); return { path: p, bytes: 1024 }; }), '50 个 1 KiB 文件：是否有数量上限');

  // full-store weight: read the page back and measure bytes, this is what a phone view costs
  const page = await call('GET', `/api/session/${enc(out.session.id)}/message?limit=50&order=asc`);
  const arr = (page.json && page.json.data) || [];
  out.readBack = {
    status: page.status,
    responseBytes: page.responseBytes,
    messageCount: arr.length,
    perMessageBytes: arr.map((m) => ({
      id: m.id,
      type: m.type,
      text: String((m.payload && m.payload.text) || m.text || '').slice(0, 20),
      fileCount: (m.payload && m.payload.files) ? m.payload.files.length : 0,
      inlineBytes: m.payload && m.payload.files ? m.payload.files.reduce((a, f) => a + (f.data || '').length, 0) : 0,
    })),
  };

  await call('DELETE', `/api/session/${enc(out.session.id)}`);
  out.endedAt = new Date().toISOString();
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log(out.cases.map((c) => `${c.name}: ${c.fileCount} files total=${(c.totalRawBytes / 1048576).toFixed(1)}MiB -> status=${c.status} respBytes=${c.responseBytes} msgCreated=${c.messageCreated} err=${String(c.error || '').slice(0, 64)}`).join('\n'));
  console.log('readBack bytes=' + out.readBack.responseBytes + ' messages=' + out.readBack.messageCount);
})();
