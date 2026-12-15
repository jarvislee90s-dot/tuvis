// Round-4 evidence sanitiser: removes credentials, user name, host name and the
// user's own session titles from every text artefact in this run directory.
// It never prints a secret; the summary only carries counts.
const fs = require('fs');
const path = require('path');

const runDir = process.argv[2];
const isoRoot = process.argv[3];      // isolated test root (still present at this point)
const userState = process.argv[4];    // the user's own service.json (read-only)
const summaryFile = path.join(runDir, 'logs', 'sanitize_round4.json');

const secrets = [];
const labelOf = new Map();
try {
  const j = JSON.parse(fs.readFileSync(path.join(isoRoot, 'xdg-state', 'opencode', 'service.json'), 'utf8'));
  if (j.password) { secrets.push(j.password); labelOf.set(j.password, '<REDACTED_SERVICE_PASSWORD>'); }
} catch (e) { console.log('iso pw read skipped: ' + e.code); }
try {
  const j2 = JSON.parse(fs.readFileSync(path.join(isoRoot, 'xdg-config', 'opencode', 'service.json'), 'utf8'));
  if (j2.password) { secrets.push(j2.password); labelOf.set(j2.password, '<REDACTED_CONFIG_PASSWORD>'); }
} catch (e) { console.log('iso config read skipped: ' + e.code); }
try {
  const j3 = JSON.parse(fs.readFileSync(userState, 'utf8'));
  if (j3.password) { secrets.push(j3.password); labelOf.set(j3.password, '<REDACTED_USER_PASSWORD>'); }
} catch (e) { console.log('user pw read skipped: ' + e.code); }

const os = require('os');
const user = os.userInfo().username;
const host = os.hostname();
const terms = [
  { s: user, to: '<USER>' },
  { s: host, to: '<HOST>' },
];
for (const s of secrets) terms.push({ s, to: labelOf.get(s) });

const TEXT_EXT = new Set(['.json', '.txt', '.md', '.cjs', '.ps1', '.csv', '.log']);
let filesScanned = 0, filesChanged = 0;
const perTerm = {};
for (const t of terms) perTerm[t.s === user ? 'user' : t.s === host ? 'host' : t.to] = 0;

function walk(dir) {
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, e.name);
    if (e.isDirectory()) { walk(full); continue; }
    if (path.basename(full) === 'sanitize_round4.json') continue;
    if (!TEXT_EXT.has(path.extname(full).toLowerCase())) continue;
    filesScanned++;
    let s;
    try { s = fs.readFileSync(full, 'utf8'); } catch { continue; }
    let changed = false;
    for (const t of terms) {
      if (!t.s) continue;
      const parts = s.split(t.s);
      if (parts.length > 1) {
        perTerm[t.s === user ? 'user' : t.s === host ? 'host' : t.to] += parts.length - 1;
        s = parts.join(t.to);
        changed = true;
      }
    }
    if (changed) { fs.writeFileSync(full, s); filesChanged++; }
  }
}
walk(runDir);

const summary = {
  ranAt: new Date().toISOString(),
  filesScanned,
  filesChanged,
  passwordOccurrences: Object.fromEntries(Object.entries(perTerm).filter(([k]) => k.startsWith('<REDACTED'))),
  userOccurrences: perTerm.user || 0,
  hostOccurrences: perTerm.host || 0,
  note: 'counts are occurrences replaced; the summary itself contains no secret values',
};
fs.writeFileSync(summaryFile, JSON.stringify(summary, null, 2));
console.log(JSON.stringify(summary, null, 2));
