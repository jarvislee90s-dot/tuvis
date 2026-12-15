const fs = require('fs');
const path = require('path');
const http = require('http');
const crypto = require('crypto');
const { spawnSync } = require('child_process');

const root = process.argv[2];
const outFile = process.argv[3];
const stateFile = path.join(root, 'xdg-state', 'opencode', 'service.json');
const cfgFile = path.join(root, 'xdg-config', 'opencode', 'service.json');
const A = path.join(root, '测试 项目', 'proj-a');
const sessionProbe = JSON.parse(fs.readFileSync(path.join(__dirname, '..', 'logs', 'session_probe.json'), 'utf8'));
const sessA = sessionProbe.created.find((x) => x.label === 'A').id;
const w5 = JSON.parse(fs.readFileSync(path.join(__dirname, '..', 'logs', 'w5_probe.json'), 'utf8'));
const sessC = w5.sessC;
const hash = (s) => crypto.createHash('sha256').update(String(s)).digest('hex').slice(0, 16);
const readReg = () => JSON.parse(fs.readFileSync(stateFile, 'utf8'));
const env = { ...process.env, XDG_CONFIG_HOME: path.join(root, 'xdg-config'), XDG_DATA_HOME: path.join(root, 'xdg-data'), XDG_STATE_HOME: path.join(root, 'xdg-state'), XDG_CACHE_HOME: path.join(root, 'xdg-cache'), TEMP: path.join(root, 'tmp'), TMP: path.join(root, 'tmp') };

function api(reg, method, reqPath, body, passwordOverride) {
  const pass = passwordOverride || reg.password;
  const auth = 'Basic ' + Buffer.from(`opencode:${pass}`, 'utf8').toString('base64');
  return new Promise((resolve) => {
    const payload = body === undefined ? undefined : JSON.stringify(body);
    const headers = { authorization: auth, accept: 'application/json' };
    if (payload !== undefined) { headers['content-type'] = 'application/json'; headers['content-length'] = Buffer.byteLength(payload); }
    const r = http.request({ host: new URL(reg.url).hostname, port: Number(new URL(reg.url).port), path: reqPath, method, headers, timeout: 10000 }, (res) => {
      let d = '';
      res.setEncoding('utf8');
      res.on('data', (c) => { d += c; });
      res.on('end', () => resolve({ status: res.statusCode, body: d.split(pass).join('<REDACTED>'), json: (() => { try { return d ? JSON.parse(d) : undefined; } catch { return undefined; } })() }));
    });
    r.on('error', (e) => resolve({ error: String(e) }));
    r.on('timeout', () => r.destroy());
    if (payload !== undefined) r.write(payload);
    r.end();
  });
}
const enc = encodeURIComponent;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const runCli = (args) => spawnSync('powershell.exe', ['-NoProfile', '-Command', 'opencode ' + args.join(' ')], { env, encoding: 'utf8', windowsHide: true, timeout: 30000 });

(async () => {
  const before = readReg();
  const beforeCfg = JSON.parse(fs.readFileSync(cfgFile, 'utf8'));
  const out = {
    sanitizedAt: new Date().toISOString(),
    before: { idPrefix: before.id.slice(0, 8), version: before.version, pid: before.pid, port: new URL(before.url).port, passwordHash: hash(before.password), cfgPasswordHash: hash(beforeCfg.password), cfgPort: beforeCfg.port },
    steps: [],
  };
  // Safety: confirm isolated CLI sees our port before touching service control.
  const getPort = runCli(['service', 'get', 'port']);
  out.steps.push({ step: 'service.get.port.before', status: getPort.status, stdout: (getPort.stdout || '').trim(), stderr: (getPort.stderr || '').trim() });
  const portMatch = (getPort.stdout || '').match(/\b(\d{4,5})\b/g);
  const reportedPort = portMatch ? portMatch[portMatch.length - 1] : '';
  if (reportedPort !== String(out.before.port)) {
    out.aborted = 'isolated port mismatch; refusing service control';
    fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
    console.log(JSON.stringify(out, null, 2));
    return;
  }

  // Create a pending form and a pending permission before restart.
  const form = await api(before, 'POST', `/api/session/${enc(sessA)}/form`, { title: 'WIN-PROBE-RESTART-FORM', fields: [{ key: 'k', type: 'string', title: 'K' }] });
  out.steps.push({ step: 'form.create.before-restart', status: form.status, body: form.body });
  const formID = form.json && form.json.data && form.json.data.id;
  const perm = await api(before, 'POST', `/api/session/${enc(sessC)}/permission`, { action: 'edit', resources: [path.join(A, 'probe-file.txt')], source: { type: 'tool', messageID: 'msg_restart', id: 'tool_restart' } });
  out.steps.push({ step: 'permission.create.before-restart', status: perm.status, body: perm.body });
  const permID = perm.json && perm.json.data && perm.json.data.id;
  const sess = await api(before, 'GET', `/api/session?directory=${enc(A)}`);
  out.steps.push({ step: 'session.list.before', status: sess.status, count: sess.json && sess.json.data && sess.json.data.length, body: sess.body.slice(0, 3000) });
  const msgsBefore = await api(before, 'GET', `/api/session/${enc(sessA)}/message?limit=20`);
  out.steps.push({ step: 'message.list.before', status: msgsBefore.status, count: msgsBefore.json && msgsBefore.json.data && msgsBefore.json.data.length, body: msgsBefore.body.slice(0, 4000) });

  // Stop only the isolated managed service.
  const stop = runCli(['service', 'stop']);
  out.steps.push({ step: 'service.stop', status: stop.status, stdout: (stop.stdout || '').trim(), stderr: (stop.stderr || '').trim() });
  await sleep(4000);
  const afterStop = { stateExists: fs.existsSync(stateFile), cfgExists: fs.existsSync(cfgFile), pids: {} };
  try { const r = readReg(); afterStop.state = { idPrefix: r.id.slice(0, 8), pid: r.pid, port: new URL(r.url).port, passwordHash: hash(r.password) }; } catch (e) { afterStop.stateError = String(e); }
  const psAfterStop = spawnSync('powershell.exe', ['-NoProfile', '-Command', `Get-Process -Id ${before.pid} -ErrorAction SilentlyContinue | Select-Object Id,ProcessName,StartTime | ConvertTo-Json`], { encoding: 'utf8' });
  out.steps.push({ step: 'after.stop', status: 'info', body: JSON.stringify({ afterStop, process: (psAfterStop.stdout || '').trim() }) });

  // Check whether the TUI survived / auto-restarted the service.
  let after = null;
  for (let i = 0; i < 20; i++) {
    if (fs.existsSync(stateFile)) {
      try {
        const r = readReg();
        const probe = await api(r, 'GET', '/api/info');
        if (probe.status === 200) { after = r; break; }
      } catch {}
    }
    await sleep(1000);
  }
  if (!after) {
    const start = runCli(['service', 'start']);
    out.steps.push({ step: 'service.start', status: start.status, stdout: (start.stdout || '').trim(), stderr: (start.stderr || '').trim() });
    for (let i = 0; i < 20; i++) {
      await sleep(1000);
      if (fs.existsSync(stateFile)) {
        try {
          const r = readReg();
          const probe = await api(r, 'GET', '/api/info');
          if (probe.status === 200) { after = r; break; }
        } catch {}
      }
    }
  } else {
    out.steps.push({ step: 'service.auto-restarted', status: 'yes', body: 'state file became live again after stop' });
  }

  if (!after) {
    out.steps.push({ step: 'after.restart', status: 'failed', body: 'service did not come back' });
    fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
    console.log(JSON.stringify({ aborted: 'service did not come back' }, null, 2));
    return;
  }

  const afterCfg = JSON.parse(fs.readFileSync(cfgFile, 'utf8'));
  out.after = { idPrefix: after.id.slice(0, 8), version: after.version, pid: after.pid, port: new URL(after.url).port, passwordHash: hash(after.password), cfgPasswordHash: hash(afterCfg.password), cfgPort: afterCfg.port };
  out.steps.push({ step: 'after.restart', status: 'ok', body: JSON.stringify(out.after) });
  const info = await api(after, 'GET', '/api/info');
  out.steps.push({ step: 'info.after', status: info.status, body: info.body });

  // Old credential, wrong credential, new credential.
  const oldAuth = await api(after, 'GET', '/api/info', undefined, before.password);
  out.steps.push({ step: 'old-password.after-restart', status: oldAuth.status, body: oldAuth.body.slice(0, 400) });
  const wrongAuth = await api(after, 'GET', '/api/info', undefined, 'wrong-' + 'x'.repeat(20));
  out.steps.push({ step: 'wrong-password.after-restart', status: wrongAuth.status, body: wrongAuth.body.slice(0, 400) });
  const newAuth = await api(after, 'GET', '/api/info');
  out.steps.push({ step: 'new-password.after-restart', status: newAuth.status, body: newAuth.body.slice(0, 400) });

  // Sessions/messages/pending survival.
  const sessAfter = await api(after, 'GET', `/api/session?directory=${enc(A)}`);
  out.steps.push({ step: 'session.list.after', status: sessAfter.status, count: sessAfter.json && sessAfter.json.data && sessAfter.json.data.length, body: sessAfter.body.slice(0, 3000) });
  const msgsAfter = await api(after, 'GET', `/api/session/${enc(sessA)}/message?limit=20`);
  out.steps.push({ step: 'message.list.after', status: msgsAfter.status, count: msgsAfter.json && msgsAfter.json.data && msgsAfter.json.data.length, body: msgsAfter.body.slice(0, 4000) });
  if (formID) {
    const f = await api(after, 'GET', `/api/session/${enc(sessA)}/form/${enc(formID)}`);
    out.steps.push({ step: 'form.after-restart', status: f.status, body: f.body });
  }
  const fl = await api(after, 'GET', `/api/session/${enc(sessA)}/form`);
  out.steps.push({ step: 'form.list.after-restart', status: fl.status, body: fl.body });
  if (permID) {
    const p = await api(after, 'GET', `/api/session/${enc(sessC)}/permission/${enc(permID)}`);
    out.steps.push({ step: 'permission.after-restart', status: p.status, body: p.body });
  }
  const pl = await api(after, 'GET', `/api/session/${enc(sessC)}/permission`);
  out.steps.push({ step: 'permission.list.after-restart', status: pl.status, body: pl.body });

  // Process/TUI identity.
  const ps = spawnSync('powershell.exe', ['-NoProfile', '-Command', `Get-CimInstance Win32_Process | Where-Object { $_.ProcessId -in @(${before.pid}, ${after.pid}, 9836, 13544) } | Select-Object ProcessId,ParentProcessId,Name,CreationDate,CommandLine | ConvertTo-Json -Depth 3`], { encoding: 'utf8' });
  out.steps.push({ step: 'processes.after', status: 'info', body: (ps.stdout || '').trim() });

  fs.writeFileSync(outFile, JSON.stringify(out, null, 2));
  console.log(JSON.stringify({ before: out.before, after: out.after }, null, 2));
  for (const s of out.steps) console.log(`${s.step} status=${s.status} count=${s.count === undefined ? '' : s.count} ${(s.body || '').replace(/\n/g, ' ').slice(0, 300)}`);
})();
