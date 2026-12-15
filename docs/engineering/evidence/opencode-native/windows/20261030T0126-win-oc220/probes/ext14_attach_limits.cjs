// Round 5: attachment size ceiling, Windows ACL-denied read, large data: URI,
// and PATCH/DELETE against an already-delivered inbox item.
const fs = require('fs');
const path = require('path');
const http = require('http');
const { execSync } = require('child_process');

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
    const r = http.request({ host: u.hostname, port: Number(u.port), path: reqPath, method, headers, timeout: 120000 }, (res) => {
      let d = ''; res.setEncoding('utf8'); res.on('data', (c) => { d += c; });
      res.on('end', () => {
        let j; try { j = d ? JSON.parse(d) : undefined; } catch { j = undefined; }
        // never keep an inlined base64 payload in the evidence
        let summary = null;
        if (j && j.data && j.data.payload && Array.isArray(j.data.payload.files)) {
          summary = j.data.payload.files.map((f) => ({ mime: f.mime, dataLength: (f.data || '').length, source: f.source ? f.source.type : null }));
          j = { data: { id: j.data.id, type: j.data.type, text: j.data.payload.text, files: summary, delivery: j.data.delivery } };
        }
        resolve({ status: res.statusCode, ms: Date.now() - started, json: j, bytes: Buffer.byteLength(d), error: res.statusCode >= 500 ? String(d).slice(0, 200) : undefined });
      });
    });
    r.on('error', (e) => resolve({ error: String(e), ms: Date.now() - started }));
    r.on('timeout', () => { r.destroy(); resolve({ error: 'timeout', ms: Date.now() - started }); });
    if (raw !== undefined) r.write(raw);
    r.end();
  });
}
const enc = encodeURIComponent;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const ps = (cmd) => { try { return execSync(`powershell.exe -NoProfile -Command "${cmd.replace(/"/g, '\\"')}"`, { encoding: 'utf8' }).replace(/\s+/g, ' ').trim(); } catch (e) { return 'PS-ERROR ' + String(e.message).slice(0, 120); } };
const out = { runId: 'R5-ATTACH-' + Date.now(), startedAt: new Date().toISOString(), steps: [] };
const uri = (p) => 'file:///' + p.replace(/\\/g, '/');

(async () => {
  const s = (await call('POST', '/api/session', { title: 'r5-attach', location: { directory: DIR } })).json.data;
  const sid = s.id;
  out.session = sid;

  // ---- size ladder (response payloads are summarised, never stored) ----
  for (const mib of [8, 16, 24, 48]) {
    const p = path.join(DIR, `r5-size-${mib}mib.txt`);
    fs.writeFileSync(p, 'Z'.repeat(mib * 1024 * 1024));
    const r = await call('POST', `/api/session/${enc(sid)}/prompt`, { text: `SIZE-${mib}MIB`, files: [{ uri: uri(p) }], delivery: 'steer' });
    out.steps.push({ name: `size-${mib}MiB`, fileBytes: mib * 1024 * 1024, status: r.status, ms: r.ms, responseBytes: r.bytes, inline: r.json && r.json.data ? r.json.data.files : null, error: r.json && r.json._tag ? r.json._tag + ':' + r.json.message : (r.error || null) });
  }

  // ---- large data: URI ----
  for (const mib of [8, 24]) {
    const b64 = Buffer.from('Q'.repeat(mib * 1024 * 1024)).toString('base64');
    const r = await call('POST', `/api/session/${enc(sid)}/prompt`, { text: `DATA-${mib}MIB`, files: [{ uri: 'data:text/plain;base64,' + b64 }], delivery: 'steer' });
    out.steps.push({ name: `data-uri-${mib}MiB`, requestBytes: b64.length, status: r.status, ms: r.ms, inline: r.json && r.json.data ? r.json.data.files : null, error: r.json && r.json._tag ? r.json._tag + ':' + r.json.message : (r.error || null) });
  }

  // ---- Windows ACL: deny read on our own test file, then restore ----
  const denied = path.join(DIR, 'r5-acl-denied.txt');
  fs.writeFileSync(denied, 'ACL-DENIED-CONTENT\n');
  const who = ps('$env:USERNAME');
  const denyOut = ps(`icacls.exe '${denied.replace(/'/g, '')}' /inheritance:r /deny '${who}:(R)'`);
  const canRead = ps(`try { (Get-Content '${denied}' -ErrorAction Stop) | Out-Null; 'READABLE' } catch { 'DENIED: ' + $_.Exception.GetType().Name }`);
  const att = await call('POST', `/api/session/${enc(sid)}/prompt`, { text: 'ACL-DENIED', files: [{ uri: uri(denied) }], delivery: 'steer' });
  out.steps.push({
    name: 'acl-denied-file',
    icacls: String(denyOut).slice(0, 160),
    powershellCanRead: canRead,
    promptStatus: att.status,
    promptError: att.json && att.json._tag ? att.json._tag + ':' + att.json.message : null,
    note: 'the service runs as the same user; a Deny ACE on the file should block it too',
  });
  const restore = ps(`icacls.exe '${denied}' /remove:d '${who}'`);
  out.steps.push({ name: 'acl-restored', icacls: String(restore).slice(0, 160), readableNow: ps(`try { (Get-Content '${denied}' -ErrorAction Stop) | Out-Null; 'READABLE' } catch { 'DENIED' }`) });

  // ---- delivered inbox item: PATCH / DELETE after consumption ----
  const s2 = (await call('POST', '/api/session', { title: 'r5-delivered', location: { directory: DIR } })).json.data;
  const sid2 = s2.id;
  const t0 = Date.now();
  await call('POST', `/api/session/${enc(sid2)}/prompt`, { text: 'MADE-SESSION-BUSY reply short', delivery: 'steer' });
  await sleep(300);
  const q = await call('POST', `/api/session/${enc(sid2)}/prompt`, { text: 'QUEUED-THEN-DELIVERED', delivery: 'queue' });
  const qid = q.json && q.json.data ? q.json.data.id : null;
  const inboxBefore = (await call('GET', `/api/session/${enc(sid2)}/inbox`)).json;
  // wait for it to be delivered (disappear from inbox and appear in messages)
  let delivered = false;
  for (let i = 0; i < 40 && !delivered; i++) {
    await sleep(1500);
    const ib = (await call('GET', `/api/session/${enc(sid2)}/inbox`)).json;
    const stillInInbox = Array.isArray(ib && ib.data) ? ib.data.some((x) => x.id === qid) : false;
    if (!stillInInbox) delivered = true;
  }
  const msgRead = await call('GET', `/api/session/${enc(sid2)}/message/${enc(qid)}`);
  const patchAfter = await call('PATCH', `/api/session/${enc(sid2)}/inbox/${enc(qid)}`, { delivery: 'steer' });
  const deleteAfter = await call('DELETE', `/api/session/${enc(sid2)}/inbox/${enc(qid)}`);
  out.steps.push({
    name: 'patch-delete-after-delivery',
    queuedId: qid,
    inboxBefore: Array.isArray(inboxBefore && inboxBefore.data) ? inboxBefore.data.map((x) => ({ id: x.id, delivery: x.delivery })) : inboxBefore,
    deliveredAfterMs: Date.now() - t0,
    inMessageList: msgRead.status,
    messageText: msgRead.json && msgRead.json.data ? ((msgRead.json.data.payload && msgRead.json.data.payload.text) || msgRead.json.data.text) : null,
    patchStatus: patchAfter.status,
    patchError: patchAfter.json && patchAfter.json._tag ? patchAfter.json._tag + ':' + patchAfter.json.message : null,
    deleteStatus: deleteAfter.status,
    deleteError: deleteAfter.json && deleteAfter.json._tag ? deleteAfter.json._tag + ':' + deleteAfter.json.message : null,
  });

  await call('DELETE', `/api/session/${enc(sid)}`);
  await call('DELETE', `/api/session/${enc(sid2)}`);
  for (const f of fs.readdirSync(DIR)) { if (/^r5-size-/.test(f)) { try { fs.unlinkSync(path.join(DIR, f)); } catch (e) { } } }
  out.endedAt = new Date().toISOString();
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log(out.steps.map((s) => `${s.name}: status=${s.status || s.promptStatus || s.patchStatus}/${s.deleteStatus || '-'} err=${String(s.error || s.promptError || s.patchError || '').slice(0, 70)}`).join('\n'));
})();
