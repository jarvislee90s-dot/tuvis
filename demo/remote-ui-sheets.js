(() => {
  'use strict';
  window.createRemoteUiSheets = ({ icon, mark, esc, current, finish, notice }) => {
    const overlay = document.getElementById('demo-sheet');
    const configBySession = new Map();
    const profiles = {
      ZCode: {
        mode: { label: '协作模式', choices: ['变更前确认', '计划', '自主模式', '完全访问'] },
        provider: { label: '提供方', choices: ['OpenAI', '智谱'], sheetOnly: true },
        model: { label: '模型', choices: ['GPT-6.2 Sol'] },
        effort: { label: '思考强度', choices: ['高', '中', '低'] },
      },
      Codex: {
        mode: { label: '会话模式', choices: ['操作', '计划'] },
        permission: { label: '权限', choices: ['默认', '只读', '自动审批', '完全信任'] },
        model: { label: '模型', value: '未提供调节' },
        effort: { label: '思考强度', value: '未提供调节', sheetOnly: true },
      },
      OpenCode: { mode: { label: '会话模式', choices: ['默认', '计划'] } },
      Claude: { permission: { label: '权限模式', choices: ['默认', '计划', '接受编辑', '完全信任'] } },
      Kimi: { mode: { label: '会话模式', choices: ['默认', '计划'] }, permission: { label: '权限', choices: ['总是询问', '按需询问', '永不询问'] } },
    };
    const modelCatalog = { OpenAI: ['GPT-6.2 Sol', 'GPT-6.1'], 智谱: ['GLM-5', 'GLM-4.7'] };
    const effortCatalog = { 'GPT-6.2 Sol': ['高','中','低'], 'GPT-6.1': ['高','中','低'], 'GLM-5': ['高','中'], 'GLM-4.7': ['中'] };
    const histories = [
      { id: 'arch-review', tool: 'Codex', project: 'tuvis-worktree2', title: '核对文件预览的边界', time: '昨天', note: '已整理来源、可预览类型和文件访问边界。', canResume: true },
      { id: 'arch-zcode', tool: 'ZCode', project: 'tuvis-worktree2', title: '对照两套会话布局', time: '3 天前', note: '同步记录了浅色、深色与三栏变体。', canResume: false },
      { id: 'arch-claude', tool: 'Claude', project: 'credit-lab', title: '补充报告时间线样例', time: '上周', note: '整理了各时间点及对应材料。', canResume: true },
    ];
    const skins = {
      lpaper: { name:'暖白纸感', bg:'#f8f3e9', paper:'#fffdf8', ink:'#2b2417' }, lpure: { name:'极简纯白', bg:'#eef1f8', paper:'#fff', ink:'#202735' }, lmist: { name:'雾青', bg:'#eff3f2', paper:'#fff', ink:'#1d2422' },
      npaper: { name:'暖黑纸感', bg:'#271d0f', paper:'#3a2c1a', ink:'#f0e9dc' }, npure: { name:'极简纯黑', bg:'#1f2129', paper:'#282b36', ink:'#f0f1f5' }, ndeep: { name:'深青', bg:'#0c201b', paper:'#173229', ink:'#e8f0ec' },
    };
    let savedSkin = { day:'lpure', night:'npure', font:'标准', radius:'12 px', card:'左侧色边' };
    let skinDraft = { ...savedSkin };
    let hostNote = '';
    let sheet = null;
    let returnFocus = null;
    let startDraft = { tool:'Codex', project:'tuvis-worktree2', message:'' };
    const actions = (kind, label, value = '', attrs = '') => `<button type="button" class="button ${attrs.includes('data-main') ? 'primary' : ''}" data-sheet-action="${kind}" data-value="${esc(value)}" ${attrs}>${label}</button>`;
    const select = (name, options, value, label) => `<select name="${name}" aria-label="${label}">${Object.entries(options).map(([id, text]) => `<option value="${esc(id)}" ${id === value ? 'selected' : ''}>${esc(text)}</option>`).join('')}</select>`;
    const byLabel = (items) => Object.fromEntries(items.map((text) => [text, text]));
    const tools = byLabel(['Claude','Codex','OpenCode','Kimi']);
    const projects = byLabel(['tuvis-worktree2','credit-lab','tuvis-website']);
    const path = (project) => `~/Documents/${project}`;
    const scope = (title, label, content) => `<section class="appearance-card"><div class="appearance-heading"><h2>${title}</h2><span class="appearance-scope">${label}</span></div>${content}</section>`;
    const row = (title, detail, content) => `<div class="settings-row"><div><strong>${title}</strong>${detail ? `<small>${detail}</small>` : ''}</div>${content}</div>`;
    const profile = (item) => profiles[item.tool] || {};
    function config(item) {
      if (!configBySession.has(item.id)) {
        configBySession.set(item.id, Object.fromEntries(Object.entries(profile(item)).map(([id, field]) => [id, field.value ?? field.choices[0]])));
      }
      return configBySession.get(item.id);
    }
    function controls(item) {
      const entries = Object.entries(profile(item)).filter(([, field]) => !field.sheetOnly);
      const cfg = config(item);
      const wide = entries.map(([id, field]) => field.choices
        ? `<button class="quiet-button expanded-config" type="button" data-action="session-options" data-value="${id}"><small>${field.label}</small>${esc(cfg[id])}${icon('chevron')}</button>`
        : `<span class="control-readonly expanded-config" title="${field.label} · 仅展示">${esc(cfg[id])} · 仅展示</span>`).join('');
      return `<div class="session-controls">${wide || '<span class="control-readonly expanded-config">此工具未提供会话选项</span>'}<button class="quiet-button compact-config" type="button" data-action="session-options" aria-label="会话选项">${icon('settings')}<span class="config-summary">${esc(entries.map(([id, field]) => field.choices ? cfg[id] : '').filter(Boolean).join(' · ') || '会话选项')}</span>${icon('chevron')}</button></div>`;
    }
    function skinRecap(draft) {
      return `<div class="skin-recap" aria-label="昼夜皮肤预览">${[['白天',draft.day],['夜间',draft.night]].map(([label,key]) => {
        const skin = skins[key];
        return `<div class="skin-sample"><small>${label} · ${skin.name}</small><div class="skin-face" style="--skin-bg:${skin.bg};--skin-card:${skin.paper};--skin-ink:${skin.ink}"><span>会话卡片与阅读面</span></div></div>`;
      }).join('')}</div>`;
    }
    function ownedAppearance() {
      return scope('远程端皮肤', '桌面下发', `<p>在配对主机的桌面设置里更改。手机在浅色与深色之间切换时，应用这里对应的皮肤。</p>${skinRecap(savedSkin)}<p>${esc(savedSkin.font)} · 圆角 ${esc(savedSkin.radius)} · ${esc(savedSkin.card)}</p>`);
    }
    function hostAppearance() {
      const skinOptions = (prefix) => Object.fromEntries(Object.entries(skins).filter(([key]) => key.startsWith(prefix)).map(([key, val]) => [key, val.name]));
      const skinRow = (name, title, options) => row(title, '', select(name, options, skinDraft[name], title).replace('<select ', '<select data-host-skin '));
      return `<p class="sheet-note">桌面设置样板。只模拟界面与保存状态，未连接配对主机。</p>${scope('桌面外观', '仅此主机', row('系统主题', '仅影响桌面应用', '<span class="appearance-scope">跟随系统</span>'))}${scope('远程端皮肤', '下发给配对设备', `<div class="host-appearance-fields">${skinRow('day','白天皮肤',skinOptions('l'))}${skinRow('night','夜间皮肤',skinOptions('n'))}${skinRow('font','字体',byLabel(['标准','终端','圆润','书卷']))}${skinRow('radius','圆角',byLabel(['8 px','12 px','18 px','22 px']))}${skinRow('card','看板品牌点缀',byLabel(['左侧色边','顶部细线','淡底','无点缀']))}</div><div id="host-skin-preview">${skinRecap(skinDraft)}</div><p id="host-skin-note" role="status">${hostNote}</p>`)}`;
    }
    function optionFields(item) {
      const values = sheet.draft;
      const fields = Object.entries(profile(item)).map(([key, field]) => {
        if (!field.choices) return `<div class="settings-row"><div><strong>${field.label}</strong></div><span class="sheet-note">${esc(field.value)}</span></div>`;
        const choices = key === 'model' && values.provider ? modelCatalog[values.provider]
          : key === 'effort' && values.model ? effortCatalog[values.model] : field.choices;
        return `<label class="sheet-field" id="sheet-field-${key}"><span>${field.label}</span>${select(key, byLabel(choices), values[key], field.label)}</label>`;
      }).join('');
      return fields || '<p class="sheet-note">此会话未提供可显示的参数。</p>';
    }
    const broadAccess = (values) => ['完全访问','完全信任','永不询问'].some((label) => [values.mode, values.permission].includes(label));
    function render() {
      const item = current();
      let title, body, footer;
      const cancel = actions('close','取消');
      if (sheet.kind === 'options') {
        title = '会话选项';
        body = `<p class="sheet-note">${esc(item.tool)} · ${esc(item.title)}。只影响这条会话。选项和回执使用模拟数据。</p>${optionFields(item)}<p class="sheet-note sheet-warning" id="permission-note" ${broadAccess(sheet.draft) ? '' : 'hidden'}>这个设置会放宽访问或审批限制。应用前请确认作用范围。</p>`;
        footer = cancel + actions('apply-options', '应用到当前会话', '', `data-main ${Object.values(profile(item)).some((f) => f.choices) ? '' : 'disabled'}`);
      } else if (sheet.kind === 'new') {
        title = sheet.review ? '确认新建会话' : '新建会话';
        if (sheet.review) {
          body = `<p class="sheet-note">将在已配对的 Mac mini 打开新会话。</p>${row('工具与目录', path(startDraft.project), `<span>${esc(startDraft.tool)}</span>`)}${row('将发送的首句', '', `<span class="sheet-message">${esc(startDraft.message.trim() || 'hi')}</span>`)}`;
          footer = actions('new-back','返回编辑') + actions('create','启动会话','','data-main');
        } else {
          body = `<p class="sheet-note">Mac mini 在线 · 仅列出当前主机已允许的工具和目录。</p><label class="sheet-field">工具${select('tool', tools, startDraft.tool, '工具')}</label><label class="sheet-field">项目目录${select('project', projects, startDraft.project, '项目目录')}</label><label class="sheet-field">首条消息（选填）<textarea name="message" placeholder="留空使用默认首句 hi">${esc(startDraft.message)}</textarea></label>`;
          footer = cancel + actions('new-review','检查并继续','','data-main');
        }
      } else if (sheet.kind === 'history') {
        title = '历史会话';
        body = `<p class="sheet-note">在这里查看归档内容。查看不会重新启动会话。</p>${histories.map((entry) => `<button class="archive-entry" type="button" data-sheet-action="archive" data-value="${entry.id}">${mark(entry.tool)}<span><strong>${entry.title}</strong><small>${entry.project} · ${entry.time}</small></span>${icon('right')}</button>`).join('')}`;
        footer = actions('close','返回看板');
      } else if (sheet.kind === 'archive') {
        const entry = sheet.entry;
        title = '归档详情';
        body = `<p class="sheet-note">${entry.tool} · ${entry.time} · 只读</p><h3>${entry.title}</h3>${row('原项目目录',path(entry.project),'')}<p class="sheet-note">${entry.note}</p><p class="sheet-note ${entry.canResume ? '' : 'sheet-warning'}">${entry.canResume ? '恢复会在主机打开原会话，不新建会话，也不发送首句。' : '这一条没有已验证的恢复方式，仍可查看历史。'}</p>${sheet.opening ? '<p class="sheet-note" role="status">已请求在 Mac mini 打开原会话。当前仍可阅读归档，主机是否打开以实际回执为准。</p>' : ''}`;
        footer = actions('history','返回历史') + (entry.canResume ? actions('restore', sheet.opening ? '主机正在打开' : '在主机恢复原会话', '', `data-main ${sheet.opening ? 'disabled' : ''}`) : '');
      } else {
        title = '桌面端外观设置';
        body = hostAppearance();
        footer = actions('close','返回手机设置') + actions('host-save','保存并下发','','data-main');
      }
      overlay.innerHTML = `<section class="demo-sheet" role="dialog" aria-modal="true" aria-labelledby="demo-sheet-title" tabindex="-1"><header class="sheet-head"><h2 id="demo-sheet-title">${title}</h2><button type="button" class="icon-button" data-sheet-action="close" aria-label="关闭面板">${icon('x')}</button></header><div class="sheet-content">${body}</div><footer class="sheet-foot">${footer}</footer></section>`;
      overlay.querySelector('.demo-sheet').focus();
    }
    function close(restoreFocus = true) {
      if (!sheet) return;
      sheet = null;
      overlay.hidden = true;
      for (const sibling of overlay.parentElement.children) if (sibling !== overlay) sibling.inert = false;
      if (restoreFocus && returnFocus?.isConnected) returnFocus.focus();
      returnFocus = null;
    }
    function open(kind, trigger, field) {
      returnFocus = trigger;
      sheet = { kind, draft: { ...config(current()) } };
      if (kind === 'host') { skinDraft = { ...savedSkin }; hostNote = ''; }
      overlay.hidden = false;
      for (const sibling of overlay.parentElement.children) if (sibling !== overlay) sibling.inert = true;
      render();
      if (kind === 'options' && field) overlay.querySelector(`#sheet-field-${field} select`)?.focus();
    }
    overlay.addEventListener('click', (event) => {
      if (event.target === overlay) { close(); return; }
      const btn = event.target.closest('[data-sheet-action]');
      if (!btn || btn.disabled || !sheet) return;
      switch (btn.dataset.sheetAction) {
        case 'close': close(); break;
        case 'apply-options': {
          if (broadAccess(sheet.draft) && !broadAccess(config(current())) && !sheet.confirmAccess) {
            sheet.confirmAccess = true;
            btn.textContent = '确认放宽并应用';
            overlay.querySelector('#permission-note').textContent = '请再次确认。只应用到当前会话。';
            break;
          }
          configBySession.set(current().id, { ...sheet.draft });
          close(false); finish('options'); break;
        }
        case 'new-review': sheet.review = true; render(); break;
        case 'new-back': sheet.review = false; render(); break;
        case 'create': {
          const args = { ...startDraft };
          startDraft = { ...startDraft, message:'' };
          close(false); finish('create', args); break;
        }
        case 'archive': sheet.kind = 'archive'; sheet.opening = false; sheet.entry = histories.find((item) => item.id === btn.dataset.value); render(); break;
        case 'history': sheet.kind = 'history'; render(); break;
        case 'restore': if (sheet.entry.canResume) { sheet.opening = true; render(); } break;
        case 'host-save':
          savedSkin = { ...skinDraft }; hostNote = '已模拟下发。手机设置将显示这一组皮肤。';
          overlay.querySelector('#host-skin-note').textContent = hostNote;
          finish('skin'); notice('已模拟保存并下发'); break;
      }
    });
    overlay.addEventListener('input', (event) => {
      const { name, value } = event.target;
      if (!sheet || !name) return;
      if (sheet.kind === 'new') startDraft[name] = value;
      if (sheet.kind === 'options') {
        sheet.draft[name] = value;
        sheet.confirmAccess = false;
        if (name === 'provider') sheet.draft.model = modelCatalog[value][0];
        if (name === 'provider' || name === 'model') {
          const choices = effortCatalog[sheet.draft.model];
          if (!choices.includes(sheet.draft.effort)) sheet.draft.effort = choices[0];
        }
        const previous = overlay.querySelector('#permission-note');
        previous.hidden = !broadAccess(sheet.draft);
        previous.textContent = '这个设置会放宽访问或审批限制。应用前请确认作用范围。';
        overlay.querySelector('[data-sheet-action="apply-options"]').textContent = '应用到当前会话';
        if (name === 'provider' || name === 'model') {
          render(); overlay.querySelector(`#sheet-field-${name} select`)?.focus();
        }
      }
      if (sheet.kind === 'host' && event.target.hasAttribute('data-host-skin')) {
        skinDraft[name] = value;
        hostNote = '有未下发的更改。';
        overlay.querySelector('#host-skin-preview').innerHTML = skinRecap(skinDraft);
        overlay.querySelector('#host-skin-note').textContent = hostNote;
      }
    });
    overlay.addEventListener('keydown', (event) => {
      if (event.key === 'Escape') { event.stopPropagation(); close(); return; }
      if (event.key !== 'Tab') return;
      const controls = [...overlay.querySelectorAll('button:not(:disabled), select, textarea, input')].filter((el) => el.getClientRects().length);
      const edge = event.shiftKey ? controls[0] : controls.at(-1);
      if (document.activeElement === edge) { event.preventDefault(); (event.shiftKey ? controls.at(-1) : controls[0]).focus(); }
    });
    return { controls, open, close, ownedAppearance, scope, row };
  };
})();
