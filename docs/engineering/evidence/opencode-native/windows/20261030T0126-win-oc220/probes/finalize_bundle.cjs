// Pre-handoff finalisation of bundle/:
//  1) collapse native IDs to prefix form, drop raw cursor tokens and password-hash values
//  2) rewrite 00-MANIFEST.json with sha256 + contract stats + sanitisation proof + missing flags
// Source logs in the run directory are never modified; only the bundle copies.
const fs = require('fs');
const path = require('path');
const crypto = require('crypto');
const B = 'bundle';
const sha = (b) => crypto.createHash('sha256').update(b).digest('hex');
const counts = { idsCollapsed: 0, tokensRedacted: 0, passwordValuesRedacted: 0, base64Redacted: 0, headerValuesRedacted: 0 };
const OPENAPI = ['02-openapi-2.2.0.json', '03-openapi-2.2.2.json'];

function sanitizeText(s) {
  s = s.replace(/\b(ses|msg|per|frm|psv|evt|proj)_([A-Za-z0-9]{6})[A-Za-z0-9]+/g, (m, k, p) => { counts.idsCollapsed++; return k + '_' + p + '…'; });
  s = s.replace(/"eyJ[A-Za-z0-9+/=]{16,}"/g, () => { counts.tokensRedacted++; return '"<cursor-token-redacted>"'; });
  s = s.replace(/eyJ[A-Za-z0-9+/=]{16,}/g, () => { counts.tokensRedacted++; return '<cursor-token-redacted>'; });
  // the WWW-Authenticate realm is publicly obtainable unauthenticated, but it is still a header value:
  // neutralise it while keeping the 401 shape that the auth matrix documents
  const realmForms = ['realm=\\"Secure Area\\"', 'realm="Secure Area"'];
  for (const form of realmForms) {
    const parts = s.split(form);
    if (parts.length > 1) { counts.headerValuesRedacted += parts.length - 1; s = parts.join('realm=<redacted>'); }
  }
  return s;
}
function sanitizePasswords(obj) {
  if (Array.isArray(obj)) { obj.forEach(sanitizePasswords); return obj; }
  if (obj && typeof obj === 'object') {
    for (const k of Object.keys(obj)) {
      const v = obj[k];
      if (/password/i.test(k) && typeof v === 'string') {
        // redact only secret-shaped values (pure hex, or long with no spaces); keep descriptive
        // statuses such as "200 (old credential still valid)" and 401 notes
        const secretShaped = /^[0-9a-f]{8,}$/i.test(v) || (v.length >= 16 && !/\s/.test(v) && /^[A-Za-z0-9+/=_.-]+$/.test(v));
        if (secretShaped) { obj[k] = '<redacted-sha256-prefix-not-shipped>'; counts.passwordValuesRedacted++; }
      } else if (v && typeof v === 'object') sanitizePasswords(v);
    }
  }
  return obj;
}

for (const e of fs.readdirSync(B, { withFileTypes: true })) {
  if (!e.isFile() || !e.name.endsWith('.json')) continue;
  if (e.name === '00-MANIFEST.json' || OPENAPI.includes(e.name)) continue; // OpenAPI shipped verbatim
  const full = path.join(B, e.name);
  let obj = sanitizePasswords(JSON.parse(fs.readFileSync(full, 'utf8')));
  let txt = sanitizeText(JSON.stringify(obj, null, 2));
  txt = txt.replace(/(ses|msg|per|frm|psv)_[A-Za-z0-9]{10,}/g, (m) => { counts.idsCollapsed++; return m.slice(0, m.indexOf('_') + 7) + '…'; });
  const extra = (txt.match(/ey[A-Za-z0-9+/]{20,}/g) || []).length;
  counts.base64Redacted += extra;
  txt = txt.replace(/ey[A-Za-z0-9+/]{20,}/g, '<base64-redacted>');
  fs.writeFileSync(full, txt);
}

function stats(f) {
  const o = JSON.parse(fs.readFileSync(path.join(B, f), 'utf8'));
  return {
    pathCount: Object.keys(o.paths).length,
    schemaCount: Object.keys(o.components.schemas).length,
    operations: Object.values(o.paths).reduce((a, p) => a + Object.keys(p).length, 0),
    openapi: o.openapi, title: o.info.title, infoVersion: o.info.version,
  };
}
const s220 = stats(OPENAPI[0]), s222 = stats(OPENAPI[1]);

const PURPOSE = {
  '01-results.json': '五轮 + 第六轮结构化事实（closeout §2 索引引用的同一份）',
  '02-openapi-2.2.0.json': '实际 OpenAPI 原文 2.2.0（第一轮，带认证取回）',
  '03-openapi-2.2.2.json': '实际 OpenAPI 原文 2.2.2（固定版本）',
  '04-schema-subset.json': '首批 24 操作 / 65 schema 子集 + 2.2.2 相对 2.0.22 新增 schema 原文',
  '05-pagination.json': '消息分页：请求 / 响应 / token 解码 / 终止条件 / 边界与陷阱',
  '06-attachments.json': '附件：URI 形态、原生回包形状、体积与上限口径、MIME 嗅探',
  '07-restart.json': '重启前后身份、凭据是否变化、pending/saved 是否保留（5 样本）',
  '08-form-permission.json': 'form/permission 的 sessionID、location、终态、错误码语义、并发结果',
  '09-other-facts.json': '隔离、认证、事件流、队列、shell action、路径语义、运行控制观测',
  '10-scripts-README.md': '复现脚本清单与纪律（脚本在 scripts/）',
};
const files = [];
for (const n of Object.keys(PURPOSE).sort()) {
  const full = path.join(B, n);
  if (!fs.existsSync(full)) { files.push({ file: n, purpose: PURPOSE[n], missing: true, reason: '未生成，原因见 closeout §4-C；本请求不为此新跑实验' }); continue; }
  const buf = fs.readFileSync(full);
  let parses = true, why = null;
  if (n.endsWith('.json')) { try { JSON.parse(buf.toString('utf8')); } catch (err) { parses = false; why = String(err.message).slice(0, 90); } }
  files.push({ file: n, bytes: buf.length, sha256: sha(buf), purpose: PURPOSE[n], missing: false, jsonParseable: parses, parseError: why });
}
const scriptFiles = fs.readdirSync(path.join(B, 'scripts'));

const manifest = {
  generatedAt: new Date().toISOString(),
  handoff: 'Windows 协议证据 → Mac 侧离线回放与归因（不重跑真实回合、不修改用户环境）',
  task: 'OpenCode Windows 原生接口证据收口（2026-10-31）',
  runId: '20261030T0126-win-oc220',
  closeoutReport: 'windows-closeout-20261031.md（本包为其 §7 交付物；未完成项见其 §9）',
  probedVersions: ['2.2.0 (round 1)', '2.2.2 (rounds 2-6)'],
  liveVersionVerifiedAt: {
    when: '2026-10-31T04:07Z', source: 'GET /api/info on the user service（只读）', version: '2.2.2',
    discipline: '未停止/未重启用户服务；未改 ACL 或更新策略；未升级降级工具；探针环境 OPENCODE_DISABLE_AUTOUPDATE=1',
  },
  isolationOfProbeEnv: {
    autoupdateDisabled: true,
    method: 'XDG_CONFIG/DATA/STATE/CACHE + TEMP/TMP 指向测试根；opencode debug paths 逐项核对（home 仍为真实用户目录）',
    ports: '测试实例 28933 / 28935 / 28936，与用户 28894 分离',
  },
  contractStats: {
    openapi_2_2_0: s220, openapi_2_2_2: s222,
    formFieldTypes: ['string', 'number', 'integer', 'boolean', 'multiselect', 'external'],
    attachmentLimitBytes: 20971520, attachmentLimitScope: 'per file（无请求级总量上限）',
    messagePageLimit: 200,
  },
  files,
  scripts: { count: scriptFiles.length, dir: 'scripts/', listing: scriptFiles },
  sanitization: {
    applied: counts,
    rules: [
      '原生 ID（ses_/msg_/per_/frm_/psv_/evt_）只保留前缀 + 省略号：可跨文件对照，不可还原',
      '游标 base64 token 与任何长 base64 段替换为占位符（结构见 05-pagination.json 的 decodedExample）',
      '密码的 sha256 前缀值删除，只保留比较结论（passwordHashUnchanged / oldCredentialStillWorks 等布尔与状态码）',
      '不包含 service.json 原文、Authorization/Cookie 头、密码值、用户真实会话标题或目录、附件 base64 内容',
    ],
    neverIncluded: ['password 值', 'service.json 原文', '用户真实会话内容（ext7_preflight 已脱敏且未入包）'],
    scannerAdvice: '扫描请针对“值”而非“键名”：passwordLength=43、状态码与 schema 定义均为允许项',
  },
  expectedSensitiveKeyNames: {
    reason: '02/03 是 OpenAPI 原文（本请求要求必须包含）。其中命中 password/authorization/token/secret/client_secret 的项全部是路径名或 schema 字段名定义，不含任何凭据值。',
    files: OPENAPI,
    examples: [
      '/api/experimental/client-mcp/token（路径名）',
      '/api/pty/{ptyID}/connect-token（路径名）',
      'components.schemas.Mcp.OAuthConfigEncoded.properties.client_secret（类型定义 string，无值）',
      'components.schemas.TokenUsage.Info（token 用量计数字段）',
    ],
    suggestedCheck: '对 02/03 排除键名匹配，只断言不存在等于真实凭据的值',
  },
  knownFalsePositives: {
    why: 'scripts/ 目录里保留少量合成字面量，它们是 404/存在性负例测试的输入，删掉就无法复现；数据文件（01/05/06/07/08/09）中不存在任何真实 ID 原文',
    syntheticIdsInScripts: ['ses_nonexistent000000000000', 'msg_00000000000000000000000000', 'msg_0000000000000000000000unknown', 'per_000000000000zzzzzzzzzzzz'],
    whereUsed: 'ext2b/ext3/ext5 的未知会话/未知消息/未知审批请求负例',
    realmText: 'scripts 与报告正文里的 WWW-Authenticate realm 文本是公开可获得质询串（未认证即可拿到），不含凭据；数据文件中的响应值已按规则替换为 realm=<redacted>',
  },
  verification: {
    howToJson: 'python -m json.tool <file> > NUL；files[].jsonParseable 为本包自检结果',
    sha256Algorithm: 'sha256(整个文件字节)，对应 files[].sha256',
  },
  whatMacShouldDo: [
    '校验 files[] 齐全、sha256 一致、jsonParseable 全为 true',
    '比对 contractStats 与 closeout 声明（路径数 / 6 种字段类型 / 20 MiB 与 200 条上限）',
    '按 closeout §9.1 的 A1-A5 做当前解析器与契约的离线回放',
    '按 §9.2 的 B1-B4 在 Mac 当前版本复跑，定性版本差异与平台差异',
    '输出“Windows 协议材料已核 / 需平台修复项 / 仍未证项”，不写 Windows 产品 PASS',
  ],
};
fs.writeFileSync(path.join(B, '00-MANIFEST.json'), JSON.stringify(manifest, null, 2) + '\n');
console.log(JSON.stringify({ counts, entries: files.length, scripts: scriptFiles.length, openapi222: s222.pathCount + ' paths / ' + s222.schemaCount + ' schemas', openapi220: s220.pathCount + ' paths / ' + s220.schemaCount + ' schemas' }, null, 1));
