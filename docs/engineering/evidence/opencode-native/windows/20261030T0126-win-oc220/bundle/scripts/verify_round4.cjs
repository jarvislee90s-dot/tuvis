// Post-sanitisation verification: every JSON artefact must still parse, and no
// credential, user name or host name may remain anywhere in the evidence tree.
const fs = require('fs');
const path = require('path');
const os = require('os');
const runDir = process.argv[2];
const user = os.userInfo().username;
const host = os.hostname();
const TEXT_EXT = new Set(['.json', '.txt', '.md', '.cjs', '.ps1']);

const bad = [];
const leaks = { user: [], host: [], passwordShaped: [] };
let jsonFiles = 0;
function walk(dir) {
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, e.name);
    if (e.isDirectory()) { walk(full); continue; }
    const ext = path.extname(full).toLowerCase();
    if (!TEXT_EXT.has(ext)) continue;
    const s = fs.readFileSync(full, 'utf8');
    if (ext === '.json') {
      jsonFiles++;
      try { JSON.parse(s); } catch (err) { bad.push({ file: path.relative(runDir, full), error: String(err.message).slice(0, 90) }); }
    }
    if (path.basename(full) === 'sanitize_round4.json') continue;
    if (s.includes(user)) leaks.user.push(path.relative(runDir, full));
    if (s.includes(host)) leaks.host.push(path.relative(runDir, full));
    // any 40+ char base64url-ish blob next to the word password is a red flag
    const m = s.match(/"password"\s*:\s*"[A-Za-z0-9+/=_-]{20,}"/g);
    if (m) leaks.passwordShaped.push({ file: path.relative(runDir, full), hits: m.length });
  }
}
walk(runDir);
console.log(JSON.stringify({
  jsonFilesParsed: jsonFiles,
  jsonParseFailures: bad,
  residualUserReferences: leaks.user,
  residualHostReferences: leaks.host,
  residualPasswordFields: leaks.passwordShaped,
}, null, 2));
