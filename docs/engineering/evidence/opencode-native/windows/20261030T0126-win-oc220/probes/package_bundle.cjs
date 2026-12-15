// Final packaging step: ship the closeout report alongside the data, with the same ID
// prefixing applied to the copy, then zip the bundle into the user's Downloads folder.
const fs = require('fs');
const path = require('path');
const crypto = require('crypto');
const { execSync } = require('child_process');

const B = 'bundle';
const sha = (b) => crypto.createHash('sha256').update(b).digest('hex');

const src = 'windows-closeout-20261031.md';
let text = fs.readFileSync(src, 'utf8');
const before = text;
text = text.replace(/\b(ses|msg|per|frm|psv|evt|proj)_([A-Za-z0-9]{6})[A-Za-z0-9]+/g, (m, k, p) => k + '_' + p + '…');
text = text.replace(/eyJ[A-Za-z0-9+/=]{16,}/g, '<cursor-token-redacted>');
text = text.replace(/"passwordHash(Closeout)?"\s*:\s*"[0-9a-f]{8,}"/gi, '"$1": "<redacted>"');
fs.writeFileSync(path.join(B, src), text);
console.log('report copy sanitised: ids collapsed=' + ((before.match(/\b(ses|msg|per|frm|psv)_[A-Za-z0-9]{10,}/g) || []).length) + ' remainingFullIds=' + (text.match(/\b(ses|msg|per|frm|psv)_[A-Za-z0-9]{12,}/g) || []).length);

const mp = path.join(B, '00-MANIFEST.json');
const m = JSON.parse(fs.readFileSync(mp, 'utf8'));
const buf = fs.readFileSync(path.join(B, src));
if (!m.files.some((f) => f.file === src)) {
  m.files.push({
    file: src, bytes: buf.length, sha256: sha(buf), jsonParseable: null, missing: false,
    purpose: '收口报告（§2 结论索引含版本/样本/证据；§4 三态清单；§5 版本与平台归因；§9 交回 Mac 的执行清单）',
  });
}
m.contentsNote = '包内 11 项：9 个数据/schema 文件 + 2 份 OpenAPI 原文 + 脚本目录 + 收口报告；ID 均为前缀形式，可直接跨文件对照但不可还原';
m.receiverChecks = [
  'python -m json.tool 对每个 .json 均通过（已在本机 Python 3.14.6 验证）',
  'sha256 对整个文件字节计算，与 files[].sha256 一致（已自检）',
  '敏感键扫描请针对值而非键名：02/03 为 OpenAPI 原文，其中的 token/secret/client_secret 命中项均为路径名或 schema 定义，见 expectedSensitiveKeyNames',
];
fs.writeFileSync(mp, JSON.stringify(m, null, 2) + '\n');

const zip = 'C:\\Users\\bunny\\Downloads\\opencode-windows-bundle-20261031.zip';
execSync(`powershell.exe -NoProfile -Command "Compress-Archive -Path '${B}\\*' -DestinationPath '${zip}' -Force"`, { stdio: 'inherit' });
const z = fs.readFileSync(zip);
console.log(JSON.stringify({ zip, bytes: z.length, sha256: sha(z), entries: m.files.length, scripts: m.scripts.count }, null, 1));
