const fs = require('fs');
const path = require('path');
const http = require('http');
const crypto = require('crypto');
const { spawnSync } = require('child_process');

const root = process.argv[2];
const outFile = process.argv[3];
const stateFile = path.join(root, 'xdg-state', 'opencode', 'service.json');
const hash = (s) => crypto.createHash('sha256').update(String(s)).digest('hex').slice(0, 16);
const readReg = () => JSON.parse(fs.readFileSync(stateFile, 'utf8'));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function api(reg, passwordOverride) {
  return new Promise((resolve) => {
    const pass = passwordOverride || reg.password;
    const auth = 'Basic ' + Buffer.from(`opencode:${pass}`, 'utf8').toString('base64');
    const r = http.request({ host: new URL(reg.url).hostname, port: Number(new URL(reg.url).port), path: '/api/info', method: 'GET', headers: { authorization: auth, accept: 'application/json' }, timeout: 8000 }, (res) => {
      let d = '';
      res.setEncoding('utf8');
      res.on('data', (c) => { d += c; });
      res.on('end', () => resolve({ status: res.statusCode, body: d.split(pass).join('<REDACTED>') }));
    });
    r.on('error', (e) => resolve({ error: String(e) }));
    r.on('timeout', () => r.destroy());
    r.end();
  });
}
function procInfo(pid) {
  const ps = spawnSync('powershell.exe', ['-NoProfile', '-Command', `Get-CimInstance Win32_Process -Filter "ProcessId=${pid}" | Select-Object ProcessId,ParentProcessId,Name,CreationDate,CommandLine | ConvertTo-Json -Depth 3`], { encoding: 'utf8' });
  return (ps.stdout || '').trim();
}
function waitForRestart(oldPid, ms) {
  const deadline = Date.now() + ms;
  while (Date.now() < deadline) {
    try {
      const r = readReg();
      if (r.pid !== oldPid) {
        const p = procInfo(r.pid);
        if (p.includes('serve --service') && new URL(r.url).port === '28932') {
          return { reg: r, proc: p };
        }
      }
    } catch {}
  }
  return undefined;
}
(async () => {
  const out = { startedAt: new Date().toISOString(), samples: [] };
  for (let i = 1; i <= 3; i++) {
    let before;
    try { before = readReg(); } catch (e) { out.samples.push({ sample: i, error: 'no state: ' + e }); break; }
    const beforeProc = procInfo(before.pid);
    if (String(new URL(before.url).port) !== '28932' || !beforeProc.includes('serve --service')) {
      out.samples.push({ sample: i, aborted: 'refusing to kill non-test service', before: { pid: before.pid, url: before.url }, beforeProc });
      break;
    }
    const kill = spawnSync('taskkill.exe', ['/PID', String(before.pid), '/F'], { encoding: 'utf8', windowsHide: true });
    let after = waitForRestart(before.pid, 25000);
    let startedNewTui = false;
    if (!after) {
      const ps = spawnSync('powershell.exe', ['-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', path.join(__dirname, 'start_tui2.ps1'), '-Label', 'restart-' + i], { encoding: 'utf8', windowsHide: true, timeout: 30000 });
      startedNewTui = true;
      await sleep(1000);
      after = waitForRestart(before.pid, 25000);
      out.samples.push({ sample: i, startedNewTui, startOutput: (ps.stdout || '').trim(), startError: (ps.stderr || '').trim() });
    }
    if (!after) {
      out.samples.push({ sample: i, before: { id: before.id.slice(0, 8), pid: before.pid, port: new URL(before.url).port, version: before.version, passwordHash: hash(before.password) }, kill: { status: kill.status, stdout: kill.stdout, stderr: kill.stderr }, error: 'no restart within 25s' });
      break;
    }
    const oldAuth = await api(after.reg, before.password);
    const newAuth = await api(after.reg);
    out.samples.push({
      sample: i,
      kill: { status: kill.status },
      startedNewTui,
      before: { idPrefix: before.id.slice(0, 8), pid: before.pid, port: new URL(before.url).port, version: before.version, passwordHash: hash(before.password), proc: beforeProc },
      after: { idPrefix: after.reg.id.slice(0, 8), pid: after.reg.pid, port: new URL(after.reg.url).port, version: after.reg.version, passwordHash: hash(after.reg.password), proc: after.proc },
      changes: { id: before.id !== after.reg.id, pid: before.pid !== after.reg.pid, port: new URL(before.url).port !== new URL(after.reg.url).port, password: hash(before.password) !== hash(after.reg.password) },
      oldPasswordStatus: oldAuth.status,
      newPasswordStatus: newAuth.status,
    });
    console.log(JSON.stringify(out.samples[out.samples.length - 1], null, 2));
    await sleep(1500);
  }
  const exe = 'C:/Users/%USER%/AppData/Roaming/npm/node_modules/@opencode/cli/bin/opencode.exe';
  try { const st = fs.statSync(exe); out.binaryAfter = { size: st.size, mtime: st.mtime.toISOString() }; } catch (e) { out.binaryAfter = String(e); }
  try { out.versionAfter = spawnSync('opencode.cmd', ['--version'], { encoding: 'utf8', windowsHide: true, shell: true }).stdout.trim(); } catch (e) { out.versionAfter = String(e); }
  try { out.updateLog = fs.readFileSync(path.join(root, 'xdg-data', 'opencode', 'log', 'opencode.log'), 'utf8').split('\n').filter((l) => l.includes('update check') || l.includes('OpenCode update')).slice(-5); } catch {}
  out.finishedAt = new Date().toISOString();
  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log('DONE ' + outFile);
})();
