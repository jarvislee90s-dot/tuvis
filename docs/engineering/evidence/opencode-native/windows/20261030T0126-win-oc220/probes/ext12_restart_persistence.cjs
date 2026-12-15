// Round 5 restart persistence: does an `always` rule and an orphaned pending survive a
// service generation change? Only this round's own isolated service is killed (verified by
// "serve --service" command line AND ownership of the test port); the TUI supervisor restarts it.
const fs = require('fs');
const path = require('path');
const http = require('http');
const { execSync } = require('child_process');
const crypto = require('crypto');
const hash = (v) => crypto.createHash('sha256').update(String(v)).digest('hex').slice(0, 12);

const root = process.argv[2];
const outFile = process.argv[3];
const TEST_PORT = Number(process.argv[4]);
const DIRA = path.join(root, 'project');
const PROJECT_A = process.argv[5];

function ps(cmd) {
  try { return execSync(`powershell.exe -NoProfile -Command "${cmd.replace(/"/g, '\\"')}"`, { encoding: 'utf8' }).replace(/\s+/g, ' ').trim(); }
  catch (e) { return 'PS-ERROR ' + String(e.message).slice(0, 120); }
}

const out = { runId: 'R5-RESTART-' + Date.now(), startedAt: new Date().toISOString(), testPort: TEST_PORT };
let reg = null;
function loadReg() { reg = JSON.parse(fs.readFileSync(path.join(root, 'xdg-state', 'opencode', 'service.json'), 'utf8')); return reg; }
loadReg();

function call(method, reqPath, bodyArg, overrideReg) {
  const r = overrideReg || reg;
  return new Promise((resolve) => {
    const au = 'Basic ' + Buffer.from(`opencode:${r.password}`, 'utf8').toString('base64');
    const u2 = new URL(r.url);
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

(async () => {
  // ---- before ----
  out.before = {
    registration: { id: reg.id, pid: reg.pid, url: reg.url, version: reg.version, passwordLength: (reg.password || '').length, passwordHash12: hash(reg.password) },
    info: (await call('GET', '/api/info')).json,
    savedProjectA: (await call('GET', '/api/permission/saved?projectID=' + enc(PROJECT_A))).json,
    orphanPendingAtDirA: (await call('GET', '/api/permission/request?' + qloc(DIRA))).json,
    savedNoProject: (await call('GET', '/api/permission/saved')).json,
  };
  out.beforeStateFileMtime = fs.statSync(path.join(root, 'xdg-state', 'opencode', 'service.json')).mtime.toISOString();

  const oldPassword = reg.password; // kept in memory only; never serialised

  // ---- verify then kill only our isolated service ----
  const ownerLine = ps(`Get-NetTCPConnection -State Listen | Where-Object LocalPort -eq ${TEST_PORT} | Select-Object -First 1 -ExpandProperty OwningProcess`);
  const ownerPid = Number(String(ownerLine).match(/\d+/)?.[0]);
  const cmdLine = ps(`(Get-CimInstance Win32_Process -Filter ProcessId=${ownerPid}).CommandLine`);
  out.killGuard = { listenerPid: ownerPid, matchesRegistration: ownerPid === reg.pid, commandLineHasServeService: /serve\s+--service/.test(cmdLine) };
  if (ownerPid !== reg.pid || !/serve\s+--service/.test(cmdLine)) {
    out.aborted = 'listener is not this round isolated serve --service; refusing to kill';
    fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
    console.log('ABORTED: ' + out.aborted);
    return;
  }
  out.kill = ps(`taskkill.exe /PID ${ownerPid} /F`);

  // ---- wait for the supervisor to bring a new generation back ----
  let newReg = null;
  for (let i = 0; i < 40; i++) {
    await sleep(1000);
    try {
      const candidate = loadReg();
      if (candidate.pid !== ownerPid) { newReg = candidate; break; }
    } catch (e) { /* not written yet */ }
  }
  if (!newReg) { out.waitedForNewGeneration = 'timeout'; fs.writeFileSync(outFile, JSON.stringify(out, null, 2)); console.log('no new generation within 40s'); return; }

  out.after = {
    registration: { id: newReg.id, pid: newReg.pid, url: newReg.url, version: newReg.version, passwordLength: (newReg.password || '').length, passwordHash12: hash(newReg.password) },
    identityChanged: { id: newReg.id !== out.before.registration.id, pid: newReg.pid !== out.before.registration.pid, port: Number(new URL(newReg.url).port) === Number(new URL(out.before.registration.url).port) },
    info: (await call('GET', '/api/info', undefined, newReg)).json,
    savedProjectA: (await call('GET', '/api/permission/saved?projectID=' + enc(PROJECT_A), undefined, newReg)).json,
    orphanPendingAtDirA: (await call('GET', '/api/permission/request?' + qloc(DIRA), undefined, newReg)).json,
    savedNoProject: (await call('GET', '/api/permission/saved', undefined, newReg)).json,
  };

  // is the orphan replyable now? (its session is gone)
  const orphans = Array.isArray(out.after.orphanPendingAtDirA && out.after.orphanPendingAtDirA.data) ? out.after.orphanPendingAtDirA.data : [];
  if (orphans.length) {
    out.after.replyOrphan = await call('POST', `/api/session/${enc(orphans[0].sessionID)}/permission/${enc(orphans[0].id)}/reply`, { decision: 'reject' }, newReg);
  }
  out.verdict = {
    alwaysRuleSurvived: !!(out.after.savedProjectA && out.after.savedProjectA.data && out.after.savedProjectA.data.length),
    orphanPendingSurvived: orphans.length > 0,
    passwordHashChanged: hash(newReg.password) !== out.before.registration.passwordHash12,
    oldPasswordStillWorksOnNewGeneration: null,
  };

  // does the OLD credential still work against the new generation?
  
  const oldPw = oldPassword;
  out.after.oldPasswordProbeStatus = (await call('GET', '/api/info', undefined, { url: newReg.url, password: oldPw })).status;

  // ---- cleanup: remove the kept always rule ----
  const rules = (out.after.savedProjectA && out.after.savedProjectA.data) || [];
  out.cleanup = [];
  for (const r of rules) out.cleanup.push({ id: r.id, delete: (await call('DELETE', '/api/permission/saved/' + enc(String(r.id)), undefined, newReg)).status });
  out.savedAfterCleanup = (await call('GET', '/api/permission/saved?projectID=' + enc(PROJECT_A), undefined, newReg)).json;

  out.endedAt = new Date().toISOString();
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log('alwaysSurvived=' + out.verdict.alwaysRuleSurvived + ' orphanSurvived=' + out.verdict.orphanPendingSurvived + ' newPid=' + out.after.registration.pid + ' portSame=' + out.after.registration.identityChanged.port);
})();
