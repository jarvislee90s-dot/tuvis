// Appends an explicit supersession note after each stale "未测 / n=1" statement in the
// five-round report, without deleting the original wording (probe records are never rewritten).
const fs = require('fs');
const p = 'windows-report.md';
let s = fs.readFileSync(p, 'utf8');
const jobs = [
  ['真实回合类结论本轮只取 **n=1**，已在 §8.3/§9-C 标注为“形态已证、稳定性未证”。',
   ' **【已被第五轮取代：打断/`resume`/queue 跨打断已补到 n=3，另有 n=3 的迟到打断；统一索引见 `windows-closeout-20261031.md` §2.4 Q6–Q9。】**'],
  ['（未验证 Last-Event-ID 语义，标未测）',
   ' **【已验证（第五轮）：`Last-Event-ID` 不重放，但 `durable.seq` 跨连接连续，可用于缺口检测 —— `logs/ext10_events.json`。】**'],
  ['**Windows 2.2.2 未测这组规则**',
   ' **【已测并扩展：第四轮 62 例覆盖 6 种字段类型与全部约束，逐项匹配 —— `logs/ext1_forms.json`、`logs/ext1b_forms.json`。】**'],
  ['**Windows 的 prompt `files[].uri` 未测**',
   ' **【已测：URI 形态、`data:` 通道、每文件 20,971,520 B 上限、目录与 ACL 场景 —— `logs/ext4_attach_events.json`、`logs/ext14_attach_limits.json`、`logs/ext19_multi_attach.json`。】**'],
  ['**Windows 未测调用方自带 id 与三处同值**',
   ' **【已测：三处同值成立，且同 id 重放幂等（不覆盖、不报错）—— `logs/p0_full.json`、`logs/ext4_attach_events.json`。】**'],
  ['**未测重连/不重放/断流补齐**',
   ' **【已测：不重放 + 标量 cursor 可补齐（20/20、260/260）+ 并发写入不丢 —— `logs/ext10_events.json`、`logs/ext8c_scalar_cursor.json`、`logs/ext8d_big_history.json`。】**'],
  ['Windows 本轮未测 interrupt/agent 切换',
   ' **【已测：interrupt 与 agent 切换均已在第四/五轮完成（n=3）—— `logs/ext15_real_samples.json`、`logs/ext7_real_turn.json`。】**'],
  ['仍只覆盖 string；number/boolean/multiselect/external、format/minLength 未测。',
   ' **【已被第四轮取代：6 种字段类型与 format/minLength/maxLength/pattern/minItems/maxItems/custom/default 全部实测 —— `logs/ext1_forms.json`；收口索引见 `windows-closeout-20261031.md` §2.5 P8/P9。】**'],
  ['**真实回合类结论样本数 n=1**（成本高，已如实标注，不作为验收通过依据）。',
   ' **【第四轮为 n=1；第五轮已把同类结论补到 n=3 并新增迟到打断 n=3，见 §5.9.6/§5.9.8。】**'],
  ['过滤效果未证明（观察窗内只有 `server.connected`）→ 不要依赖服务端过滤',
   ' **【已被第五轮取代：单值 `types=` 真实生效，重复传参 400 —— `logs/ext11_gaps.json`。】**'],
  ['作用域是否收窄**未证** | 需专门对照测试',
   '作用域是否收窄 | **【第五轮已证：不收窄，会收到其它目录事件 —— `logs/ext11_gaps.json`】**'],
  ['#### 5.8.7 M5 运行控制与 M9 模式（真实回合，样本 n=1）',
   '#### 5.8.7 M5 运行控制与 M9 模式（真实回合，第四轮 n=1 → **第五轮已补 n=3，见 §5.9.6/§5.9.8**）'],
  ['- **真实工具触发未验证**',
   '- **真实工具触发未验证**（第四轮记录）'],
  ['④ 4 MiB/12 MiB 文本均 200 全量内联，**未见上限**',
   '④ 4 MiB/12 MiB 文本均 200 全量内联（**上限已在第五/六轮定位：每文件 20,971,520 B，无请求级总量上限**）'],
  ['真实上限（>12 MiB）、Windows 读权限被拒场景、兔维斯 `session_attachment` 落盘 ↔ 两通道端到端衔接',
   '上限与 ACL 已证（20,971,520 B/文件；ACL 拒绝与文件不存在同错）；**仅剩**兔维斯 `session_attachment` 落盘 ↔ 两通道端到端衔接（产品侧，未做）'],
  ['重启后规则是否保留（未与 always 组合取样）',
   '已证跨重启保留（第五轮受控对照，`logs/ext13_persistence.json`）'],
  ['`--server` 未测；`--standalone` 无凭据 |', '`--server` 未测（→ 第四轮已测）；`--standalone` 无凭据 |'],
  ['`--server` 仍未测 |', '`--server` 已于第四轮测毕（不 fork、不改登记） |'],
  ['1. **真实回合竞态只有 n=1**：打断竞态、`resume` 续跑、queue 跨打断都只有单次样本；按纪律不能当作验收通过，需 ≥3 次取样。',
   '1. ~~真实回合竞态只有 n=1~~ → **第五轮已补到 n=3（三轮一致），并新增迟到打断 n=3**；仍不构成产品验收。'],
];
let ok = 0; const miss = [];
for (const [anchor, note] of jobs) {
  const i = s.indexOf(anchor);
  if (i < 0) { miss.push(anchor.slice(0, 46)); continue; }
  s = s.slice(0, i + anchor.length) + note + s.slice(i + anchor.length);
  ok++;
}
fs.writeFileSync(p, s);
console.log(JSON.stringify({ annotated: ok, missed: miss, reportLines: s.split('\n').length }, null, 1));
