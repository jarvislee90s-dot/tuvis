// Normalises evidence artefacts to UTF-8. PowerShell's Tee-Object writes UTF-16LE with BOM,
// which is unreadable to the JSON tooling the main agent will use; content is unchanged.
const fs = require('fs');
const path = require('path');
const runDir = process.argv[2];
const changed = [];

function decode(buf) {
  if (buf[0] === 0xff && buf[1] === 0xfe) return { text: stripBom(buf.toString('utf16le')), enc: 'utf-16le' };
  if (buf[0] === 0xef && buf[1] === 0xbb && buf[2] === 0xbf) return { text: stripBom(buf.toString('utf8').slice(3)), enc: 'utf-8-bom' };
  return { text: stripBom(buf.toString('utf8')), enc: 'utf-8' };
}
function stripBom(s) { return s.charCodeAt(0) === 0xfeff ? s.slice(1) : s; }

function walk(dir) {
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, e.name);
    if (e.isDirectory()) { walk(full); continue; }
    const ext = path.extname(full).toLowerCase();
    if (ext !== '.json' && ext !== '.txt') continue;
    const buf = fs.readFileSync(full);
    const d = decode(buf);
    if (d.enc === 'utf-8') continue;
    fs.writeFileSync(full, Buffer.from(d.text.replace(/\r\n/g, '\n'), 'utf8'));
    changed.push({ file: path.relative(runDir, full), from: d.enc, bytesBefore: buf.length, bytesAfter: Buffer.byteLength(d.text) });
  }
}

walk(runDir);
console.log(JSON.stringify({ converted: changed.length, files: changed }, null, 1));
