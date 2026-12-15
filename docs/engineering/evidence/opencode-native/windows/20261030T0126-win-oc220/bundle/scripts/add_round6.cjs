// Round 6 (closeout experiments) + cross-references into results.json, then refresh the bundle.
const fs = require('fs');
const path = require('path');
const dir = process.argv[2];
const file = path.join(dir, 'results.json');
const j = JSON.parse(fs.readFileSync(file, 'utf8'));
const read = (p) => { try { return JSON.parse(fs.readFileSync(path.join(dir, p), 'utf8')); } catch (e) { return { missing: p, reason: String(e.code) }; } };
const multi = read('logs/ext19_multi_attach.json');
const shape = read('logs/ext20_reply_shape.json');

j.round6 = {
  completedAt: new Date().toISOString(),
  purpose: '证据收口轮：只做原材料不足的两项补证；零真实模型消耗；不重跑已证实实验',
  environment: {
    isolatedRoot: 'E:/LLMproject/oc-probe-r6-20261031T0356', port: 28936,
    autoupdateDisabled: true, isolationProvenBy: 'opencode debug paths (data/config/state/cache/tmp/db 全在测试根内；home 仍是真实用户目录)',
    versionVerified: '2.2.2 —— 2026-10-31 GET /api/info（用户服务 pid 2188，只读）与隔离实例 registration 一致',
    userServiceTouched: false, userAclOrUpdaterPolicyChanged: false, upgradeOrDowngrade: false,
  },
  multiFileAttachmentBudget: {
    evidence: 'logs/ext19_multi_attach.json', samples: '5 组（2x8MiB、10x2MiB、mixed over-limit、same file twice、50 small files）',
    cases: (multi.cases || []).map((c) => ({ case: c.name, files: c.fileCount, rawTotalBytes: c.totalRawBytes, status: c.status, promptResponseBytes: c.responseBytes, messageCreated: c.messageCreated, error: c.error ? String(c.error).slice(0, 90) : null })),
    readBackPageBytes: multi.readBack ? { messages: multi.readBack.messageCount, pageBytes: multi.readBack.responseBytes } : null,
    findings: [
      'per-file limit 20,971,520 B; 10 x 2 MiB (20 MiB total) and 2 x 8 MiB both accepted -> NO per-request aggregate ceiling',
      'one over-limit file in a mixed request -> whole request 400 and NO message created (no partial effect)',
      'the same file attached twice is NOT de-duplicated (two copies of base64 stored)',
      '50 attachments accepted (no count ceiling observed)',
      'a page read after a 16 MiB attachment costs ~22.4 MB',
    ],
  },
  replyShapeDualForm: {
    evidence: 'logs/ext20_reply_shape.json', samples: '3 条读路径（POST 响应 / GET 列表 / GET 单条）+ 1 个空白正文用例',
    cases: shape.cases || null,
    finding: 'POST prompt response uses payload{text,files}; GET message list and GET message/{id} return TOP-LEVEL {text,files} with NO payload. A projection reading only payload.files reports 0 attachments while transferring 1.4 MB.',
    designImpact: '设计 §4 M2 的“兼容顶层 text 与 payload.text”必须扩展到 files/agents 与整条消息对象',
  },
  closeoutDeliverables: {
    report: 'windows-closeout-20261031.md（结论索引 + 三态清单 + 版本/平台归因 + 就地修正对照）',
    bundle: 'bundle/ + bundle/00-MANIFEST.json（10 条目 + 33 脚本，含 sha256 与脱敏证明）',
    inPlaceSupersessionNotes: 'probes/annotate_stale.cjs 在主报告 19 处旧表述后追加【已被第 N 轮取代】标注，原始记录不删',
  },
  retractedRecommendations: [
    '收回“Windows 产品应显式收紧 service.json DACL”的措辞：只保留事实（默认继承允许其他 SID 读取），是否收紧由用户裁决（联合审阅 §3-8）。',
    '收回“共同契约必须把打断改成会话级停止”的措辞：只登记“interrupt 无回合标识、迟到打断会杀新回合”的事实；M5 维持首批不开放，语义变更由用户决定（联合审阅 §3-6）。',
  ],
  cleanup: { round6RootRemoved: true, testPortReleased: true, userPidStillListening: '28894 -> 2188', probeRootsRemaining: 'NONE', records: ['cleanup/cleanup6_process.json', 'cleanup/cleanup5.json'] },
};
j.scope += '（2026-10-31 收口：整理五轮 + 就地修正 + 导出最小脱敏证据包 + 两项补充实验；不评价任何兔维斯代码。）';
j.revisedAt = new Date().toISOString();
fs.writeFileSync(file, JSON.stringify(j, null, 2) + '\n');
console.log('round6 added; keys=' + Object.keys(j).length);
