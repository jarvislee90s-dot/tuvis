// Repairs the one-character loss caused by the encoding pass (it sliced the decoded string
// instead of the byte BOM, eating the first JSON bracket). Only a missing leading bracket is
// restored, and only when the result parses.
const fs = require('fs');
const path = require('path');
const runDir = process.argv[2];

const fixed = [];
const unfixable = [];
function walk(dir) {
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, e.name);
    if (e.isDirectory()) { walk(full); continue; }
    if (path.extname(full).toLowerCase() !== '.json') continue;
    const s = fs.readFileSync(full, 'utf8');
    try { JSON.parse(s); continue; } catch { }
    let done = false;
    for (const prefix of ['{', '[']) {
      try { JSON.parse(prefix + s); fs.writeFileSync(full, prefix + s); fixed.push({ file: path.relative(runDir, full), prepended: prefix }); done = true; break; } catch { }
    }
    if (!done) unfixable.push({ file: path.relative(runDir, full), head: s.slice(0, 40).replace(/\s+/g, ' ') });
  }
}
walk(runDir);

// .txt artefacts written by PowerShell could lose their first character the same way
const txtHeads = [];
function walkTxt(dir) {
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, e.name);
    if (e.isDirectory()) { walkTxt(full); continue; }
    if (path.extname(full).toLowerCase() !== '.txt') continue;
    const s = fs.readFileSync(full, 'utf8');
    const first = s.replace(/^[\s]+/, '').slice(0, 1);
    txtHeads.push({ file: path.relative(runDir, full), firstChar: first, looksLikeJson: first === '{' || first === '[' });
  }
}
walkTxt(runDir);
const suspiciousTxt = txtHeads.filter((t) => t.firstChar === '"');
console.log(JSON.stringify({ fixed, unfixable, suspiciousTxtHeads: suspiciousTxt, totalTxt: txtHeads.length }, null, 1));
