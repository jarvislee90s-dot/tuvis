const fs = require('fs');
const path = require('path');
const root = process.argv[2];
const stateFile = path.join(root, 'xdg-state', 'opencode', 'service.json');
const configFile = path.join(root, 'xdg-config', 'opencode', 'service.json');
const r = { checkedAt: new Date().toISOString() };
try {
  const j = JSON.parse(fs.readFileSync(stateFile, 'utf8'));
  r.state = { url: j.url, pid: j.pid, version: j.version, idPrefix: String(j.id).slice(0, 10), passwordLength: (j.password || '').length, keys: Object.keys(j) };
} catch (e) { r.stateError = String(e.code || e.message); }
try {
  const j = JSON.parse(fs.readFileSync(configFile, 'utf8'));
  r.config = { port: j.port, passwordLength: (j.password || '').length, keys: Object.keys(j) };
} catch (e) { r.configError = String(e.code || e.message); }
console.log(JSON.stringify(r, null, 2));
