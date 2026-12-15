// Independent receiver-side check of the DELIVERED zip contents: presence, sha256,
// JSON parseability, and a leak scan for credentials / raw ids / header values.
const fs = require('fs');
const path = require('path');
const crypto = require('crypto');
const sha = (b) => crypto.createHash('sha256').update(b).digest('hex');
const dir = process.argv[2];
const m = JSON.parse(fs.readFileSync(path.join(dir, '00-MANIFEST.json'), 'utf8'));

const problems = [];
for (const f of m.files) {
  const full = path.join(dir, f.file);
  if (!fs.existsSync(full)) { problems.push('MISSING ' + f.file); continue; }
  const buf = fs.readFileSync(full);
  if (f.sha256 && sha(buf) !== f.sha256) problems.push('SHA MISMATCH ' + f.file);
  if (f.file.endsWith('.json')) { try { JSON.parse(buf.toString('utf8')); } catch (e) { problems.push('UNPARSEABLE ' + f.file + ' :: ' + e.message.slice(0, 60)); } }
}
const leakFiles = {};
function scan(d) {
  for (const e of fs.readdirSync(d, { withFileTypes: true })) {
    const full = path.join(d, e.name);
    if (e.isDirectory()) { scan(full); continue; }
    if (!/\.(json|md|cjs|ps1)$/.test(e.name)) continue;
    const s = fs.readFileSync(full, 'utf8');
    const rel = path.relative(dir, full);
    const find = (re) => (s.match(re) || []).length;
    const found = {
      fullNativeIds: find(/(ses|msg|per|frm|psv|evt)_[A-Za-z0-9]{12,}/g),
      base64Tokens: find(/eyJ[A-Za-z0-9+/=]{20,}/g),
      passwordHashValues: find(/"passwordHash[^"]*"\s*:\s*"[0-9a-f]{8,}"/gi),
      basicCredential: find(/Basic [A-Za-z0-9+/=]{16,}/g),
      realmValue: find(/Secure Area/g),
      rawPassword43: find(/"password"\s*:\s*"[A-Za-z0-9+/=]{20,}"/gi),
      serviceJsonText: find(/xdg-state[\\/]opencode[\\/]service\.json"\s*:\s*\{/gi),
    };
    if (Object.values(found).some((v) => v > 0)) leakFiles[rel] = found;
  }
}
scan(dir);
console.log(JSON.stringify({
  checkedDir: dir,
  manifestEntries: m.files.length,
  missingFlagged: m.files.filter((f) => f.missing).length,
  scripts: fs.readdirSync(path.join(dir, 'scripts')).length,
  problems: problems.length ? problems : 'NONE',
  leaksFound: Object.keys(leakFiles).length ? leakFiles : 'NONE',
  sanitization: m.sanitization.applied,
}, null, 1));
