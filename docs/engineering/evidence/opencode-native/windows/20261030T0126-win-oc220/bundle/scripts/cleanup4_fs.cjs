// Round-4 teardown: verify the user's own service is still up, then remove this round's
// test roots. Never touches the user's config, data or state directories.
const fs = require('fs');
const path = require('path');
const { execSync } = require('child_process');

const outFile = process.argv[2];
const roots = process.argv.slice(3);
const rec = { ranAt: new Date().toISOString(), roots: [], userState: {} };

function rmrf(dir) {
  const errors = [];
  const rm = (d) => {
    let ents;
    try { ents = fs.readdirSync(d, { withFileTypes: true }); } catch (e) { errors.push({ dir: d, code: e.code }); return; }
    for (const e of ents) {
      const full = path.join(d, e.name);
      try {
        if (e.isDirectory()) rm(full);
        else fs.unlinkSync(full);
      } catch (err) { errors.push({ path: full, code: err.code }); }
    }
    try { fs.rmdirSync(d); } catch (err) { errors.push({ dir: d, code: err.code }); }
  };
  rm(dir);
  return errors;
}

for (const root of roots) {
  const entry = { root, existed: fs.existsSync(root) };
  if (entry.existed) {
    const stateFile = path.join(root, 'xdg-state', 'opencode', 'service.json');
    if (fs.existsSync(stateFile)) {
      try { const j = JSON.parse(fs.readFileSync(stateFile, 'utf8')); entry.hadRegistration = { url: j.url, pid: j.pid, version: j.version, passwordLength: (j.password || '').length }; } catch (e) { entry.registrationReadError = e.code; }
    }
    entry.errors = rmrf(root);
    entry.removed = !fs.existsSync(root);
    if (!entry.removed) entry.remaining = fs.readdirSync(root);
  }
  rec.roots.push(entry);
}

// the user's own registration must be untouched and their service still listening
const userState = path.join(process.env.USERPROFILE || '', '.local', 'state', 'opencode', 'service.json');
try {
  const j = JSON.parse(fs.readFileSync(userState, 'utf8'));
  rec.userState = { url: j.url, pid: j.pid, version: j.version, passwordLength: (j.password || '').length, mtime: fs.statSync(userState).mtime.toISOString() };
} catch (e) { rec.userStateError = String(e.code || e.message); }
try {
  const out = execSync('powershell.exe -NoProfile -Command "Get-NetTCPConnection -State Listen | Where-Object LocalPort -eq 28894 | Select-Object -First 1 LocalPort,OwningProcess | Format-List | Out-String"', { encoding: 'utf8' });
  rec.userPort = out.replace(/\s+/g, ' ').trim();
} catch (e) { rec.userPortError = String(e.message).slice(0, 120); }
try {
  const out = execSync('powershell.exe -NoProfile -Command "Get-Process opencode -ErrorAction SilentlyContinue | Select-Object Id,StartTime | Format-List | Out-String"', { encoding: 'utf8' });
  rec.userProcesses = out.replace(/\s+/g, ' ').trim().slice(0, 400);
} catch (e) { rec.userProcessesError = String(e.message).slice(0, 120); }

fs.writeFileSync(outFile, JSON.stringify(rec, null, 2));
console.log(JSON.stringify(rec, null, 1));
