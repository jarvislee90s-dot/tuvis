// Round 5: does the attachment channel preserve binary bytes exactly, and how is MIME detected?
// Runs against the isolated instance only; stores only hashes/lengths, never file content.
const fs = require('fs');
const path = require('path');
const http = require('http');
const crypto = require('crypto');

const root = process.argv[2];
const outFile = process.argv[3];
const reg = JSON.parse(fs.readFileSync(path.join(root, 'xdg-state', 'opencode', 'service.json'), 'utf8'));
const u = new URL(reg.url);
const auth = 'Basic ' + Buffer.from(`opencode:${reg.password}`, 'utf8').toString('base64');
const DIR = path.join(root, 'project', 'attach-types');
fs.mkdirSync(DIR, { recursive: true });

function call(method, reqPath, bodyArg) {
  return new Promise((resolve) => {
    const raw = bodyArg === undefined ? undefined : JSON.stringify(bodyArg);
    const headers = { authorization: auth, accept: 'application/json' };
    if (raw !== undefined) { headers['content-type'] = 'application/json'; headers['content-length'] = Buffer.byteLength(raw); }
    const r = http.request({ host: u.hostname, port: Number(u.port), path: reqPath, method, headers, timeout: 60000 }, (res) => {
      let d = ''; res.setEncoding('utf8'); res.on('data', (c) => { d += c; });
      res.on('end', () => { let j; try { j = d ? JSON.parse(d) : undefined; } catch { j = undefined; } resolve({ status: res.statusCode, json: j }); });
    });
    r.on('error', (e) => resolve({ error: String(e) }));
    if (raw !== undefined) r.write(raw);
    r.end();
  });
}
const enc = encodeURIComponent;
const sha = (b) => crypto.createHash('sha256').update(b).digest('hex').slice(0, 16);
const out = { runId: 'R5-ATTACH-TYPES-' + Date.now(), startedAt: new Date().toISOString(), cases: [] };

// fixtures: real-ish headers so MIME sniffing has something to work with
const zip = Buffer.concat([
  Buffer.from([0x50, 0x4b, 0x05, 0x06]), Buffer.alloc(4, 0), Buffer.alloc(4, 0),
  Buffer.alloc(2, 0), Buffer.alloc(2, 0), Buffer.alloc(2, 0), Buffer.alloc(2, 0),
  Buffer.alloc(4, 0), Buffer.alloc(4, 0),
]);
const pdf = Buffer.from('%PDF-1.7\n1 0 obj<</Type/Catalog>>endobj\ntrailer<</Root 1 0 R>>\n%%EOF\n', 'utf8');
const gif = Buffer.from('GIF89a' + '\u0001\u0000\u0001\u0000\u0080\u0000\u0000\u0000\u0000\u0000\u0000\u0000\u0000!\u00f9\u0004\u0001\u0000\u0000\u0002\u0000,\u0000\u0000\u0000\u0000\u0001\u0000\u0001\u0000\u0000\u0002\u0002D\u0001\u0000;', 'latin1');
const jpg = Buffer.concat([Buffer.from([0xff, 0xd8, 0xff, 0xe0]), Buffer.alloc(64, 0x11), Buffer.from([0xff, 0xd9])]);
const utf16 = Buffer.concat([Buffer.from([0xff, 0xfe]), Buffer.from('中文AB', 'utf16le')]);
const crlfTxt = Buffer.from('line one\r\nline two\r\n', 'utf8');
const binBlob = Buffer.from(Array.from({ length: 4096 }, (_, i) => i % 256));
const empty = Buffer.alloc(0);

const fixtures = [
  { name: 'empty-zip', file: 't.zip', data: zip },
  { name: 'minimal-pdf', file: 't.pdf', data: pdf },
  { name: 'minimal-gif', file: 't.gif', data: gif },
  { name: 'minimal-jpg', file: 't.jpg', data: jpg },
  { name: 'utf16-text', file: 't-utf16.txt', data: utf16 },
  { name: 'crlf-text', file: 't-crlf.txt', data: crlfTxt },
  { name: 'raw-binary-4k', file: 't.bin', data: binBlob },
  { name: 'empty-file', file: 't-empty.txt', data: empty },
  { name: 'no-extension', file: 't-noext', data: binBlob },
];

(async () => {
  const s = (await call('POST', '/api/session', { title: 'r5-attach-types', location: { directory: DIR } })).json.data;
  out.session = s.id;
  for (const f of fixtures) {
    const p = path.join(DIR, f.file);
    fs.writeFileSync(p, f.data);
    const r = await call('POST', `/api/session/${enc(s.id)}/prompt`, { text: 'TYPE-' + f.name, files: [{ uri: 'file:///' + p.replace(/\\/g, '/') }], delivery: 'steer' });
    const rec = { name: f.name, file: f.file, originalBytes: f.data.length, originalSha16: sha(f.data), status: r.status };
    const d = r.json && r.json.data;
    if (d && d.payload && Array.isArray(d.payload.files) && d.payload.files.length) {
      const file = d.payload.files[0];
      rec.mime = file.mime;
      rec.sourceType = file.source ? file.source.type : null;
      rec.base64Length = (file.data || '').length;
      const back = Buffer.from(file.data || '', 'base64');
      rec.decodedBytes = back.length;
      rec.decodedSha16 = sha(back);
      rec.byteExactRoundTrip = back.equals(f.data);
    } else if (r.json && r.json._tag) {
      rec.error = r.json._tag + ':' + r.json.message;
    }
    out.cases.push(rec);
  }
  await call('DELETE', `/api/session/${enc(s.id)}`);
  out.summary = {
    exactRoundTrips: out.cases.filter((c) => c.byteExactRoundTrip === true).map((c) => c.name),
    failures: out.cases.filter((c) => c.byteExactRoundTrip === false || c.error).map((c) => ({ name: c.name, error: c.error || 'bytes differ', mime: c.mime, in: c.originalBytes, out: c.decodedBytes })),
    mimes: Object.fromEntries(out.cases.filter((c) => c.mime).map((c) => [c.name, c.mime])),
  };
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log(JSON.stringify(out.summary, null, 1));
})();
