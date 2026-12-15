// Round 5, controlled persistence test: create an `always` rule and an orphaned pending,
// confirm they exist (and which file holds the rule), restart THIS round's isolated service,
// then confirm what survives. Kills only its own verified service PID.
const fs = require('fs');
const path = require('path');
const http = require('http');
const crypto = require('crypto');
const { execSync } = require('child_process');

const root = process.argv[2];
const outFile = process.argv[3];
const TEST_PORT = Number(process.argv[4]);
const DIRA = path.join(root, 'project');
const hash = (v) => crypto.createHash('sha256').update(String(v)).digest('hex').slice(0, 12);

function ps(cmd) {
  try { return execSync(`powershell.exe -NoProfile -Command "${cmd.replace(/"/g, '\\"')}"`, { encoding: 'utf8' }).replace(/\s+/g, ' ').trim(); }
  catch (e) { return 'PS-ERROR ' + String(e.message).slice(0, 100); }
}
let reg = JSON.parse(fs.readFileSync(path.join(root, 'xdg-state', 'opencode', 'service.json'), 'utf8'));
function call(method, reqPath, bodyArg, useReg) {
  const r = useReg || reg;
  return new Promise((resolve) => {
    const u2 = new URL(r.url);
    const au = 'Basic ' + Buffer.from(`opencode:${r.password}`, 'utf8').toString('base64');
    const raw = bodyArg === undefined ? undefined : JSON.stringify(bodyArg);
    const headers = { authorization: au, accept: 'application/json' };
    if (raw !== undefined) { headers['content-type'] = 'application/json'; headers['content-length'] = Buffer.byteLength(raw); }
    const req = http.request({ host: u2.hostname, port: Number(u2.port), path: reqPath, method, headers, timeout: 20000 }, (res) => {
      let d = ''; res.setEncoding('utf8'); res.on('data', (c) => { d += c; });
      res.on('end', () => { let j; try { j = d ? JSON.parse(d) : undefined; } catch { j = undefined; } resolve({ status: res.statusCode, json: j, text: d.slice(0, 300) }); });
    });
    req.on('error', (e) => resolve({ error: String(e) }));
    if (raw !== undefined) req.write(raw);
    req.end();
  });
}
const enc = encodeURIComponent;
const qloc = (d) => encodeURIComponent('location[directory]') + '=' + enc(d);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const RULE = 'cat r5-persistence-' + Date.now() + '.txt';
const ORPHAN = 'cat r5-orphan-' + Date.now() + '.txt';
const out = { runId: 'R5-PERSIST-' + Date.now(), startedAt: new Date().toISOString(), rule: RULE, orphanResource: ORPHAN };

function scanFilesFor(needle) {
  const hits = [];
  const walk = (d, depth) => {
    if (depth > 5) return;
    let ents; try { ents = fs.readdirSync(d, { withFileTypes: true }); } catch { return; }
    for (const e of ents) {
      const full = path.join(d, e.name);
      if (e.isDirectory()) { walk(full, depth + 1); continue; }
      let st; try { st = fs.statSync(full); } catch { continue; }
      if (st.size > 200 * 1024 * 1024) continue;
      try {
        const buf = fs.readFileSync(full);
        if (buf.includes(needle)) hits.push({ file: path.relative(root, full), size: st.size, mtime: st.mtime.toISOString() });
      } catch (e) { /* locked */ }
    }
  };
  walk(root, 0);
  return hits;
}

(async () => {
  const sA = (await call('POST', '/api/session', { title: 'r5-persist', location: { directory: DIRA }, permissions: [{ action: 'shell', resource: '*', effect: 'ask' }] })).json.data;
  const sB = (await call('POST', '/api/session', { title: 'r5-orphan-host', location: { directory: DIRA }, permissions: [{ action: 'shell', resource: '*', effect: 'ask' }] })).json.data;
  out.sessions = { A: sA.id, Aproject: sA.projectID, B: sB.id };
  const globalBaseline = ((await call('GET', '/api/permission/request?' + qloc(DIRA))).json || {}).data || [];
  out.globalBaselineCount = globalBaseline.length;

  // always rule on session A
  await call('POST', `/api/session/${enc(sA.id)}/permission`, { action: 'shell', resources: [RULE], save: [RULE] });
  let pa = ((await call('GET', `/api/session/${enc(sA.id)}/permission?` + qloc(DIRA))).json || {}).data || [];
  if (pa.length) await call('POST', `/api/session/${enc(sA.id)}/permission/${enc(pa[0].id)}/reply`, { decision: 'always' });
  out.savedBeforeRestart = (await call('GET', '/api/permission/saved?projectID=' + enc(sA.projectID))).json;

  // orphan pending: create on B then delete B
  await call('POST', `/api/session/${enc(sB.id)}/permission`, { action: 'shell', resources: [ORPHAN], save: [ORPHAN] });
  const pb = ((await call('GET', `/api/session/${enc(sB.id)}/permission?` + qloc(DIRA))).json || {}).data || [];
  out.orphanCreated = pb.length;
  await call('DELETE', `/api/session/${enc(sB.id)}`);
  await sleep(500);
  out.pendingGlobalBeforeRestart = ((await call('GET', '/api/permission/request?' + qloc(DIRA))).json || {}).data || [];

  out.filesHoldingRuleBefore = scanFilesFor(RULE);
  out.filesHoldingOrphanBefore = scanFilesFor(ORPHAN);
  out.stateFileMtimeBefore = fs.statSync(path.join(root, 'xdg-state', 'opencode', 'service.json')).mtime.toISOString();

  // ---- restart our own verified service ----
  const ownerPid = Number(String(ps(`Get-NetTCPConnection -State Listen | Where-Object LocalPort -eq ${TEST_PORT} | Select-Object -First 1 -ExpandProperty OwningProcess`)).match(/\d+/)?.[0]);
  const cmdLine = ps(`(Get-CimInstance Win32_Process -Filter ProcessId=${ownerPid}).CommandLine`);
  out.killGuard = { listenerPid: ownerPid, matchesRegistration: ownerPid === reg.pid, isServeService: /serve\s+--service/.test(cmdLine) };
  const oldPassword = reg.password;
  if (ownerPid !== reg.pid || !/serve\s+--service/.test(cmdLine)) {
    out.aborted = 'refusing to kill: listener is not this round isolated serve --service';
  } else {
    out.kill = ps(`taskkill.exe /PID ${ownerPid} /F`);
    for (let i = 0; i < 40; i++) {
      await sleep(1000);
      const cand = JSON.parse(fs.readFileSync(path.join(root, 'xdg-state', 'opencode', 'service.json'), 'utf8'));
      if (cand.pid !== ownerPid) { reg = cand; break; }
    }
  }

  out.afterRestart = {
    registration: { id: reg.id, pid: reg.pid, url: reg.url, version: reg.version, passwordHash12: hash(reg.password) },
    savedAfterRestart: (await call('GET', '/api/permission/saved?projectID=' + enc(sA.projectID))).json,
    pendingGlobalAfterRestart: (await call('GET', '/api/permission/request?' + qloc(DIRA))).json,
    sessionAStillReadable: (await call('GET', `/api/session/${enc(sA.id)}`)).status,
    doesRuleAutoAllowNow: (await call('POST', `/api/session/${enc(sA.id)}/permission`, { action: 'shell', resources: [RULE], save: [RULE] })).json,
    filesHoldingRuleAfter: scanFilesFor(RULE),
    filesHoldingOrphanAfter: scanFilesFor(ORPHAN),
    stateFileMtimeAfter: fs.statSync(path.join(root, 'xdg-state', 'opencode', 'service.json')).mtime.toISOString(),
  };
  out.passwordHashBefore = hash(oldPassword);
  out.oldPasswordStillWorksAfterRestart = (await call('GET', '/api/info', undefined, { url: reg.url, password: oldPassword })).status;

  // cleanup
  const leftover = ((await call('GET', `/api/session/${enc(sA.id)}/permission?` + qloc(DIRA))).json || {}).data || [];
  for (const it of leftover) await call('POST', `/api/session/${enc(sA.id)}/permission/${enc(it.id)}/reply`, { decision: 'reject' });
  const rulesAfter = (out.afterRestart.savedAfterRestart || {}).data || [];
  out.cleanup = [];
  for (const r of rulesAfter) out.cleanup.push({ id: r.id, delete: (await call('DELETE', '/api/permission/saved/' + enc(String(r.id)))).status });
  out.sessionsDeleted = [];
  for (const id of [sA.id, sB.id]) out.sessionsDeleted.push({ id, status: (await call('DELETE', `/api/session/${enc(id)}`)).status });
  out.savedFinal = (await call('GET', '/api/permission/saved?projectID=' + enc(sA.projectID))).json;
  out.pendingGlobalFinal = (await call('GET', '/api/permission/request?' + qloc(DIRA))).json;

  out.verdict = {
    alwaysRuleSurvivedRestart: rulesAfter.length > 0,
    orphanPendingSurvivedRestart: (((out.afterRestart.pendingGlobalAfterRestart || {}).data) || []).length,
    ruleStoredInFile: out.filesHoldingRuleBefore.length > 0,
    ruleFilesBefore: out.filesHoldingRuleBefore.map((f) => f.file),
    ruleFilesAfter: out.afterRestart.filesHoldingRuleAfter.map((f) => f.file),
    orphanFilesBefore: out.filesHoldingOrphanBefore.map((f) => f.file),
    orphanFilesAfter: out.afterRestart.filesHoldingOrphanAfter.map((f) => f.file),
  };
  out.endedAt = new Date().toISOString();
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log('ruleBefore=' + JSON.stringify((out.savedBeforeRestart || {}).data) + '\n  survived=' + out.verdict.alwaysRuleSurvivedRestart + ' orphanAfter=' + out.verdict.orphanPendingSurvivedRestart + ' ruleInFile=' + out.verdict.ruleStoredInFile + ' files=' + JSON.stringify(out.verdict.ruleFilesBefore) + ' oldPwWorks=' + out.oldPasswordStillWorksAfterRestart);
})();
