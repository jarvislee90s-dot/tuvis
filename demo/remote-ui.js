(() => {
  'use strict';
  const $ = (id) => document.getElementById(id);
  const icons = {
    moon: '<path d="M20 15.1A8.4 8.4 0 0 1 8.9 4a8.4 8.4 0 1 0 11.1 11.1Z"/>',
    sun: '<circle cx="12" cy="12" r="4"/><path d="M12 2v2m0 16v2M2 12h2m16 0h2M5 5l1.4 1.4m11.2 11.2 1.4 1.4M5 19l1.4-1.4M17.6 6.4 19 5"/>',
    panels: '<rect x="3" y="5" width="18" height="14" rx="2"/><path d="M8 5v14m8-14v14"/>',
    chevron: '<path d="m6 9 6 6 6-6"/>', right: '<path d="m9 6 6 6-6 6"/>',
    settings: '<circle cx="12" cy="12" r="3"/><path d="m10 3-.6 2.4-2 .9-2.2-.8-2 3.5 1.6 1.6v2.8L3.2 15l2 3.5 2.2-.8 2 .9.6 2.4h4l.6-2.4 2-.9 2.2.8 2-3.5-1.6-1.6v-2.8L20.8 9l-2-3.5-2.2.8-2-.9L14 3z"/>',
    plus: '<path d="M12 5v14M5 12h14"/>', history: '<path d="M4 12a8 8 0 1 0 2-5.3L3 10m0-6v6h6m3-2v5l3 2"/>',
    pin: '<path d="m9 4 8 2-1 5 2 4-11-3 4-2 1-5M10 13l-2 6"/>',
    back: '<path d="m12 5-7 7 7 7M5 12h14"/>', folder: '<path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2Z"/>',
    file: '<path d="M6 3h8l4 4v14H6zM14 3v5h5m-9 4h4m-4 4h4"/>',
    agents: '<circle cx="8" cy="8" r="3"/><path d="M2 19v-2a4 4 0 0 1 4-4h4a4 4 0 0 1 4 4v2m2-14a3 3 0 0 1 0 6m2 2a4 4 0 0 1 4 4v2"/>',
    clock: '<circle cx="12" cy="12" r="8.5"/><path d="M12 7v5l3 2"/>',
    copy: '<rect x="8" y="8" width="12" height="12" rx="2"/><path d="M16 8V6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h2"/>',
    check: '<path d="m5 12 4 4 10-10"/>', stop: '<rect x="6.5" y="6.5" width="11" height="11" rx="1.5"/>',
    send: '<path d="M12 19V5m-6 6 6-6 6 6"/>', steer: '<path d="M3 17h7a5 5 0 0 0 5-5V6m-4 4 4-4 4 4"/>',
    x: '<path d="m6 6 12 12M18 6 6 18"/>',
  };
  const icon = (name) => `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${icons[name] || ''}</svg>`;
  const esc = (text) => String(text).replace(/[&<>"']/g, (char) => ({'&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;'}[char]));
  const data = [
    { id: 'design', tool: 'ZCode', project: 'tuvis-worktree2', title: '远程工作台视觉重整', time: '刚刚', age: 1, status: 'idle', note: '三栏构图、手机动线和操控组件已整理。', caps: 'guide' },
    { id: 'review', tool: 'Codex', project: 'tuvis-worktree2', title: '检查移动端问答回执', time: '8 分钟', age: 8, status: 'waiting', note: '等待确认复现范围与题组样例。', caps: 'stop' },
    { id: 'credit', tool: 'Claude', project: 'credit-lab', title: '整理季度信用观察清单', time: '24 分钟', age: 24, status: 'active', note: '正在核对四家发行人的公开披露。', caps: 'send' },
    { id: 'readme', tool: 'OpenCode', project: 'tuvis-website', title: '检查文档导航与链接', time: '49 分钟', age: 49, status: 'idle', note: '已补齐中文和英文文档入口。', caps: 'send' },
    { id: 'scope', tool: 'ZCode', project: 'tuvis-worktree2', title: '核对文件预览的边界', time: '1 小时', age: 65, status: 'idle', note: '预览沿用当前会话的授权范围。', caps: 'guide' },
    { id: 'fixture', tool: 'Codex', project: 'credit-lab', title: '补充报告时间线样例', time: '2 小时', age: 120, status: 'idle', note: '已有初版数据，可切换紧凑列表查看。', caps: 'stop' },
  ];
  const marks = { ZCode: 'Z', Codex: '◎', Claude: '✳', OpenCode: '▣', Kimi: 'K' };
  const statusName = { idle: '已完成', waiting: '等待操作', active: '运行中' };
  const layouts = { abc: '三栏', a: '仅看板', b: '仅对话', c: '仅详情', ab: '看板＋对话', bc: '对话＋详情' };
  const defaults = { 3: 'abc', 2: 'bc', 1: 'b' };
  const prompt = '保留对话与产物的阅读位置，\n为窄屏提供同一组分栏入口。';
  const themes = { light: '浅色', dark: '深色' };
  const accents = { blue: '蓝色', orange: '橙色', graphite: '石墨' };
  const preference = (name, choices, fallback) => {
    try {
      const value = localStorage.getItem(`tuvis-ui-demo:${name}`);
      if (Object.hasOwn(choices, value)) return value;
    } catch { /* Private preview can still use in-memory choices. */ }
    return fallback;
  };
  const state = {
    scene: innerWidth < 650 ? 'phone' : 'desktop', theme: preference('theme', themes, 'light'),
    accent: preference('accent', accents, 'blue'), layout: 'abc', tier: 3, stack: false,
    settings: false, boardSort: 'time', density: 'cards', boardMode: 'live', pinned: new Set(['design']),
    selection: 'design', detail: 'files', fileOpen: true, font: 14, sound: true,
    desktop: null, phone: null, labCap: 'guide',
    labFeedback: 'normal', labWidth: '720', qMode: 'group', qIndex: 0, qAnswer: {}, qResult: '',
  };
  const current = () => data.find((item) => item.id === state.selection) || data[0];
  const flows = new Map();
  let nextMessageId = 1;
  const queueEntry = (text) => ({ id: nextMessageId++, text });
  function getFlow(context) {
    const lab = context === 'lab';
    const key = lab ? 'lab' : state.selection;
    if (!flows.has(key)) flows.set(key, {
      draft: '', running: lab || current().status === 'active', note: '', pending: null,
      queue: lab ? [queueEntry('确认手机上的布局切换。'), queueEntry('把三栏构图的预览链接发给我。')] : [],
    });
    return flows.get(key);
  }
  const getCaps = (context) => context === 'lab' ? state.labCap : current().caps;
  const getFeedback = (context) => context === 'lab' ? state.labFeedback : 'normal';
  const mark = (tool) => `<span class="tool-mark" data-tool="${tool}" aria-hidden="true">${marks[tool]}</span>`;
  const badge = (status) => `<span class="status-dot ${status}" aria-hidden="true"></span>`;
  const pressed = (value) => String(Boolean(value));
  const mini = (name, label, action) => `<button type="button" class="icon-button" data-action="${action}" title="${label}" aria-label="${label}">${icon(name)}</button>`;
  const segment = (key, labels, value, label) => `<div class="segmented" role="group" aria-label="${label}">${Object.entries(labels).map(([val, name]) => `<button type="button" data-action="${key}" data-value="${val}" aria-pressed="${pressed(value === val)}">${name}</button>`).join('')}</div>`;
  const accentPicker = () => `<div class="accent-picker" role="group" aria-label="强调色">${Object.entries(accents).map(([key, label]) => `<button type="button" data-action="select-accent" data-value="${key}" aria-pressed="${pressed(state.accent === key)}"><span class="accent-dot" data-color="${key}" aria-hidden="true"></span>${label}</button>`).join('')}</div>`;
  const sortGroup = (rows) => [...rows].sort((a, b) => (state.boardSort === 'status' ? ['waiting', 'active', 'idle'].indexOf(a.status) - ['waiting', 'active', 'idle'].indexOf(b.status) : 0) || a.age - b.age);
  const sessionRow = (item, grouped = false) => {
    const pinned = state.pinned.has(item.id);
    const full = state.density === 'cards';
    const showStatus = full || item.status !== 'idle';
    const singleRow = grouped && !full;
    return `<div class="session ${state.selection === item.id ? 'selected' : ''} ${full ? 'complete' : ''} ${singleRow ? 'single-row' : ''}">
      <button type="button" class="session-main" data-action="select" data-value="${item.id}" aria-label="打开会话：${item.title}${singleRow && showStatus ? `，${statusName[item.status]}` : ''}" ${state.selection === item.id ? 'aria-current="true"' : ''}>
        ${mark(item.tool)}<span class="session-label">
        ${full || singleRow ? `<span class="session-meta">${item.tool}${full ? ` · ${item.project}` : ''}</span>` : ''}
        <span class="session-title">${item.title}</span>
        ${full ? `<span class="session-preview">${item.note}</span>` : singleRow ? '' : `<span class="session-meta">${item.tool} · ${item.project}</span>`}
        ${showStatus ? (singleRow ? `<span class="inline-status" title="${statusName[item.status]}">${badge(item.status)}<span class="visually-hidden">${statusName[item.status]}</span></span>` : `<span class="status-line">${badge(item.status)}${statusName[item.status]}</span>`) : ''}</span>
        <span class="session-time">${item.time}</span>
      </button>
      <button type="button" class="icon-button pin" data-action="pin" data-value="${item.id}" aria-label="${pinned ? '取消置顶' : '置顶'}：${item.title}" aria-pressed="${pressed(pinned)}" title="${pinned ? '取消置顶' : '置顶'}">${icon('pin')}</button>
    </div>`;
  };
  function renderBoard() {
    const oldScroll = $('board').querySelector('.board-list')?.scrollTop || 0;
    const pinned = [...state.pinned].reverse().map((id) => data.find((item) => item.id === id)).map((item) => sessionRow(item)).join('');
    const regular = sortGroup(data.filter((item) => !state.pinned.has(item.id)));
    const projectList = new Map();
    for (const item of regular) {
      if (!projectList.has(item.project)) projectList.set(item.project, []);
      projectList.get(item.project).push(item);
    }
    const projectRows = [...projectList].map(([project, rows]) => `<div class="project-heading">${icon('folder')}${project}</div>${rows.map((item) => sessionRow(item, true)).join('')}`).join('');
    $('board').innerHTML = `<header class="pane-head"><h2>${state.boardMode === 'history' ? '会话历史' : '会话看板'}</h2><div class="pane-actions">${mini('history', '历史会话', 'history')}${mini('plus', '新建会话', 'new')}</div></header>
      <div class="board-controls">${segment('sort', {time:'时间', project:'项目', status:'状态'}, state.boardSort, '会话排序')}${segment('density', {cards:'完整', compact:'紧凑'}, state.density, '显示密度')}</div>
      <div class="board-list">${state.boardMode === 'history' ? `<div class="board-section-label">昨日 · 示例归档</div>${sessionRow(data[4])}${sessionRow(data[5])}` : `${pinned ? `<div class="board-section-label">${icon('pin')}已置顶</div>${pinned}` : ''}<div class="board-section-label">${state.boardSort === 'project' ? '项目' : state.boardSort === 'status' ? '等待优先' : '最近活动'}</div>${state.boardSort === 'project' ? projectRows : regular.map((item) => sessionRow(item)).join('')}`}</div>`;
    $('board').querySelector('.board-list').scrollTop = oldScroll;
  }
  function primaryState(context, flow = getFlow(context)) {
    const hasDraft = Boolean(flow.draft.trim());
    const stop = flow.running && !hasDraft;
    const status = getFeedback(context);
    const disabled = status === 'busy' || (stop ? getCaps(context) === 'send' : !hasDraft);
    const caption = ({busy:'等待宿主回执…', failed:'模拟失败 · 未确认执行', unknown:'模拟结果未知 · 保留原状态'})[status]
      || flow.note || (stop ? (disabled ? '运行中 · 此会话不支持终止' : '运行中 · 可终止当前回合') : flow.running ? '运行中 · 发送后进入队列' : '可发送新消息');
    return { stop, disabled, caption };
  }
  function composer(context) {
    const flow = getFlow(context);
    const caps = getCaps(context);
    const { stop, disabled, caption } = primaryState(context, flow);
    const canPrioritize = flow.running && caps !== 'send' && getFeedback(context) !== 'busy';
    const queue = flow.queue.map((item, index) => {
      const pending = flow.pending?.id === item.id ? flow.pending.action : null;
      const action = (name, label, isDisabled = false) => `<button class="quiet-button" type="button" data-action="${name}" data-value="${item.id}" ${isDisabled ? 'disabled' : ''}>${label}</button>`;
      const priorityLabel = caps === 'guide' ? '通过原生 steer 插入当前回合' : caps === 'stop' ? '需终止当前回合，再发送此消息' : '此会话不支持插队';
      return `<li><div class="queue-row"><span class="queue-index">${index + 1}</span><span class="queue-message">${esc(item.text)}</span><div class="queue-actions">${action('queue-priority', '插队', !canPrioritize)}${action('queue-recall', '撤回')}${action('queue-edit', '编辑')}</div></div>
        <span class="queue-hint">${priorityLabel}</span>${pending ? `<div class="queue-confirm">${pending === 'priority' ? '将终止当前回合，然后只发送这条消息。' : '输入框已有草稿，取回这条将替换当前草稿。'}${action('queue-cancel', '取消')}${action('queue-confirm', pending === 'priority' ? '终止并发送' : '替换草稿')}</div>` : ''}</li>`;
    }).join('');
    return `<div class="composer-sample" data-context="${context}">
      ${queue ? `<section class="queue-sheet" aria-label="消息队列"><div class="queue-heading"><strong>消息队列</strong><span>${flow.queue.length} 条待发送</span></div><ol>${queue}</ol></section>` : ''}
      <div class="composer"><textarea rows="1" aria-label="消息草稿" placeholder="输入后续要求…">${esc(flow.draft)}</textarea>
      <div class="composer-actions"><button type="button" class="quiet-button" data-action="attachment" aria-label="添加附件">${icon('plus')} <span>附件</span></button>${context === 'workspace' ? sheets.controls(current()) : ''}<div class="action-band">
      <button type="button" class="button primary composer-primary ${stop ? 'stop' : ''}" data-action="composer-primary" ${disabled ? 'disabled' : ''}>${icon(stop ? 'stop' : 'send')}${stop ? '终止' : '发送'}</button>
      </div></div></div><p class="composer-caption" role="status">${esc(caption)}</p></div>`;
  }
  function refreshComposer(context) {
    document.querySelector(`[data-context="${context}"]`).outerHTML = composer(context);
    return document.querySelector(`[data-context="${context}"]`);
  }
  function syncDraftView(root, context) {
    const { stop, disabled, caption } = primaryState(context);
    const button = root.querySelector('.composer-primary');
    if (button.classList.contains('stop') !== stop) {
      button.classList.toggle('stop', stop);
      button.innerHTML = icon(stop ? 'stop' : 'send') + (stop ? '终止' : '发送');
    }
    button.disabled = disabled;
    const note = root.querySelector('.composer-caption');
    if (note.textContent !== caption) note.textContent = caption;
  }
  function renderConversation() {
    const item = current();
    const sampleIntro = item.id === 'design' ? '我先对照手机和桌面两条动线，再把问答和发送区放到同一套样板里。' : item.note;
    $('conversation').innerHTML = `<header class="pane-head"><div class="thread-heading">${mini('back', '返回看板', 'home')}${mark(item.tool)}<div><h1 class="truncate">${item.title}</h1><small>${item.tool} · ${item.project}</small></div></div><div class="pane-actions">${mini('file', '打开会话详情', 'detail')}</div></header>
      <div class="chat-scroll"><article class="thread" aria-label="对话内容">
      <div class="date-tick">今天 14:22</div>
      <div class="user-message"><p>${esc(item.firstMessage ?? '先画远程端的关键页面和组件。我想看三栏的层次，以及手机上的操作。')}</p></div>
      <div class="message-author">${mark(item.tool)}${item.tool}</div><p>${esc(sampleIntro)}</p>${item.firstMessage !== undefined ? '' : `
      <details class="work-fold"><summary><span class="open-arrow">${icon('right')}</span>${icon('clock')}已工作 4 分 18 秒 <span class="summary-extra">3 项执行记录</span></summary><div class="work-inner">
        <details class="tool-event"><summary>${icon('folder')}核对现有主题和对话布局</summary><pre>读取现有皮肤变量与会话面板。</pre></details>
        <details class="tool-event"><summary>${icon('panels')}比对桌面与手机动线</summary><pre>检查三栏、双栏与单栏下的导航。</pre></details>
        <details class="tool-event"><summary>${icon('file')}整理组件样板</summary><pre>覆盖发送、停止、插嘴和多题问答。</pre></details>
      </div></details>
      <p><strong>第一版构图已整理。</strong> 对话留在最亮的阅读区，左侧用稍深的同色背景承接会话列表，文件在右侧独立滚动。</p>
      <p>细节记录在 <button class="inline-link" type="button" data-action="file">远程工作台设计记录.md</button>。</p>
      <div class="copy-block"><div class="copy-head"><span>可复制提示词</span>${mini('copy', '复制提示词', 'copy')}</div><pre>${prompt}</pre></div>
      ${item.status === 'waiting' ? '<p class="question-result">此会话有一道待答题。可在「组件样板」查看问答卡。</p>' : ''}`}
      </article></div><div class="composer-zone">${composer('workspace')}</div>`;
  }
  function renderInspector() {
    const files = state.detail === 'files';
    const selection = current();
    const document = `<article class="document"><h2>远程工作台设计记录</h2><p class="doc-date">${selection.project} · Markdown 预览</p><div class="doc-rule">保留当前会话的上下文，让文件、子代理与对话可以并排查阅。</div><div class="doc-section"><h3>构图要点</h3><div class="doc-check">${icon('check')}<span>浅深两套皮肤使用同一组表面角色</span></div><div class="doc-check">${icon('check')}<span>向窄处缩放时优先保留对话与详情</span></div><div class="doc-check">${icon('check')}<span>不同工具复用同一套操控位置和反馈</span></div></div><div class="doc-section"><h3>阅读层级</h3><table><thead><tr><th scope="col">内容</th><th scope="col">方式</th></tr></thead><tbody><tr><td>计划与最终回复</td><td>直接显示</td></tr><tr><td>执行过程</td><td>按回合折叠</td></tr><tr><td>提示词与代码</td><td>独立复制</td></tr></tbody></table></div></article>`;
    $('inspector').innerHTML = `<header class="pane-head"><div class="thread-heading">${state.layout === 'c' ? mini('back', '返回对话', 'back-chat') : ''}<h2>详情</h2></div><div class="pane-actions">${mini('x', '关闭详情', 'back-chat')}</div></header>
      <div class="file-tabs" role="group" aria-label="详情类别"><button type="button" data-action="detail-tab" data-value="files" aria-pressed="${pressed(files)}">${icon('file')}文件</button><button type="button" data-action="detail-tab" data-value="agents" aria-pressed="${pressed(!files)}">${icon('agents')}子代理</button></div>
      <div class="file-crumb">${icon(files ? 'folder' : 'agents')}<span>${files ? 'docs / design / remote-workspace.md' : `${selection.project} / 当前会话`}</span></div>
      <div class="file-scroll">${files ? (state.fileOpen ? document : `<div class="document"><h2>会话文件</h2><button class="quiet-button" type="button" data-action="file">${icon('file')}远程工作台设计记录.md</button></div>`) : `<article class="document"><h2>子代理</h2><p class="doc-date">当前会话 · 2 项</p><div class="doc-section"><div class="doc-check">${icon('check')}<span>视觉对照 · 已完成</span></div><div class="doc-check">${icon('clock')}<span>布局边界核对 · 运行中</span></div></div></article>`}</div>
      <div class="file-foot">${icon('file')} ${files ? '会话文件 · 只读预览' : '子代理状态 · 模拟数据'}</div>`;
  }
  function renderSettings() {
    const local = sheets.scope('外观与阅读', '仅此浏览器', [
      sheets.row('外观', '在桌面下发的昼夜皮肤之间切换', segment('select-theme', themes, state.theme, '外观')),
      sheets.row('内容字号', '应用于对话正文与文件预览', `<select data-change="font" aria-label="内容字号">${[13,14,16,18].map((n) => `<option ${state.font === n ? 'selected' : ''} value="${n}">${n} px</option>`).join('')}</select>`),
      sheets.row('提示音', '任务完成时播放提示', `<button type="button" class="button" data-action="sound" aria-pressed="${pressed(state.sound)}">${state.sound ? '开启' : '关闭'}</button>`),
      sheets.row('强调色预览', '仅在设计稿中体验切色', accentPicker()),
    ].join(''));
    $('settings').innerHTML = `<div class="settings-inner"><button type="button" class="quiet-button" data-action="back-settings">${icon('back')}返回工作区</button><h1>远程设置</h1><p>浏览器偏好和主机下发配置分开显示。</p>${local}${sheets.ownedAppearance()}<button type="button" class="quiet-button" data-action="host-settings">${icon('settings')}对照桌面设置样板</button></div>`;
  }
  const questions = [
    { title: '这一轮先验收哪一处？', options: [['桌面三栏', '核对侧栏、对话与文件的层次。'], ['手机动线', '确认窄屏下切会话与返回。']] },
    { title: '哪些交互需要优先验收？', options: [['发送与终止切换', '有草稿时发送，运行中清空后可终止。'], ['答题进度', '切题时保留当前选项。']] },
  ];
  function questionFields(index, multi) {
    const options = questions[index];
    return `<fieldset class="question-field"><legend class="question-prompt">${options.title}</legend>${options.options.map(([title, note], option) => `<label class="choice"><input type="${multi ? 'checkbox' : 'radio'}" name="q-${index}" data-q="${index}" value="${option}" ${(state.qAnswer[index] || []).includes(String(option)) ? 'checked' : ''}><span>${title}<small>${note}</small></span></label>`).join('')}</fieldset>`;
  }
  function renderLab() {
    const group = state.qMode === 'group';
    const step = state.qMode === 'step';
    const qFields = group ? questionFields(0, false) + questionFields(1, true) : questionFields(step ? state.qIndex : 0, state.qMode === 'multi' || (step && state.qIndex === 1));
    $('lab').innerHTML = `<header class="lab-header"><h1>操控组件样板</h1><p>保持相同的操作位置，根据会话能力显示动作。</p></header>
      <div class="lab-controls"><label>显示宽度 <select data-change="labWidth" aria-label="样板宽度">${['720','360','320'].map((width) => `<option ${state.labWidth === width ? 'selected' : ''}>${width}</option>`).join('')}</select></label>
      <label>会话能力 <select data-change="labCap" aria-label="会话能力">${Object.entries({guide:'支持原生插队', stop:'打断后可发送', send:'仅发送'}).map(([key, name]) => `<option value="${key}" ${state.labCap === key ? 'selected' : ''}>${name}</option>`).join('')}</select></label>
      <label>回执状态 <select data-change="labFeedback" aria-label="回执状态">${Object.entries({normal:'正常', busy:'等待回执', failed:'失败', unknown:'结果未知'}).map(([key, name]) => `<option value="${key}" ${state.labFeedback === key ? 'selected' : ''}>${name}</option>`).join('')}</select></label>${accentPicker()}</div>
      <div class="lab-body ${state.labWidth === '720' ? 'lab-wide' : ''}"><section class="lab-case" style="--case-width:${state.labWidth}px"><h2>统一输入区</h2><p>运行时输入文字可排队，清空后主按钮变成终止。</p><div class="lab-run"><span id="lab-run-state">${getFlow('lab').running ? '当前回合运行中' : '当前空闲'}</span><button type="button" class="button" data-action="lab-round">${getFlow('lab').running ? '模拟本轮自然结束' : '模拟开始一轮'}</button></div>${composer('lab')}</section>
      <section class="lab-case" style="--case-width:${state.labWidth}px"><h2>统一问答卡</h2><p>整组默认纵排。只允许操作当前题时，使用逐题视图。</p><div class="question"><div class="question-head"><span class="question-title">等待作答</span><span class="question-step">${group ? '整组 · 两题' : step ? `第 ${state.qIndex + 1} / 2 题` : '单题'}</span></div>
      ${segment('q-mode', {group:'整组纵排', step:'逐题', single:'单选', multi:'多选'}, state.qMode, '问答样式')}${qFields}
      <label><span class="question-step">补充说明（选填）</span><input class="question-free" data-question-free placeholder="输入补充说明" value="${esc(state.qAnswer.free || '')}"></label>
      ${state.qResult ? `<p class="question-result" role="status">${state.qResult}</p>` : ''}
      <div class="question-footer"><span>${step ? `<button class="quiet-button" data-action="q-next" type="button">${state.qIndex === 0 ? '下一题' : '上一题'}</button>` : ''}</span><button class="button primary" data-action="q-submit" type="button">提交答案</button></div></div></section></div>`;
  }
  function widthTier() {
    if (state.scene === 'phone') return 1;
    const width = $('workspace').getBoundingClientRect().width || $('stage').getBoundingClientRect().width;
    return width >= 1200 ? 3 : width >= 880 ? 2 : 1;
  }
  function applyLayout() {
    const layout = state.layout;
    $('grid').dataset.layout = layout;
    $('grid').dataset.stacked = pressed(state.stack);
    [['board','a'], ['conversation','b'], ['inspector','c']].forEach(([id, letter]) => { $(id).hidden = !layout.includes(letter); });
    $('grid').hidden = state.settings;
    $('settings').hidden = !state.settings;
    $('layout-menu').hidden = state.settings;
    $('layout-label').textContent = layouts[layout] + (state.stack ? '（上下）' : '');
    $('layout-picker').innerHTML = Object.entries(layouts).sort(([a],[b]) => a.length - b.length).map(([key, label]) => `<button type="button" data-action="layout" data-value="${key}" aria-pressed="${pressed(layout === key && !state.stack)}" ${(key.length > state.tier) ? 'disabled title="当前宽度不足"' : ''}>${label}${layout === key && !state.stack ? icon('check') : ''}</button>`).join('') + (state.tier >= 2 ? `<button type="button" data-action="layout" data-value="stack" aria-pressed="${pressed(state.stack)}">对话＋详情（上下）${state.stack ? icon('check') : ''}</button>` : '');
  }
  function renderWorkspace() { renderBoard(); renderConversation(); renderInspector(); applyLayout(); }
  function renderTheme() {
    document.documentElement.dataset.theme = state.theme;
    document.documentElement.dataset.accent = state.accent;
    document.documentElement.style.setProperty('--reading-size', `${state.font}px`);
    for (const [action, value] of [['select-theme', state.theme], ['select-accent', state.accent]]) {
      document.querySelectorAll(`[data-action="${action}"]`).forEach((button) => {
        button.setAttribute('aria-pressed', pressed(button.dataset.value === value));
      });
    }
    document.querySelector('.theme-name').textContent = state.theme === 'light' ? '深色' : '浅色';
    document.querySelector('.review-actions [data-icon]').innerHTML = icon(state.theme === 'light' ? 'moon' : 'sun');
  }
  function renderScene() {
    const lab = state.scene === 'lab';
    $('stage').dataset.scene = state.scene;
    $('lab').hidden = !lab;
    $('workspace').hidden = lab;
    document.querySelectorAll('[data-scene]').forEach((el) => { if (el.tagName === 'BUTTON') el.setAttribute('aria-pressed', pressed(el.dataset.scene === state.scene)); });
    $('stage-note').textContent = lab ? '操作与数据仅供样板对照' : state.scene === 'phone' ? '手机预览 · 从会话看板进入' : '桌面预览 · 拖动窗口验证分栏';
    if (lab) renderLab(); else {
      const tier = widthTier();
      if (tier !== state.tier && state.layout !== 'a' && state.layout !== 'c') { state.layout = defaults[tier]; state.stack = false; }
      state.tier = tier;
      renderWorkspace();
      if (state.settings) renderSettings();
    }
  }
  const notice = (message) => {
    window.clearTimeout(notice.timer);
    $('toast').textContent = message;
    $('toast').hidden = false;
    notice.timer = setTimeout(() => { $('toast').hidden = true; }, 2500);
  };
  let createdSessions = 0;
  const sheets = window.createRemoteUiSheets({ icon, mark, esc, current, notice, finish(kind, item) {
    if (kind === 'skin') { renderSettings(); return; }
    if (kind === 'options') { refreshFlow('workspace', 'textarea'); notice('已模拟应用到当前会话'); return; }
    if (kind === 'create') {
      const id = `created-${++createdSessions}`;
      data.unshift({ id, tool:item.tool, project:item.project, title:`新建 ${item.tool} 会话`, time:'刚刚', age:-createdSessions,
        firstMessage:item.message.trim() || 'hi', status:'active', note:'已启动并发送首条消息 · 模拟回执', caps:item.tool === 'Codex' ? 'stop' : 'send' });
      state.selection = id; state.detail = 'files'; state.fileOpen = false;
      setLayout(defaults[state.tier]); renderWorkspace();
      $('conversation').querySelector('textarea').focus(); notice('会话已出现在看板 · 模拟回执');
    }
  } });
  function setLayout(value) {
    state.stack = value === 'stack';
    state.layout = state.stack ? 'bc' : value;
    applyLayout();
  }
  function showDetail(openFile = false) {
    if (openFile) { state.detail = 'files'; state.fileOpen = true; }
    if (!state.layout.includes('c')) setLayout(state.tier === 1 ? 'c' : state.layout === 'ab' && state.tier === 3 ? 'abc' : 'bc');
    renderInspector();
  }
  function refreshFlow(context, focus = '.composer-primary') {
    const root = refreshComposer(context);
    if (context === 'lab') {
      const { running } = getFlow(context);
      $('lab-run-state').textContent = running ? '当前回合运行中' : '当前空闲';
      $('lab').querySelector('[data-action="lab-round"]').textContent = running ? '模拟本轮自然结束' : '模拟开始一轮';
    }
    if (focus) (root.querySelector(focus) || root.querySelector('textarea')).focus();
  }
  document.querySelectorAll('[data-icon]').forEach((el) => { el.innerHTML = icon(el.dataset.icon); });
  document.addEventListener('click', async (event) => {
    const target = event.target.closest('button');
    if (!$('layout-menu').contains(event.target)) $('layout-menu').open = false;
    if (!target) return;
    if (target.dataset.scene) {
      if (target.dataset.scene === state.scene) return;
      sheets.close(false);
      if (state.scene !== 'lab') state[state.scene] = { layout:state.layout, tier:state.tier, stack:state.stack, settings:state.settings };
      state.scene = target.dataset.scene;
      if (state.scene !== 'lab') Object.assign(state, state[state.scene] || { layout:state.scene === 'phone' ? 'a' : 'abc', tier:state.scene === 'phone' ? 1 : 3, stack:false, settings:false });
      renderScene();
      return;
    }
    const { action, value } = target.dataset;
    switch (action) {
      case 'theme': case 'select-theme': case 'select-accent': {
        const key = action === 'select-accent' ? 'accent' : 'theme';
        state[key] = value || (state.theme === 'light' ? 'dark' : 'light');
        try { localStorage.setItem(`tuvis-ui-demo:${key}`, state[key]); } catch { /* Keep the choice for this view. */ }
        renderTheme();
        break;
      }
      case 'layout': setLayout(value); $('layout-menu').open = false; $('layout-menu').querySelector('summary').focus(); break;
      case 'settings': state.settings = true; renderSettings(); applyLayout(); $('settings').querySelector('button').focus(); break;
      case 'back-settings': state.settings = false; applyLayout(); document.querySelector('.settings-trigger').focus(); break;
      case 'sound': state.sound = !state.sound; renderSettings(); $('settings').querySelector('[data-action="sound"]').focus(); break;
      case 'home': state.settings = false; state.boardMode = 'live'; setLayout('a'); renderBoard(); break;
      case 'back-chat': setLayout(state.layout === 'abc' ? 'ab' : 'b'); break;
      case 'select': {
        const wasHome = state.layout === 'a';
        if (state.selection !== value) { state.detail = 'files'; state.fileOpen = false; }
        state.selection = value;
        if (wasHome) setLayout(defaults[state.tier]);
        renderWorkspace(); break;
      }
      case 'pin': if (state.pinned.has(value)) state.pinned.delete(value); else state.pinned.add(value); renderBoard(); $('board').querySelector(`[data-action="pin"][data-value="${value}"]`)?.focus(); break;
      case 'sort': state.boardSort = value; renderBoard(); $('board').querySelector(`[data-action="sort"][data-value="${value}"]`).focus(); break;
      case 'density': state.density = value; renderBoard(); $('board').querySelector(`[data-action="density"][data-value="${value}"]`).focus(); break;
      case 'session-options': sheets.open('options', target, value); break;
      case 'host-settings': sheets.open('host', target); break;
      case 'history': case 'new': sheets.open(action, target); break;
      case 'detail': showDetail(); break;
      case 'detail-tab':
        if (state.detail !== value) {
          state.detail = value;
          renderInspector();
          $('inspector').querySelector(`[data-action="detail-tab"][data-value="${value}"]`).focus();
        }
        break;
      case 'file': showDetail(true); break;
      case 'attachment': notice('添加附件 · 模拟入口'); break;
      case 'copy':
        try { await navigator.clipboard.writeText(prompt); notice('提示词已复制'); }
        catch { notice('此浏览器未开放剪贴板，可选中提示词复制'); }
        break;
      case 'composer-primary': {
        const context = target.closest('[data-context]').dataset.context;
        const flow = getFlow(context);
        const { stop, disabled, caption } = primaryState(context, flow);
        if (disabled) break;
        if (getFeedback(context) !== 'normal') { notice(caption); break; }
        const wasRunning = flow.running;
        flow.pending = null;
        if (stop) {
          flow.running = false;
          flow.note = '已终止当前回合 · 队列保留';
        } else {
          if (wasRunning) flow.queue.push(queueEntry(flow.draft));
          flow.running = true;
          flow.note = wasRunning ? '已排队 · 等待当前回合结束' : `已发送 · ${flow.draft}`;
          flow.draft = '';
        }
        refreshFlow(context, 'textarea');
        break;
      }
      case 'lab-round': {
        const flow = getFlow('lab');
        if (getFeedback('lab') !== 'normal') { notice(primaryState('lab', flow).caption); break; }
        flow.pending = null;
        if (flow.running) {
          const next = flow.queue.shift();
          flow.running = Boolean(next);
          flow.note = next ? `已派发一条，新回合运行中 · ${next.text}` : '本轮已结束 · 队列为空';
        } else {
          flow.running = true;
          flow.note = '已开始模拟回合';
        }
        refreshFlow('lab', null);
        break;
      }
      case 'queue-priority': case 'queue-recall': case 'queue-edit': case 'queue-confirm': case 'queue-cancel': {
        const context = target.closest('[data-context]').dataset.context;
        const flow = getFlow(context);
        const index = flow.queue.findIndex(({ id }) => String(id) === value);
        if (index < 0) break;
        const item = flow.queue[index];
        const caps = getCaps(context);
        const pending = flow.pending?.id === item.id ? flow.pending.action : null;
        if ((action === 'queue-confirm' || action === 'queue-cancel') && !pending) break;
        if (action === 'queue-cancel') {
          flow.pending = null;
          refreshFlow(context, `[data-action="queue-${pending}"][data-value="${value}"]`);
          break;
        }
        const priority = action === 'queue-priority' || (action === 'queue-confirm' && pending === 'priority');
        if (priority && (!flow.running || caps === 'send' || getFeedback(context) !== 'normal')) {
          notice(getFeedback(context) === 'normal' ? '当前无法插队 · 队列保留' : primaryState(context, flow).caption);
          break;
        }
        if ((action === 'queue-priority' && caps === 'stop') || (action === 'queue-edit' && flow.draft.trim())) {
          flow.pending = { id: item.id, action: priority ? 'priority' : 'edit' };
          refreshFlow(context, '[data-action="queue-confirm"]');
          break;
        }
        flow.pending = null;
        flow.queue.splice(index, 1);
        if (priority) flow.note = caps === 'guide' ? `已插队到当前回合 · ${item.text}` : `已终止旧回合并发送此条 · ${item.text}`;
        else if (action === 'queue-recall') flow.note = '已撤回此条排队消息';
        else { flow.draft = item.text; flow.note = '已取回输入框 · 可继续编辑'; }
        refreshFlow(context, 'textarea');
        break;
      }
      case 'q-mode': state.qMode = value; state.qIndex = 0; state.qResult = ''; renderLab(); $('lab').querySelector(`[data-action="q-mode"][data-value="${value}"]`).focus(); break;
      case 'q-next': state.qIndex = 1 - state.qIndex; renderLab(); $('lab').querySelector('[data-action="q-next"]').focus(); break;
      case 'q-submit': state.qResult = Object.entries(state.qAnswer).some(([key, answer]) => key === 'free' ? answer.trim() : answer.length) ? '答案已提交 · 模拟回执' : '请选择至少一项或补充说明'; renderLab(); $('lab').querySelector('[data-action="q-submit"]').focus(); break;
    }
  });
  document.addEventListener('input', (event) => {
    if (event.target.matches('textarea')) {
      const root = event.target.closest('[data-context]');
      if (root) {
        const { context } = root.dataset;
        const flow = getFlow(context);
        flow.draft = event.target.value;
        flow.note = '';
        syncDraftView(root, context);
      }
    }
    if (event.target.matches('[data-question-free]')) state.qAnswer.free = event.target.value;
  });
  document.addEventListener('change', (event) => {
    const { change, q } = event.target.dataset;
    if (change === 'font') { state.font = Number(event.target.value); renderTheme(); }
    else if (change) {
      state[change] = event.target.value;
      if (change === 'labCap' || change === 'labFeedback') getFlow('lab').pending = null;
      renderLab(); $('lab').querySelector(`[data-change="${change}"]`).focus();
    }
    if (q !== undefined) {
      const selected = [...document.querySelectorAll(`[data-q="${q}"]:checked`)].map((input) => input.value);
      state.qAnswer[q] = selected;
    }
  });
  document.addEventListener('keydown', (event) => {
    if (event.key === 'Escape' && $('layout-menu').open) { $('layout-menu').open = false; $('layout-menu').querySelector('summary').focus(); }
  });
  function syncWidth() {
    if (state.scene !== 'desktop') return;
    const tier = widthTier();
    if (tier === state.tier) return;
    state.tier = tier;
    if (state.layout !== 'a' && state.layout !== 'c') setLayout(defaults[tier]); else applyLayout();
  }
  window.addEventListener('resize', syncWidth);
  if ('ResizeObserver' in window) new ResizeObserver(syncWidth).observe($('workspace'));
  if (state.scene === 'phone') { state.layout = 'a'; state.tier = 1; }
  renderTheme(); renderScene();
})();
