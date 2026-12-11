/* ==========================================================================
   UnTread (ut) v0.30 Desktop Client — Direction A v8 (Quiet Editorial System)
   One focal point per view · neutral monochrome · amber = needs you, red = blocked
   v8: channel-aware Feishu card lossless sync · one-click preflight+hashlock send ·
   unified briefing/today/main-chat · dynamic liuyao project picker · sticky outbox
   actions · IME-safe sidebar filter · interactive ziwei/bazi lenses
   ========================================================================== */

(function (global) {
  'use strict';

  var Data = global.UTData;
  var state = Data.createInitialState();
  var streamTimers = [];
  var lastThreadContextKey = '';
  var activeBlobUrls = [];
  var toastTimer = null;
  var sbComposing = false;
  var cmdkComposing = false;
  var pointerDownInOutboxActions = false;

  function detectInitialDir() {
    return 'a';
  }

  function readQueryParam(key) {
    try {
      if (typeof URLSearchParams === 'function' && window.location.search) {
        return new URLSearchParams(window.location.search).get(key);
      }
      var m = new RegExp('[?&]' + key + '=([^&#]+)').exec(window.location.search || '');
      return m ? decodeURIComponent(m[1]) : null;
    } catch (_) {
      return null;
    }
  }

  function loadPersistedTheme() {
    try {
      var q = readQueryParam('theme');
      if (q === 'dark' || q === 'light') return q;
      var saved = window.localStorage.getItem('ut_v030_proto_theme');
      if (saved === 'dark' || saved === 'light') return saved;
    } catch (_) {}
    return 'light';
  }

  function savePersistedTheme(t) {
    try { window.localStorage.setItem('ut_v030_proto_theme', t); } catch (_) {}
  }

  function loadPersistedPalette() {
    try {
      var q = readQueryParam('palette');
      if (q === 'graphite' || q === 'paper') return q;
      var saved = window.localStorage.getItem('ut_v030_proto_palette');
      if (saved === 'graphite' || saved === 'paper') return saved;
    } catch (_) {}
    return 'graphite';
  }

  function savePersistedPalette(p) {
    try { window.localStorage.setItem('ut_v030_proto_palette', p); } catch (_) {}
  }

  function esc(str) {
    return String(str == null ? '' : str)
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;')
      .replace(/'/g, '&#39;');
  }

  // v6 · Quiet 16px line icons (1.5 stroke, currentColor) — replaces mixed unicode glyphs
  var ICON_PATHS = {
    today: '<circle cx="8" cy="8" r="5.25"/><path d="M8 5.25V8l1.75 1.25"/>',
    moon: '<path d="M12.75 9.6A5.25 5.25 0 0 1 6.4 3.25a5.25 5.25 0 1 0 6.35 6.35Z"/>',
    sun: '<circle cx="8" cy="8" r="2.75"/><path d="M8 1.75v1.5M8 12.75v1.5M1.75 8h1.5M12.75 8h1.5M3.6 3.6l1.05 1.05M11.35 11.35l1.05 1.05M3.6 12.4l1.05-1.05M11.35 4.65l1.05-1.05"/>',
    search: '<circle cx="7.25" cy="7.25" r="4.5"/><path d="m10.5 10.5 3 3"/>',
    plus: '<path d="M8 3.5v9M3.5 8h9"/>',
    chevron: '<path d="m6 4 4 4-4 4"/>',
    updown: '<path d="m5.5 6 2.5-2.5L10.5 6M5.5 10l2.5 2.5 2.5-2.5"/>',
    pin: '<path d="M9.75 2.75 13.25 6.25 10.5 8l-.75 3.25L4.75 6.25 8 5.5Z"/><path d="m6.75 9.25-3.5 3.5"/>',
    back: '<path d="M12.5 8h-9M7 4.5 3.5 8 7 11.5"/>',
    close: '<path d="m4.5 4.5 7 7M11.5 4.5l-7 7"/>',
    refresh: '<path d="M12.75 8a4.75 4.75 0 1 1-1.4-3.36"/><path d="M12.75 2.75v2.5h-2.5"/>',
    panel: '<rect x="2.25" y="3" width="11.5" height="10" rx="2"/><path d="M9.5 3v10"/>',
    clip: '<path d="m12.6 7.6-4.95 4.95a2.75 2.75 0 0 1-3.9-3.9L8.8 3.6a1.85 1.85 0 0 1 2.6 2.6l-4.9 4.95a.9.9 0 0 1-1.3-1.3L9.6 5.4"/>',
    send: '<path d="M8 12.75V3.5M4 7.25 8 3.25l4 4"/>',
    stop: '<rect x="4.5" y="4.5" width="7" height="7" rx="1.5" fill="currentColor" stroke="none"/>',
    play: '<path d="M5.5 4.25v7.5L11.5 8Z"/>',
    folder: '<path d="M2.5 4.75c0-.7.55-1.25 1.25-1.25H6.5l1.5 1.5h4.25c.7 0 1.25.55 1.25 1.25v5c0 .7-.55 1.25-1.25 1.25h-8.5c-.7 0-1.25-.55-1.25-1.25Z"/>',
    external: '<path d="M9.25 3.25h3.5v3.5M12.75 3.25 7.5 8.5M11 9.5v2.25c0 .55-.45 1-1 1H4.25c-.55 0-1-.45-1-1V6c0-.55.45-1 1-1H6.5"/>',
    quote: '<path d="M3.25 4.25h9.5M3.25 8h6M3.25 11.75h7.5"/>',
    arrow: '<path d="M3.5 8h9M9 4.5 12.5 8 9 11.5"/>',
    window: '<rect x="2.25" y="3" width="11.5" height="10" rx="2"/><path d="M2.25 6h11.5"/>',
    image: '<rect x="2.25" y="3" width="11.5" height="10" rx="2"/><circle cx="6" cy="6.75" r="1"/><path d="m2.75 11.5 3.5-3 2.5 2 1.75-1.5 2.75 2.5"/>',
    file: '<path d="M4.25 2.25h5l3 3v8.5H4.25Z"/><path d="M9.25 2.25v3h3M6.25 8.75h4M6.25 11h2.75"/>',
    spark: '<path d="M8 2.25l1.15 3.6 3.6 1.15-3.6 1.15L8 11.75 6.85 8.15 3.25 7l3.6-1.15Z"/><path d="M12.5 10.75v2.5M11.25 12h2.5"/>',
    chat: '<path d="M3 4.5c0-.7.55-1.25 1.25-1.25h7.5c.7 0 1.25.55 1.25 1.25v5.25c0 .7-.55 1.25-1.25 1.25H7.25L4.5 13.25V11h-.25C3.55 11 3 10.45 3 9.75Z"/>',
    lens: '<circle cx="8" cy="8" r="5.25"/><path d="M8 2.75v10.5M2.75 8h10.5" opacity=".55"/>',
    pulse: '<path d="M2 8.25h2.5l1.5-3.5 2.5 6.75 1.5-3.25H14"/>',
    filter: '<path d="M2.75 4h10.5M4.75 8h6.5M6.75 12h2.5"/>'
  };
  function ico(name, size) {
    var s = size || 16;
    return '<svg class="ico" width="' + s + '" height="' + s + '" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">' + (ICON_PATHS[name] || '') + '</svg>';
  }

  function formatMd(text, withCursor) {
    if (!text) return '';
    var lines = String(text).split('\n');
    var html = [];
    var listType = null;
    for (var i = 0; i < lines.length; i++) {
      var line = lines[i];
      var inline = esc(line)
        .replace(/`([^`]+)`/g, '<code>$1</code>')
        .replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>');
      if (/^\s*-\s+/.test(line)) {
        if (listType !== 'ul') {
          if (listType) html.push('</' + listType + '>');
          html.push('<ul>');
          listType = 'ul';
        }
        html.push('<li>' + inline.replace(/^\s*-\s+/, '') + '</li>');
      } else if (/^\s*\d+\.\s+/.test(line)) {
        if (listType !== 'ol') {
          if (listType) html.push('</' + listType + '>');
          html.push('<ol>');
          listType = 'ol';
        }
        html.push('<li>' + inline.replace(/^\s*\d+\.\s+/, '') + '</li>');
      } else {
        if (listType) { html.push('</' + listType + '>'); listType = null; }
        if (line.trim() !== '') html.push('<p>' + inline + '</p>');
      }
    }
    if (listType) html.push('</' + listType + '>');
    var out = html.join('');
    if (withCursor) {
      var cursor = '<span class="streaming-cursor"></span>';
      if (out.slice(-4) === '</p>') out = out.slice(0, -4) + cursor + '</p>';
      else if (out.slice(-10) === '</li></ul>') out = out.slice(0, -10) + cursor + '</li></ul>';
      else if (out.slice(-10) === '</li></ol>') out = out.slice(0, -10) + cursor + '</li></ol>';
      else out += cursor;
    }
    return out;
  }

  function getProject(id) {
    for (var i = 0; i < state.projects.length; i++) {
      if (state.projects[i].id === id) return state.projects[i];
    }
    return state.projects[0];
  }

  function getProjectThreads(projectId) {
    var list = [];
    for (var k in state.threads) {
      if (Object.prototype.hasOwnProperty.call(state.threads, k)) {
        if (state.threads[k].projectId === projectId) list.push(state.threads[k]);
      }
    }
    return list;
  }

  function getProjectOutbox(projectId) {
    return state.outbox.filter(function (o) { return o.projectId === projectId; });
  }

  function getOutbox(id) {
    for (var i = 0; i < state.outbox.length; i++) {
      if (state.outbox[i].id === id) return state.outbox[i];
    }
    return null;
  }

  function getPendingWaiting() {
    return state.waiting
      .filter(function (w) { return w.status === 'pending'; })
      .sort(function (a, b) { return a.priority - b.priority; });
  }

  function getWaiting(id) {
    for (var i = 0; i < state.waiting.length; i++) {
      if (state.waiting[i].id === id) return state.waiting[i];
    }
    return null;
  }

  function pendingOutboxCount(projectId) {
    return state.outbox.filter(function (o) {
      return o.projectId === projectId && o.status === 'queued_unsent';
    }).length;
  }

  function unalignedDeviceCount() {
    return state.seat.devices.filter(function (d) { return d.aligned === false; }).length;
  }

  function getReadingById(id) {
    var list = (state.divination && state.divination.readings) || [];
    for (var i = 0; i < list.length; i++) {
      if (list[i].id === id) return list[i];
    }
    return list[0] || null;
  }

  function getThreadModelLabel(thread) {
    if (!thread) return '';
    if (thread.model && Data.getModelPreset) {
      return Data.getModelPreset(thread.model).label;
    }
    return thread.agent || 'agy';
  }

  function isFeishuChannel(ob) {
    return !!(ob && /^飞书/.test(String(ob.channel || '')));
  }

  function createOutboxDraftAndNotify(opts) {
    var obId = 'ob-' + (state.outbox.length + 1) + '-' + String(Date.now()).slice(-3);
    var projId = opts.projectId !== undefined ? opts.projectId : null;
    var ob = {
      id: obId,
      projectId: projId,
      laneId: opts.laneId || null,
      identity: opts.identity || 'owner',
      channel: opts.channel || '飞书群 · 核心引擎协作群',
      target: opts.target || '相关协作者',
      title: opts.title || '待确认外发草稿',
      originalBody: opts.body || '',
      body: opts.body || '',
      version: 1,
      status: 'queued_unsent',
      preflight: null,
      format: 'text',
      versions: [],
      cites: opts.cites || [],
      createdAt: '刚刚'
    };
    state.outbox.unshift(ob);
    var wId = 'w-' + obId;
    state.waiting.unshift({
      id: wId,
      kind: ob.identity === 'owner' ? 'approval_owner' : 'outbox_bot',
      whoMove: ob.identity === 'owner' ? '等你拍板 · 底线 1（以我名义）' : '等你确认 · 机器人外发',
      priority: 1,
      projectId: ob.projectId,
      outboxId: obId,
      title: (ob.identity === 'owner' ? '以我名义发往「' : '以机器人发往「') + ob.channel + '」',
      summary: ob.title + ' · 已入发件箱待审批',
      time: '刚刚',
      status: 'pending'
    });
    state.todayItems = state.todayItems || [];
    var existsInToday = state.todayItems.some(function (ti) { return ti.outboxId === obId; });
    if (!existsInToday) {
      var projObj = ob.projectId ? getProject(ob.projectId) : null;
      var chanMeta = isFeishuChannel(ob) ? (ob.format === 'card' ? '飞书卡片' : '飞书') : (/^邮件/.test(ob.channel) ? '邮件' : ob.channel);
      state.todayItems.unshift({
        id: 'ti-' + obId,
        kind: 'outbox',
        outboxId: obId,
        projectId: ob.projectId,
        tag: ob.identity === 'owner' ? '待批外发 · 以我名义' : '待批外发 · 机器人',
        tone: 'amber',
        title: ob.title,
        meta: (projObj ? projObj.name : '未归项') + ' · ' + chanMeta + ' · SHA-256 哈希锁定',
        status: 'pending'
      });
    }
    pushToast('已生成发件箱草稿「' + ob.title + '」（queued_unsent · 待审批）', 'online');
    return { outboxId: obId, waitingId: wId };
  }

  function spawnHandoffThread(sourceThread) {
    var projId = (sourceThread && sourceThread.projectId) || state.aProjectId || 'ut-core';
    var proj = getProject(projId);
    var tid = 't-handoff-' + Date.now();
    var keyFiles = (sourceThread && sourceThread.files && sourceThread.files.length)
      ? sourceThread.files.map(function (f) { return '`' + f.path + '`'; }).join('、')
      : (proj.kind === 'non-code' ? '`contracts/星海合作备忘录-批注版.docx`' : '`crates/ut-hub/src/outbox.rs`');
    var handoffSummary = [
      '已从原线程「**' + (sourceThread ? sourceThread.title : '当前线程') + '**」完成 S21 结构化交接（新窗口 `ctx 12%`）：',
      '- **目标**：' + ((sourceThread && sourceThread.progress && sourceThread.progress.goal) || '延续当前主线收口'),
      '- **已定**：' + ((sourceThread && sourceThread.progress && sourceThread.progress.done) || '核心验证与边界已确认'),
      '- **未定**：' + ((sourceThread && sourceThread.progress && sourceThread.progress.next) || '等待最后一步确认与对外同步'),
      '- **约束**：严守 0px 细线网格、零静默外发（as: owner 必走发件箱哈希锁）、原件文件不直接覆盖',
      '- **关键文件**：' + keyFiles
    ].join('\n');

    state.threads[tid] = {
      id: tid,
      projectId: proj.id,
      title: '交接 · ' + (sourceThread ? sourceThread.title.slice(0, 14) : '新线程'),
      role: 'main',
      agent: (sourceThread && sourceThread.agent) || 'agy',
      model: (sourceThread && sourceThread.model) || 'agy:carbon-high',
      ctxPct: 12,
      status: 'idle',
      branch: proj.branch || null,
      worktree: proj.kind === 'code' ? '.ut-work/wt-handoff' : null,
      pr: (sourceThread && sourceThread.pr) || null,
      ci: (sourceThread && sourceThread.ci) || null,
      snapshotRef: 'refs/ut/snap/' + tid + '/e14/1',
      progress: {
        goal: (sourceThread && sourceThread.progress && sourceThread.progress.goal) || '延续交接任务',
        done: '已承接上文结构化交接上下文（S21）',
        next: (sourceThread && sourceThread.progress && sourceThread.progress.next) || '继续推进下一步'
      },
      artifacts: (sourceThread && sourceThread.artifacts) ? sourceThread.artifacts.slice() : [],
      files: (sourceThread && sourceThread.files) ? sourceThread.files.slice() : [],
      messages: [
        {
          id: 'm-ho-' + Date.now(),
          kind: 'assistant',
          author: getThreadModelLabel(sourceThread) + ' · S21 Handoff',
          time: '刚刚',
          text: handoffSummary
        }
      ]
    };
    proj.expanded = true;
    state.aExpandedProjects[proj.id] = true;
    state.aRoute = 'project';
    state.aProjectId = proj.id;
    state.aProjectMode = 'thread';
    state.aProjectTab = 'thread';
    state.aThreadId = tid;
    state.aInspectorMode = 'thread';
    state.aCtxMenuOpen = false;
    pushToast('已交接并开启干净新线程（ctx 12% · S21）', 'online');
    render();
    focusComposerTextarea(tid);
  }

  function openLocalFolderProject() {
    state.aOpenDirCounter = (state.aOpenDirCounter || 0) + 1;
    var samples = [
      { id: 'local-notes-draft', name: 'notes-draft', path: '~/Documents/notes-draft', desc: '无 ut-project.yaml · 即开即聊本地目录' },
      { id: 'local-q1-budget', name: 'q1-budget-docs', path: '~/Desktop/q1-budget-docs', desc: '无 ut-project.yaml · 本地文档目录' }
    ];
    var pick = samples[(state.aOpenDirCounter - 1) % samples.length];
    var existing = state.projects.filter(function (p) { return p.id === pick.id; })[0];
    if (!existing) {
      if (!getGroup('local')) {
        state.groups = state.groups || [];
        state.groups.push({ id: 'local', name: '本地目录' });
      }
      var newProj = {
        id: pick.id,
        name: pick.name,
        kind: 'non-code',
        groupId: 'local',
        domainLabel: '本地目录',
        health: 'normal',
        healthLabel: '本地已挂载',
        noYaml: true,
        short: 'ND',
        path: pick.path,
        branch: null,
        keyPeople: [],
        related: [],
        summaryLine: pick.path + ' · 本地目录即开即聊',
        channelSummary: pick.path + ' · 无 ut-project.yaml · 即开即聊',
        expanded: true,
        definition: {
          summary: '通过原生目录选择器直接挂载的本地目录（' + pick.path + '），无需配置 ut-project.yaml，随时可沉淀事件、整理文档或新开对话线程。',
          sources: '来源：本地目录 ' + pick.path + ' · 按需索引',
          updatedAt: '刚刚挂载'
        },
        verdict: {
          tone: 'normal',
          text: '目录刚刚挂载完成，尚未记录卡点或待办。你可以直接在下方输入框记一笔决定，或点击左侧线程立刻让代理整理目录内的文稿。',
          refs: []
        },
        events: [
          {
            id: 'ev-' + pick.id + '-init',
            date: '12-10',
            dayLabel: '今天',
            time: '刚刚',
            category: 'dynamic',
            title: '挂载本地目录 ' + pick.path + '（零配置即开即聊）',
            summary: '已开启只读索引，随时可批注、整理或归档。',
            source: '本机目录',
            hasChat: false,
            attribution: '通过原生文件夹选择器手动添加。',
            evidence: [{ speaker: 'UnTread 本地索引', time: '刚刚', text: '已挂载 ' + pick.path + '，检测为无 ut-project.yaml 的普通本地目录，保持原件只读安全策略。' }]
          }
        ],
        patrol: {
          updatedAt: '刚刚挂载',
          status: '本地目录',
          agent: '本机只读索引',
          sources: [{ label: '本地目录 ' + pick.path, count: 4, kind: 'folder' }],
          sections: [
            { key: 'progress', title: '态势与进展', tone: 'online', items: [{ text: '已通过 rfd 直接挂载本地目录，无需配置 ut-project.yaml 即可立即开线程干活。', cites: [] }] }
          ],
          waitingOn: [],
          decisions: []
        },
        actions: [
          { id: 'act-local-index', label: '整理目录摘要', cmd: 'ut index --dir ' + pick.path, node: 'Mac', desc: '扫描本地目录文件并产出摘要' }
        ]
      };
      state.projects.push(newProj);
      var tid = 't-' + pick.id + '-1';
      state.threads[tid] = {
        id: tid,
        projectId: pick.id,
        title: '即开即聊 · ' + pick.name,
        role: 'main',
        agent: 'agy',
        model: 'agy:neon-high',
        ctxPct: 8,
        status: 'idle',
        branch: null,
        worktree: null,
        snapshotRef: 'refs/ut/snap/' + tid + '/e14/1',
        progress: { goal: '直接在本地目录 ' + pick.path + ' 开展协作', done: '已挂载目录（无 ut-project.yaml）', next: '直接发消息即可开始' },
        artifacts: [],
        files: [],
        messages: [
          {
            id: 'm-dir-' + Date.now(),
            kind: 'assistant',
            author: 'agy · Gemini 4 Neon (High)',
            time: '刚刚',
            text: '已通过原生文件夹选择器挂载 `' + pick.path + '`（未检测到 `ut-project.yaml`，按零配置目录直接开线程）。告诉我你想怎么整理或批注里面的文件。'
          }
        ]
      };
      state.aExpandedProjects[pick.id] = true;
      state.aRoute = 'project';
      state.aProjectId = pick.id;
      state.aProjectMode = 'thread';
      state.aProjectTab = 'thread';
      state.aThreadId = tid;
      state.aInspectorOpen = false;
      pushToast('已通过 rfd 打开本地目录 ' + pick.path + ' 并开启新线程', 'online');
      render();
      focusComposerTextarea(tid);
    } else {
      existing.expanded = true;
      state.aExpandedProjects[existing.id] = true;
      state.aRoute = 'project';
      state.aProjectId = existing.id;
      state.aProjectMode = 'dossier';
      state.aInspectorOpen = false;
      pushToast('已切换至本地目录 ' + existing.path, 'accent');
      render();
    }
  }

  function getActiveDirAThread() {
    return (state.aRoute === 'today' || state.aRoute === 'main' || state.aRoute === 'reflect')
      ? state.threads['main']
      : (state.threads[state.aThreadId] || state.threads['t-core-1']);
  }

  // ---- v7 · People topology, groups, blocker tracking, activity ----
  function getPerson(id) {
    return (state.people && state.people[id]) || null;
  }

  function personByName(name) {
    var ppl = state.people || {};
    for (var k in ppl) {
      if (Object.prototype.hasOwnProperty.call(ppl, k) && String(name || '').indexOf(ppl[k].name) === 0) return ppl[k];
    }
    return null;
  }

  function personLink(id, label) {
    var p = getPerson(id);
    if (!p) return esc(label || id || '');
    var isAct = state.aInspectorOpen && state.aInspectorMode === 'person' && state.aActivePersonId === p.id;
    return '<button class="person-link' + (isAct ? ' is-active' : '') + '" data-act="open-person" data-person="' + esc(p.id) + '" title="' + esc(p.name + ' · ' + p.role + ' · 查看人物拓扑') + '">' + esc(label || p.name) + '</button>';
  }

  function linkifySpeaker(speaker) {
    var p = personByName(speaker);
    if (!p) return '<strong class="evidence-speaker">' + esc(speaker) + '</strong>';
    var rest = String(speaker).slice(p.name.length);
    return '<strong class="evidence-speaker">' + personLink(p.id) + '</strong>' + (rest ? '<span class="evidence-speaker-role">' + esc(rest) + '</span>' : '');
  }

  function getGroup(id) {
    return (state.groups || []).filter(function (g) { return g.id === id; })[0] || null;
  }

  function getOpenBlockers(proj) {
    return (proj.events || []).filter(function (ev) {
      return ev.category === 'blocker' && ev.blockerStatus !== 'resolved';
    });
  }

  function respCls(resp) {
    if (!resp) return 'is-promised';
    return resp.state === 'none' ? 'is-none' : (resp.state === 'acked' ? 'is-acked' : 'is-promised');
  }

  function renderBlockerLine(ev, opts) {
    opts = opts || {};
    if (!ev || ev.category !== 'blocker') return '';
    var resp = ev.response;
    var watcher = getPerson(ev.watcher);
    var parts = [];
    if (opts.withTitle) parts.push('<span class="blk-name">' + esc(ev.short || ev.title) + '</span>');
    if (resp) parts.push('<span class="blk-resp ' + respCls(resp) + '"><span class="blk-resp-dot"></span>' + esc(resp.label) + '</span>');
    if (ev.assignee) parts.push('<span class="blk-who"><span class="blk-k">指派</span>' + personLink(ev.assignee) + '</span>');
    if (ev.watcher) parts.push('<span class="blk-who"><span class="blk-k">盯办</span>' + personLink(ev.watcher) + '</span>');
    var nudge = '';
    if (watcher && opts.nudge !== false && ev.blockerStatus !== 'resolved') {
      nudge = ev.nudgeOutboxId && getOutbox(ev.nudgeOutboxId)
        ? '<button class="blk-nudge is-done" data-act="open-outbox-inspector" data-outbox="' + esc(ev.nudgeOutboxId) + '">已起草提醒 ›</button>'
        : '<button class="blk-nudge" data-act="nudge-watcher" data-event="' + esc(ev.id) + '" title="在活页起草一条提醒 ' + esc(watcher.name) + ' 盯进的私聊">提醒' + esc(watcher.name) + '盯进</button>';
    }
    return '<span class="blk-line' + (opts.compact ? ' is-compact' : '') + '">' + parts.join('<span class="blk-sep">·</span>') + (nudge ? '<span class="blk-sep">·</span>' + nudge : '') + '</span>';
  }

  function nudgeWatcher(eventId) {
    var found = findEventById(eventId);
    if (!found) return;
    var ev = found.event;
    var proj = found.project;
    var w = getPerson(ev.watcher);
    var a = getPerson(ev.assignee);
    if (!w) return;
    if (ev.nudgeOutboxId && getOutbox(ev.nudgeOutboxId)) {
      openOutboxInInspector(ev.nudgeOutboxId);
      return;
    }
    var respText = ev.response ? ev.response.label.replace(/\s*·\s*/g, ' ') : '还没有明确进展';
    var res = createOutboxDraftAndNotify({
      projectId: proj ? proj.id : null,
      laneId: null,
      identity: 'owner',
      channel: '飞书私聊 · ' + w.name,
      target: w.name + '（' + w.role + '）',
      title: '提醒' + w.name + '盯进：' + (ev.short || ev.title.slice(0, 12)),
      body: w.name + '，' + (proj ? proj.name + '的' : '') + '「' + (ev.short || ev.title) + '」这件事' + (a ? a.name + '那边' : '') + '目前' + respText + '，麻烦你帮忙盯一下，今晚 21:00 前给我一个明确结论（能否按时解决、需不需要我出面）。',
      cites: [(ev.source || '项目事件') + ' · ' + ev.date + ' ' + (ev.time || '')]
    });
    ev.nudgeOutboxId = res.outboxId;
    openOutboxInInspector(res.outboxId);
  }

  function getRunningThreads() {
    var out = [];
    for (var k in state.threads) {
      if (Object.prototype.hasOwnProperty.call(state.threads, k)) {
        var th = state.threads[k];
        if ((th.status === 'running' || th.status === 'review') && th.projectId) out.push(th);
      }
    }
    out.sort(function (a, b) {
      return (a.status === 'running' ? 0 : 1) - (b.status === 'running' ? 0 : 1);
    });
    return out;
  }

  function projectNeedsAttention(p) {
    return p.health === 'red' || p.health === 'amber';
  }

  function projectHasToday(p) {
    return (p.events || []).some(function (ev) { return ev.date === '12-10'; });
  }

  function projectIsActive(p) {
    if (projectNeedsAttention(p)) return true;
    return getProjectThreads(p.id).some(function (t) { return t.status === 'running' || t.status === 'review'; });
  }

  var V7_WEEK = ['12-04', '12-05', '12-06', '12-07', '12-08', '12-09', '12-10'];
  var V7_WEEK_LABEL = { '12-04': '周五', '12-05': '周六', '12-06': '周日', '12-07': '周一', '12-08': '周二', '12-09': '周三', '12-10': '今天' };

  function projectActivity7(p) {
    return V7_WEEK.map(function (d) {
      var items = (p.events || []).filter(function (ev) { return ev.date === d; });
      var tone = '';
      items.forEach(function (ev) {
        if (ev.category === 'blocker' && ev.blockerStatus === 'unresolved') tone = 'red';
        else if (ev.category === 'blocker' && ev.blockerStatus === 'waiting' && tone !== 'red') tone = 'amber';
      });
      return { date: d, items: items, tone: tone, level: Math.min(items.length, 4) };
    });
  }

  function getProjectReadings(pid) {
    return ((state.divination && state.divination.readings) || []).filter(function (r) { return r.projectId === pid; });
  }

  // Character-level LCS diff (drafts are short, so O(n·m) is fine)
  function charDiffHtml(a, b) {
    a = String(a || ''); b = String(b || '');
    var n = a.length, m = b.length;
    if (n * m > 360000) return '<del>' + esc(a) + '</del><ins>' + esc(b) + '</ins>';
    var dp = [];
    for (var i = 0; i <= n; i++) { dp.push(new Uint16Array(m + 1)); }
    for (var x = n - 1; x >= 0; x--) {
      for (var y = m - 1; y >= 0; y--) {
        dp[x][y] = a[x] === b[y] ? dp[x + 1][y + 1] + 1 : Math.max(dp[x + 1][y], dp[x][y + 1]);
      }
    }
    var out = [], cur = '', kind = '';
    function push(k, ch) {
      if (k !== kind) { flush(); kind = k; }
      cur += ch;
    }
    function flush() {
      if (!cur) return;
      out.push(kind === 'del' ? '<del>' + esc(cur) + '</del>' : (kind === 'ins' ? '<ins>' + esc(cur) + '</ins>' : esc(cur)));
      cur = '';
    }
    var p = 0, q = 0;
    while (p < n && q < m) {
      if (a[p] === b[q]) { push('eq', a[p]); p++; q++; }
      else if (dp[p + 1][q] >= dp[p][q + 1]) { push('del', a[p]); p++; }
      else { push('ins', b[q]); q++; }
    }
    while (p < n) { push('del', a[p]); p++; }
    while (q < m) { push('ins', b[q]); q++; }
    flush();
    return out.join('').replace(/\n/g, '<br>');
  }

  function appendClosingClause(text, clause) {
    var trimmed = String(text || '').replace(/\s+$/, '');
    if (!trimmed) return clause;
    var lines = trimmed.split('\n');
    var lastLine = lines[lines.length - 1] || '';
    if (/^\s*(?:[-*+]|\d+\.)\s+/.test(lastLine)) {
      return trimmed + '\n\n' + clause;
    }
    if (/[。！？；…）》」]$/.test(trimmed)) {
      return trimmed + clause;
    }
    return trimmed + '。' + clause;
  }

  // Deterministic offline "AI revision" used by the prototype (preserves Markdown lists & paragraphs)
  function reviseDraftText(text, instr) {
    var t = String(text || '').replace(/\r\n/g, '\n');
    var ins = String(instr || '');
    var did = false;
    if (/简短|精简|短一点|压缩/.test(ins)) {
      var lines = t.split('\n').map(function (ln) {
        if (!ln.trim()) return '';
        var listMatch = /^(\s*(?:[-*+]|\d+\.)\s+)(.*)$/.exec(ln);
        if (listMatch) {
          var item = listMatch[2]
            .replace(/（[^）]{0,40}）/g, '')
            .replace(/，?具体[^，。；]*[，。；]/g, '，')
            .replace(/回退完成后/g, '回退后')
            .replace(/明天白天/g, '明天')
            .replace(/不在现场/g, '不现场')
            .replace(/，便于我们排期/g, '')
            .replace(/[ \t]+/g, ' ')
            .trim();
          return listMatch[1] + item;
        }
        var para = ln
          .replace(/（[^）]{0,40}）/g, '')
          .replace(/，?具体[^，。；]*[，。；]/g, '')
          .replace(/已看完，附件标了 5 处具体修改。/, '已看完。')
          .replace(/确保明早/g, '保明早')
          .replace(/，便于我们排期/g, '')
          .replace(/[ \t]+/g, ' ')
          .trim();
        var sents = para.split(/(?<=[。；！？])/).filter(Boolean);
        if (sents.length > 2) para = sents.slice(0, Math.max(2, Math.ceil(sents.length * 0.6))).join('');
        return para;
      });
      t = lines.join('\n').replace(/\n{3,}/g, '\n\n');
      did = true;
    }
    if (/委婉|缓和|客气|温和|语气/.test(ins)) {
      t = t.replace(/不走/g, '暂不考虑').replace(/需按/g, '希望能按').replace(/必须/g, '希望').replace(/上限是/g, '能接受的上限是');
      if (!/辛苦/.test(t)) t = t.replace(/^([^，,\n*#\-]{1,8})[，,]/, '$1，辛苦了，');
      if (!/随时/.test(t)) t = appendClosingClause(t, '如有顾虑也欢迎随时电话细聊。');
      did = true;
    }
    if (/截止|周五|期限|deadline/i.test(ins)) {
      if (!/周五/.test(t)) t = appendClosingClause(t, '烦请周五（12-12）18:00 前答复，便于我们排期。');
      did = true;
    }
    if (!did) {
      t = appendClosingClause(t, '（已按「' + ins.slice(0, 18) + '」调整措辞）');
    }
    return t.replace(/。。/g, '。');
  }

  function applyCardFieldRevision(fields, instr) {
    var next = (fields || []).map(function (f) { return [f[0], f[1]]; });
    if (/截止|周五|期限|deadline/i.test(instr)) {
      var has = next.some(function (f) { return /截止|时限|答复/.test(f[0]); });
      if (has) {
        next = next.map(function (f) {
          return /截止|时限|答复/.test(f[0]) && String(f[1]).indexOf('逾期自动升级') === -1
            ? [f[0], f[1] + '（逾期自动升级至盯办人）']
            : f;
        });
      } else {
        next.push(['截止', '周五 12-12 18:00']);
      }
    }
    if (/简短|精简|短一点|压缩/.test(instr) && next.length > 4) {
      var kept = next.slice(0, 3);
      var dlField = next.slice(3).filter(function (f) { return /截止|时限|答复/.test(f[0]); })[0];
      kept.push(dlField || next[3]);
      next = kept;
    }
    return next;
  }

  function reviseCard(card, instr) {
    var c = JSON.parse(JSON.stringify(card));
    c.md = reviseDraftText(c.md, instr);
    c.fields = applyCardFieldRevision(c.fields, instr);
    return c;
  }

  function parseCardFromPlain(text, baseCard) {
    var c = JSON.parse(JSON.stringify(baseCard));
    var raw = String(text || '').replace(/\r\n/g, '\n');
    var lines = raw.split('\n');
    var headMatch = /^【([^】]+)】(?:\s+(.*))?$/.exec(lines[0] || '');
    if (!headMatch) {
      c.md = raw;
      return c;
    }
    c.header = headMatch[1].trim();
    c.tag = (headMatch[2] || '').trim();
    var idx = 1;
    var parsedFields = [];
    while (idx < lines.length) {
      var ln = lines[idx];
      if (!ln.trim()) { idx++; break; }
      if (/^\s*(?:[-*+]|\d+\.|\*\*)/.test(ln)) break;
      var kv = /^([^：\n]{1,12})：(.*)$/.exec(ln);
      if (kv) {
        parsedFields.push([kv[1].trim(), kv[2].trim()]);
        idx++;
      } else {
        break;
      }
    }
    if (parsedFields.length) c.fields = parsedFields;
    c.md = lines.slice(idx).join('\n');
    return c;
  }

  // ---- Dir A v4 Narrative Dossier & Timeline Helpers ----
  function isTodayItemPending(item) {
    if (!item || item.status !== 'pending') return false;
    if (item.kind === 'outbox') {
      var ob = getOutbox(item.outboxId);
      return !!(ob && ob.status === 'queued_unsent');
    }
    if (item.kind === 'rule') {
      var w = getWaiting(item.waitingId);
      return !!(w && w.status === 'pending');
    }
    return true;
  }

  function getPendingTodayItems() {
    return (state.todayItems || []).filter(isTodayItemPending);
  }

  function findEventById(eventId) {
    if (!eventId) return null;
    for (var i = 0; i < state.projects.length; i++) {
      var p = state.projects[i];
      var evs = p.events || [];
      for (var j = 0; j < evs.length; j++) {
        if (evs[j].id === eventId) return { event: evs[j], project: p };
      }
    }
    var misc = state.miscEvents || [];
    for (var k = 0; k < misc.length; k++) {
      if (misc[k].id === eventId) return { event: misc[k], project: null };
    }
    return null;
  }

  function findAnyArtifactById(artifactId) {
    if (!artifactId) return null;
    for (var tk in state.threads) {
      if (Object.prototype.hasOwnProperty.call(state.threads, tk)) {
        var th = state.threads[tk];
        var arts = th.artifacts || [];
        for (var i = 0; i < arts.length; i++) {
          if (arts[i].id === artifactId) return { artifact: arts[i], thread: th };
        }
      }
    }
    return null;
  }

  function eventCategoryMeta(ev) {
    var cat = ev.category || 'dynamic';
    if (cat === 'decision') return { label: '决定', cls: 'is-decision', statusLabel: '', statusCls: '' };
    if (cat === 'progress') return { label: '推进', cls: 'is-progress', statusLabel: '', statusCls: '' };
    if (cat === 'artifact') return { label: '产出', cls: 'is-artifact', statusLabel: '', statusCls: '' };
    if (cat === 'lens') return { label: '参看', cls: 'is-lens', statusLabel: '', statusCls: '' };
    if (cat === 'review') return { label: '复盘', cls: 'is-review', statusLabel: '', statusCls: '' };
    if (cat === 'blocker') {
      var bs = ev.blockerStatus || 'unresolved';
      if (bs === 'resolved') return { label: '卡点', cls: 'is-blocker is-resolved', statusLabel: '已消解', statusCls: 'is-resolved' };
      if (bs === 'waiting') return { label: '卡点', cls: 'is-blocker', statusLabel: '等对方', statusCls: 'is-waiting' };
      return { label: '卡点', cls: 'is-blocker is-unresolved', statusLabel: '未解决', statusCls: 'is-unresolved' };
    }
    return { label: '动态', cls: 'is-dynamic', statusLabel: '', statusCls: '' };
  }

  function formatMenthaDate(dateStr) {
    var m = /^(\d{1,2})-(\d{1,2})$/.exec(String(dateStr || '').trim());
    if (!m) return String(dateStr || '');
    return parseInt(m[1], 10) + '月' + parseInt(m[2], 10) + '日';
  }

  function groupEventsByDate(events) {
    var groups = [];
    var map = {};
    (events || []).forEach(function (ev) {
      var key = ev.date || '12-10';
      if (!map[key]) {
        map[key] = { date: key, dayLabel: ev.dayLabel || '', items: [] };
        groups.push(map[key]);
      }
      map[key].items.push(ev);
    });
    return groups;
  }

  function openEventInInspector(eventId) {
    var found = findEventById(eventId);
    if (!found) return;
    var ev = found.event;
    state.aActiveEventId = ev.id;
    state.aInspectorOpen = true;
    if (ev.category === 'artifact' && ev.artifactId) {
      state.aInspectorMode = 'artifact';
      state.aActiveArtifactId = ev.artifactId;
    } else {
      state.aInspectorMode = 'event';
    }
    render();
  }

  function openArtifactInInspector(artifactId, stepIdx) {
    var found = findAnyArtifactById(artifactId);
    if (!found) return;
    state.aInspectorOpen = true;
    state.aInspectorMode = 'artifact';
    state.aActiveArtifactId = artifactId;
    if (stepIdx !== undefined && stepIdx !== null && stepIdx !== '') {
      state.aShotIndex = Number(stepIdx) || 0;
      if (state.aShotMode === 'compare') state.aShotMode = 'single';
    }
    render();
  }

  function openOutboxInInspector(outboxId) {
    var ob = getOutbox(outboxId);
    if (!ob) return;
    state.aInspectorOpen = true;
    state.aInspectorMode = 'outbox';
    state.aActiveOutboxId = ob.id;
    render();
  }

  function openWaitingInInspector(waitingId) {
    var w = getWaiting(waitingId);
    if (!w) return;
    if (w.outboxId) {
      openOutboxInInspector(w.outboxId);
      return;
    }
    state.aInspectorOpen = true;
    state.aInspectorMode = 'waiting';
    state.aActiveWaitingId = w.id;
    render();
  }

  function draftReplyFromEvent(eventId) {
    var found = findEventById(eventId);
    if (!found) return;
    var ev = found.event;
    var proj = found.project;
    if (ev.draftedOutboxId && getOutbox(ev.draftedOutboxId)) {
      openOutboxInInspector(ev.draftedOutboxId);
      return;
    }
    // Check if an existing pending outbox matches this project & preset title
    if (ev.draftPreset) {
      for (var i = 0; i < state.outbox.length; i++) {
        var ex = state.outbox[i];
        if (ex.status === 'queued_unsent' && ex.title === ev.draftPreset.title) {
          ev.draftedOutboxId = ex.id;
          openOutboxInInspector(ex.id);
          return;
        }
      }
    }
    var preset = ev.draftPreset || {
      identity: 'owner',
      channel: ev.channel || ev.source || '飞书群',
      target: ev.source || '相关协作者',
      title: '回复：' + ev.title.slice(0, 22),
      body: '关于「' + ev.title + '」，我这边确认了进展和边界，按以下口径同步：'
    };
    var res = createOutboxDraftAndNotify({
      projectId: proj ? proj.id : null,
      laneId: ev.threadId || null,
      identity: preset.identity || 'owner',
      channel: preset.channel,
      target: preset.target,
      title: preset.title,
      body: preset.body,
      cites: [(ev.source || '外部事件') + ' · ' + ev.date + ' ' + (ev.time || '')]
    });
    ev.draftedOutboxId = res.outboxId;
    openOutboxInInspector(res.outboxId);
  }

  function spawnThreadFromEvent(eventId) {
    var found = findEventById(eventId);
    if (!found) return;
    var ev = found.event;
    var proj = found.project || getProject(state.aProjectId) || state.projects[0];
    var tid = 't-ev-' + Date.now().toString(36);
    var evQuote = (ev.evidence || []).map(function (m) {
      return '> **' + m.speaker + '**（' + m.time + '）：' + m.text;
    }).join('\n');
    var logBlock = ev.logExcerpt ? '\n\n```text\n' + ev.logExcerpt + '\n```' : '';
    var shortTitle = ev.title.length > 18 ? ev.title.slice(0, 18) + '…' : ev.title;
    state.threads[tid] = {
      id: tid,
      projectId: proj.id,
      title: shortTitle,
      role: 'main',
      agent: state.seat.mode === 'fallback' ? 'claude-agent-acp' : 'agy',
      model: state.seat.mode === 'fallback' ? 'claude:opus-5.5' : 'agy:carbon-high',
      ctxPct: 14,
      status: 'idle',
      branch: proj.branch || null,
      worktree: proj.kind === 'code' ? '.ut-work/wt-' + tid.slice(-4) : null,
      snapshotRef: 'refs/ut/snap/' + tid + '/e' + state.seat.epoch + '/1',
      progress: {
        goal: '跟进事件：' + ev.title,
        done: '已完整带入原始出处与巡检归因上下文',
        next: '制定应对方案、起草回复或产出执行文档'
      },
      artifacts: [],
      files: [],
      messages: [
        {
          id: 'm-ev-' + Date.now(),
          kind: 'assistant',
          author: 'UnTread · 事件线程就绪',
          time: '刚刚',
          text: '已围绕 **' + ev.date + ' · ' + ev.title + '**（来源：' + (ev.source || '外部事件') + '）开启独立跟进线程，原文已带入：\n\n' + (evQuote || '> ' + (ev.summary || ev.title)) + logBlock + '\n\n需要我直接帮你拟定对外回复草稿、拆解排查步骤，还是生成一份对比文档？'
        }
      ]
    };
    ev.hasChat = true;
    ev.threadId = tid;
    proj.expanded = true;
    state.aExpandedProjects[proj.id] = true;
    state.aRoute = 'project';
    state.aProjectId = proj.id;
    state.aProjectMode = 'thread';
    state.aProjectTab = 'thread';
    state.aThreadId = tid;
    state.aInspectorOpen = false;
    state.aInspectorMode = 'thread';
    pushToast('已就该事件在「' + proj.name + '」新开跟进线程', 'online');
    render();
    focusComposerTextarea(tid);
  }

  function getThreadArtifacts(thread) {
    return (thread && thread.artifacts) ? thread.artifacts : [];
  }

  function findArtifactById(thread, artifactId) {
    var list = getThreadArtifacts(thread);
    for (var i = 0; i < list.length; i++) {
      if (list[i].id === artifactId) return list[i];
    }
    return null;
  }

  function getResolvedActiveArtifact(thread) {
    var list = getThreadArtifacts(thread);
    if (!list.length) return null;
    var filtered = filterArtifacts(list, state.aArtifactFilter);
    var pool = filtered.length ? filtered : list;
    for (var i = 0; i < pool.length; i++) {
      if (pool[i].id === state.aActiveArtifactId) return pool[i];
    }
    return pool[0];
  }

  function filterArtifacts(list, filterKey) {
    if (!filterKey || filterKey === 'all') return list;
    return list.filter(function (a) { return a.kind === filterKey; });
  }

  function getDiffTotals(thread) {
    var files = (thread && thread.files) ? thread.files : [];
    var added = 0;
    var removed = 0;
    for (var i = 0; i < files.length; i++) {
      added += files[i].added || 0;
      removed += files[i].removed || 0;
    }
    return { count: files.length, added: added, removed: removed };
  }

  function pushToast(text, tone) {
    var id = 't-' + Date.now() + '-' + Math.random().toString(16).slice(2, 6);
    if (toastTimer) {
      clearTimeout(toastTimer);
      toastTimer = null;
    }
    state.toasts = [{ id: id, text: text, tone: tone || 'accent' }];
    renderToasts();
    toastTimer = setTimeout(function () {
      state.toasts = state.toasts.filter(function (t) { return t.id !== id; });
      toastTimer = null;
      renderToasts();
    }, 2400);
  }

  function renderToasts() {
    var rack = document.getElementById('toast-rack');
    if (!rack) return;
    var latest = state.toasts.length ? [state.toasts[state.toasts.length - 1]] : [];
    rack.innerHTML = latest.map(function (t) {
      var dotCls = t.tone === 'online' ? 'dot-online' : (t.tone === 'pending' ? 'dot-pending' : (t.tone === 'danger' ? 'dot-danger' : 'dot-accent'));
      return '<div class="toast-item"><span class="dot ' + dotCls + '"></span><span>' + esc(t.text) + '</span></div>';
    }).join('');
  }

  function computeOutboxHash(ob) {
    var payload = ob.format === 'card' && ob.card ? 'card:' + JSON.stringify(ob.card) : String(ob.body || '');
    var preimage = [
      'outbox_preimage_v2',
      String(ob.channel || ''),
      String(ob.target || ''),
      String(ob.title || ''),
      String(ob.identity || ''),
      'v' + ob.version,
      payload
    ].join('|');
    return Data.sha256Hex(preimage).slice(0, 16);
  }

  function runOutboxPreflight(ob) {
    if (!ob) return { ok: false, reason: '预检失败：草稿不存在' };
    var isCard = ob.format === 'card' && !!ob.card;
    var mainBody = isCard ? String(ob.card.md || '').trim() : String(ob.body || '').trim();
    if (!mainBody) {
      return { ok: false, reason: '预检失败：外发正文不能为空' };
    }
    if (!String(ob.target || '').trim()) {
      return { ok: false, reason: '预检失败：发送目标不能为空' };
    }
    var scanText = [
      String(ob.title || ''),
      String(ob.target || ''),
      String(ob.body || ''),
      isCard ? JSON.stringify(ob.card) : ''
    ].join('\n');
    var leak = /(?:^|[^a-zA-Z0-9_])((?:ou|oc|om)_[a-zA-Z0-9_-]{3,})/.exec(scanText);
    if (leak) {
      return { ok: false, reason: '预检拦截：检测到内部 ID（' + leak[1] + '），禁止外发' };
    }
    return { ok: true, hash: computeOutboxHash(ob), time: '刚刚' };
  }

  function threadHasD22Warning(thread) {
    return thread.role === 'triage' && (thread.agent === 'agy' || thread.agent === 'pi-acp');
  }


  function artifactGlyph(kind) {
    if (kind === 'html') return ico('window', 14);
    if (kind === 'screenshots') return ico('image', 14);
    if (kind === 'briefing') return ico('sun', 14);
    return ico('file', 14);
  }

  function addComposerRef(threadId, refObj) {
    if (!state.composerRefs[threadId]) state.composerRefs[threadId] = [];
    var exists = state.composerRefs[threadId].some(function (r) {
      return r.label === refObj.label;
    });
    if (!exists) {
      state.composerRefs[threadId].push(refObj);
    }
  }

  function focusComposerTextarea(threadId) {
    setTimeout(function () {
      var ta = document.querySelector('[data-composer-lane="' + threadId + '"]');
      if (ta) {
        ta.focus();
        ta.setSelectionRange(ta.value.length, ta.value.length);
      }
    }, 20);
  }

  function openHtmlInNewTab(artifact) {
    if (!artifact || !artifact.html) return;
    try {
      var blob = new Blob([artifact.html], { type: 'text/html;charset=utf-8' });
      var url = URL.createObjectURL(blob);
      activeBlobUrls.push(url);
      window.open(url, '_blank', 'noopener');
      pushToast('已在新标签页打开完整独立网页 ' + artifact.name, 'online');
    } catch (_) {
      pushToast('无法创建新标签页，请检查浏览器弹窗权限', 'pending');
    }
  }

  function copyTextToClipboard(text, label) {
    if (navigator.clipboard && navigator.clipboard.writeText) {
      navigator.clipboard.writeText(text).then(function () {
        pushToast('已复制 ' + label + ' 全文到剪贴板', 'online');
      }, function () {
        fallbackCopy(text, label);
      });
    } else {
      fallbackCopy(text, label);
    }
  }

  function fallbackCopy(text, label) {
    try {
      var ta = document.createElement('textarea');
      ta.value = text;
      ta.style.position = 'fixed';
      ta.style.opacity = '0';
      document.body.appendChild(ta);
      ta.select();
      document.execCommand('copy');
      document.body.removeChild(ta);
      pushToast('已复制 ' + label + ' 全文到剪贴板', 'online');
    } catch (_) {
      pushToast('复制失败，请手动选中文本复制', 'pending');
    }
  }

  // ==========================================================================
  // Shared Components
  // ==========================================================================

  function renderThemeIconBtn() {
    var tip = state.theme === 'light' ? '切换为夜间模式' : '切换为日间模式';
    return '<button class="icon-btn" data-act="toggle-theme" title="' + tip + '" aria-label="' + tip + '">' + ico(state.theme === 'light' ? 'moon' : 'sun') + '</button>';
  }

  function renderSeatFooter(inline) {
    var isFb = state.seat.mode === 'fallback';
    var unaligned = unalignedDeviceCount();
    var title = isFb ? 'VPS 兜底中' : 'Mac 主席位';
    var dot = isFb ? '<span class="dot dot-pending dot-pulse"></span>' : '<span class="dot dot-online"></span>';
    var sub = isFb
      ? 'claude 接手 · 2 个文件等 Mac'
      : 'agy 在线' + (unaligned > 0 ? ' · ' + unaligned + ' 台设备待更新' : ' · 设备已对齐');

    if (inline) {
      return (
        '<button class="quiet-btn" data-act="open-seat" title="查看席位、节点探针与配对设备">' +
          dot +
          '<span class="mono" style="font-size:11.5px;color:var(--ink-primary);">' + esc(title) + '</span>' +
          (unaligned > 0 ? '<span class="mono" style="font-size:10.5px;color:var(--status-pending-ink);">· 待更新</span>' : '') +
        '</button>'
      );
    }

    return (
      '<button class="seat-footer-row' + (isFb ? ' is-fallback' : '') + '" data-act="open-seat" title="席位、节点探针与配对设备（E2E · epoch ' + state.seat.epoch + '）">' +
        dot +
        '<div class="seat-cap-main">' +
          '<div class="seat-cap-title">' + esc(title) + '</div>' +
          '<div class="seat-cap-sub nums">' + esc(sub) + '</div>' +
        '</div>' +
        '<span class="seat-cap-chevron">' + ico('updown', 14) + '</span>' +
      '</button>'
    );
  }

  function renderDiffView(file, mode, compact) {
    if (!file) {
      return '<div style="padding:18px 16px;color:var(--ink-tertiary);font-family:var(--font-mono);font-size:11.5px;">当前线程尚无代码变更</div>';
    }
    var head = (
      '<div class="diff-file-head">' +
        '<span style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap;">' + esc(file.path) + '</span>' +
        '<span class="nums" style="display:flex;gap:7px;flex-shrink:0;">' +
          '<span class="diff-stat-add">+' + file.added + '</span>' +
          '<span class="diff-stat-del">-' + file.removed + '</span>' +
        '</span>' +
      '</div>'
    );

    if (mode === 'split' && !compact) {
      var leftLines = [];
      var rightLines = [];
      file.hunks.forEach(function (h) {
        if (h.type === 'hunk') {
          leftLines.push('<div class="diff-line is-hunk">' + esc(h.text) + '</div>');
          rightLines.push('<div class="diff-line is-hunk"> </div>');
        } else if (h.type === 'del') {
          leftLines.push('<div class="diff-line is-del"><span class="diff-ln">' + h.ln + '</span><span>' + esc(h.text) + '</span></div>');
          rightLines.push('<div class="diff-line"><span class="diff-ln"> </span><span> </span></div>');
        } else if (h.type === 'add') {
          leftLines.push('<div class="diff-line"><span class="diff-ln"> </span><span> </span></div>');
          rightLines.push('<div class="diff-line is-add"><span class="diff-ln">' + h.ln + '</span><span>' + esc(h.text) + '</span></div>');
        } else {
          leftLines.push('<div class="diff-line"><span class="diff-ln">' + h.ln + '</span><span>' + esc(h.text) + '</span></div>');
          rightLines.push('<div class="diff-line"><span class="diff-ln">' + h.ln + '</span><span>' + esc(h.text) + '</span></div>');
        }
      });
      return '<div class="diff-flush">' + head + '<div class="diff-split-grid"><div class="diff-split-col">' + leftLines.join('') + '</div><div class="diff-split-col">' + rightLines.join('') + '</div></div></div>';
    }

    var unified = file.hunks.map(function (h) {
      if (h.type === 'hunk') return '<div class="diff-line is-hunk">' + esc(h.text) + '</div>';
      var cls = h.type === 'add' ? ' is-add' : (h.type === 'del' ? ' is-del' : '');
      return '<div class="diff-line' + cls + '"><span class="diff-ln">' + (h.ln || '') + '</span><span>' + esc(h.text) + '</span></div>';
    }).join('');
    return '<div class="diff-flush">' + head + '<div class="diff-lines">' + unified + '</div></div>';
  }

  function renderThreadMessages(thread, opts) {
    opts = opts || {};
    var showInlineDiff = !!opts.inlineDiff;
    var activeArt = state.dir === 'a' && state.aInspectorOpen && state.aInspectorTab === 'artifacts'
      ? getResolvedActiveArtifact(thread)
      : null;
    var html = [];

    if (thread.fallbackRange) {
      html.push(
        '<div class="rule-notice is-pending">' +
          '<div style="display:flex;align-items:center;justify-content:space-between;gap:10px;flex-wrap:wrap;">' +
            '<span class="meta-inline"><strong>包含 VPS 兜底产出</strong><span class="meta-sep">·</span><span>' + esc(thread.fallbackRange) + '</span></span>' +
            '<span class="meta-inline"><span class="dot dot-online"></span>agy 已完成 D23 复核</span>' +
          '</div>' +
          '<span style="color:var(--ink-secondary);font-size:12px;">Mac 离线期间由 VPS claude-agent-acp 接手并推远端，Mac 恢复后自动复核并生成结论卡。</span>' +
        '</div>'
      );
    }

    if (threadHasD22Warning(thread)) {
      html.push(
        '<div class="rule-notice is-pending">' +
          '<div style="display:flex;align-items:center;justify-content:space-between;gap:10px;flex-wrap:wrap;">' +
            '<span class="meta-owner-lock"><span class="dot dot-pending"></span>D22 · 此角色原生工具未关</span>' +
            '<button class="quiet-btn" data-act="switch-thread-agent" data-thread="' + thread.id + '" data-agent="claude-agent-acp">切回 claude-agent-acp 关工具 →</button>' +
          '</div>' +
          '<span style="color:var(--ink-secondary);font-size:12px;">轻活角色 <code class="mono">' + esc(thread.role) + '</code> 当前指派给 <code class="mono">' + esc(thread.agent) + '</code>，原生工具无法关闭，按 D22 带工具运行并显式标示。</span>' +
        '</div>'
      );
    }

    thread.messages.forEach(function (m) {
      if (m.kind === 'user') {
        var refTags = '';
        if (m.refs && m.refs.length) {
          refTags = '<div class="msg-user-refs">' + m.refs.map(function (r) {
            return (
              '<button class="msg-user-ref-tag" data-act="focus-artifact" data-artifact="' + esc(r.artifactId || '') + '"' +
                (r.stepIdx != null ? ' data-step="' + r.stepIdx + '"' : '') + '>' +
                '<span>' + esc(r.label) + '</span>' +
              '</button>'
            );
          }).join('') + '</div>';
        }
        html.push(
          '<div class="msg-row is-user">' +
            refTags +
            '<div class="msg-user-pill">' + esc(m.text) + '</div>' +
            '<span class="msg-meta nums">' + esc(m.time || '刚刚') + (m.interject ? ' · 轮中插话' : '') + '</span>' +
          '</div>'
        );
      } else if (m.kind === 'notice') {
        html.push(
          '<div class="msg-notice-trace">' +
            '<span>' + esc(m.text) + '</span>' +
            '<span class="nums" style="flex-shrink:0;">' + esc(m.time || '') + '</span>' +
          '</div>'
        );
      } else {
        var toolsHtml = '';
        if (m.tools && m.tools.length) {
          toolsHtml = '<div class="tool-trace-list">' + m.tools.map(function (tc) {
            var expanded = !!state.expandedTools[tc.id];
            var matchedFile = null;
            if (tc.file && thread.files) {
              for (var fi = 0; fi < thread.files.length; fi++) {
                if (thread.files[fi].path === tc.file) matchedFile = thread.files[fi];
              }
            }
            var shotStripHtml = '';
            if (tc.screenshotArtifactId) {
              var shotArt = findArtifactById(thread, tc.screenshotArtifactId);
              if (shotArt && shotArt.shots && shotArt.shots.length) {
                var isShotArtActive = activeArt && activeArt.id === shotArt.id;
                shotStripHtml = (
                  '<div class="inline-shot-strip">' +
                    shotArt.shots.map(function (sh, sIdx) {
                      var isCurStep = isShotArtActive && state.aShotIndex === sIdx;
                      return (
                        '<button class="inline-shot-card' + (isCurStep ? ' is-active' : '') + '" data-act="focus-artifact" data-artifact="' + esc(shotArt.id) + '" data-step="' + sIdx + '" title="点击在右侧活页检视 Step ' + sh.step + ' · ' + esc(sh.title) + '">' +
                          '<div class="inline-shot-thumb">' + sh.svg + '</div>' +
                          '<div class="inline-shot-cap">' +
                            '<strong>#' + sh.step + ' ' + esc(sh.shortTitle) + '</strong>' +
                            '<span>' + esc(sh.time) + '</span>' +
                          '</div>' +
                        '</button>'
                      );
                    }).join('') +
                  '</div>'
                );
              }
            }

            return (
              '<div class="tool-trace-item">' +
                '<button class="tool-trace-head" data-act="toggle-tool" data-tool="' + tc.id + '">' +
                  '<div class="tool-trace-left">' +
                    '<span class="tool-trace-caret">' + (expanded ? '▾' : '▸') + '</span>' +
                    '<span class="tool-trace-name">' + esc(tc.name) + '</span>' +
                    '<span class="tool-trace-sum">' + esc(tc.summary) + '</span>' +
                  '</div>' +
                  '<span class="tool-trace-badge nums">' + esc(tc.badge) + '</span>' +
                '</button>' +
                shotStripHtml +
                (expanded ? (
                  '<div class="tool-trace-body">' +
                    '<div><span class="section-label">input</span><pre class="tool-code-pre">' + esc(tc.input) + '</pre></div>' +
                    '<div><span class="section-label">output</span><pre class="tool-code-pre">' + esc(tc.output) + '</pre></div>' +
                    (matchedFile && showInlineDiff ? renderDiffView(matchedFile, 'unified', true) : '') +
                    (tc.file && !showInlineDiff ? (
                      '<div>' +
                        '<button class="cite-link" data-act="inspect-file" data-file="' + esc(tc.file) + '">在右侧「变更」查看 ' + esc(tc.file) + ' →</button>' +
                      '</div>'
                    ) : '') +
                  '</div>'
                ) : '') +
              '</div>'
            );
          }).join('') + '</div>';
        }

        // Seamless Unboxed Inline Artifact Anchors
        var anchorsHtml = '';
        if (m.artifactAnchors && m.artifactAnchors.length) {
          anchorsHtml = '<div class="inline-artifact-list">' + m.artifactAnchors.map(function (anc) {
            var art = findArtifactById(thread, anc.artifactId);
            var isViewing = activeArt && activeArt.id === anc.artifactId;
            var glyph = artifactGlyph(art ? art.kind : 'html');
            return (
              '<button class="inline-artifact-row' + (isViewing ? ' is-active' : '') + '" data-act="focus-artifact" data-artifact="' + esc(anc.artifactId) + '">' +
                '<span class="inline-artifact-left">' +
                  '<span class="inline-artifact-glyph">' + glyph + '</span>' +
                  '<span class="inline-artifact-name">' + esc(anc.label) + '</span>' +
                  '<span class="meta-sep">·</span>' +
                  '<span class="inline-artifact-meta">' + esc(anc.meta) + '</span>' +
                '</span>' +
                '<span class="inline-artifact-cta">' + (isViewing ? '预览中' : '在活页打开') + '</span>' +
              '</button>'
            );
          }).join('') + '</div>';
        }

        html.push(
          '<div class="msg-row">' +
            '<div class="msg-assistant">' +
              '<div class="msg-meta">' +
                '<span class="msg-author">' + esc(m.author || thread.agent) + '</span>' +
                '<span class="meta-sep">·</span>' +
                '<span class="nums">' + esc(m.time || '') + '</span>' +
                (m.streaming && thread.status === 'running' ? '<span class="meta-inline"><span class="dot dot-online dot-pulse"></span>streaming</span>' : '') +
              '</div>' +
              toolsHtml +
              '<div class="msg-body">' + formatMd(m.text, !!(m.streaming && thread.status === 'running')) + '</div>' +
              anchorsHtml +
            '</div>' +
          '</div>'
        );
      }
    });

    return html.join('');
  }

  // 1-Line Collapsible Live Step Focus Bar (above floating composer)
  function renderLiveStepBar(thread) {
    if (!thread || !thread.steps || !thread.steps.length) return '';
    var steps = thread.steps;
    var activeIdx = -1;
    var doneCount = 0;
    for (var i = 0; i < steps.length; i++) {
      if (steps[i].status === 'done') doneCount++;
      if (steps[i].status === 'in_progress' && activeIdx === -1) activeIdx = i;
    }
    var curStep = activeIdx >= 0 ? steps[activeIdx] : steps[steps.length - 1];
    var stepNum = activeIdx >= 0 ? (activeIdx + 1) : doneCount;
    var isExp = !!state.aStepBarExpanded;

    return (
      '<div class="live-step-dock">' +
        '<button class="live-step-bar" data-act="toggle-step-bar">' +
          '<span class="live-step-bar-left">' +
            '<span class="dot ' + (activeIdx >= 0 ? 'dot-online dot-pulse' : 'dot-online') + '"></span>' +
            '<span class="live-step-bar-text">' +
              (activeIdx >= 0
                ? '正在执行 ' + stepNum + '/' + steps.length + '：' + esc(curStep.title) + (curStep.dur ? ' (' + esc(curStep.dur) + ')' : '')
                : '已完成 ' + doneCount + '/' + steps.length + ' 步') +
            '</span>' +
          '</span>' +
          '<span style="color:var(--ink-tertiary);flex-shrink:0;">[' + (isExp ? '收起 ' + steps.length + ' 步 ▴' : '展开 ' + steps.length + ' 步 ▾') + ']</span>' +
        '</button>' +
        (isExp ? (
          '<div class="live-step-list">' +
            steps.map(function (st, idx) {
              var glyph = st.status === 'done' ? '✓' : (st.status === 'in_progress' ? '●' : '○');
              var cls = st.status === 'done' ? ' is-done' : (st.status === 'in_progress' ? ' is-in-progress' : '');
              return (
                '<div class="live-step-row' + cls + '">' +
                  '<span><span class="mono" style="margin-right:7px;">' + glyph + '</span>' + (idx + 1) + '. ' + esc(st.title) + '</span>' +
                  '<span class="mono nums" style="font-size:10.5px;color:var(--ink-tertiary);">' + esc(st.dur || (st.status === 'pending' ? '待执行' : '')) + '</span>' +
                '</div>'
              );
            }).join('') +
          '</div>'
        ) : '') +
      '</div>'
    );
  }

  // Floating Liquid Glass Composer Capsule (Model+Effort, Attachments, Context+Handoff)
  function renderFloatingComposer(thread) {
    var draft = state.composerDrafts[thread.id] || '';
    var refs = state.composerRefs[thread.id] || [];
    var isRunning = thread.status === 'running';
    var isPaused = thread.status === 'paused';
    var d22 = threadHasD22Warning(thread);
    var curModel = thread.model || (thread.agent === 'claude-agent-acp' ? 'claude:opus-5.5' : 'agy:carbon-high');
    var ctxPct = thread.ctxPct != null ? thread.ctxPct : 42;
    var ctxWarn = ctxPct >= 70;

    var modelGroupsHtml = (Data.MODEL_PRESETS || []).map(function (grp) {
      return (
        '<optgroup label="' + esc(grp.group) + '">' +
          grp.items.map(function (opt) {
            return '<option value="' + esc(opt.id) + '"' + (curModel === opt.id ? ' selected' : '') + '>' + esc(opt.label) + '</option>';
          }).join('') +
        '</optgroup>'
      );
    }).join('');

    var refsHtml = '';
    if (refs.length) {
      refsHtml = (
        '<div class="composer-refs">' +
          refs.map(function (r, idx) {
            var isFile = r.kind === 'image' || r.kind === 'file';
            var thumb = r.kind === 'image' ? '<span class="attach-thumb">▣</span>' : (r.kind === 'file' ? '<span class="attach-thumb">❖</span>' : '');
            return (
              '<span class="composer-ref-chip">' +
                '<button class="composer-ref-jump" data-act="' + (isFile ? 'noop-attach' : 'focus-artifact') + '" data-artifact="' + esc(r.artifactId || '') + '"' +
                  (r.stepIdx != null ? ' data-step="' + r.stepIdx + '"' : '') + ' title="' + (isFile ? '已附加到本条消息' : '点击在右侧活页定位') + '">' +
                  thumb +
                  '<span>' + esc(r.label) + '</span>' +
                '</button>' +
                '<button class="composer-ref-remove" data-act="remove-ref" data-thread="' + thread.id + '" data-idx="' + idx + '" title="移除">×</button>' +
              '</span>'
            );
          }).join('') +
        '</div>'
      );
    }

    var rightButtons = isRunning
      ? '<button class="quiet-btn is-danger" data-act="stop-thread" data-thread="' + thread.id + '" title="停止本轮">' + ico('stop', 14) + '<span>停止</span></button>' +
        '<button class="send-btn is-wide" data-act="send-composer" data-thread="' + thread.id + '" title="插话送达当前轮 (⌘Enter)">' + ico('send', 14) + '<span>插话</span></button>'
      : (isPaused
          ? '<button class="quiet-btn" data-act="resume-thread" data-thread="' + thread.id + '">' + ico('play', 14) + '<span>继续本轮</span></button>'
          : '<button class="quiet-btn is-ghost" data-act="sim-stream" data-thread="' + thread.id + '" title="演示一轮流式 Markdown + 工具调用">演示</button>') +
        '<button class="send-btn" data-act="send-composer" data-thread="' + thread.id + '" title="发送 (⌘Enter)" aria-label="发送">' + ico('send') + '</button>';

    var ctxPopoverHtml = state.aCtxMenuOpen ? (
      '<div class="ctx-popover glass-dialog">' +
        '<div class="ctx-pop-head">' +
          '<span>上下文占用</span>' +
          '<strong class="nums">' + ctxPct + '% · ~' + Math.round(ctxPct * 2) + 'k / 200k</strong>' +
        '</div>' +
        '<div class="ctx-meter-track"><div class="ctx-meter-fill' + (ctxWarn ? ' is-warn' : '') + '" style="width:' + ctxPct + '%;"></div></div>' +
        '<div class="ctx-pop-actions">' +
          '<button class="menu-item" data-act="compact-thread" data-thread="' + thread.id + '"><span>压缩当前上下文</span><span class="menu-hint">/compact</span></button>' +
          '<button class="menu-item" data-act="handoff-thread" data-thread="' + thread.id + '"><span>交接到新线程</span><span class="menu-hint">Handoff</span></button>' +
        '</div>' +
      '</div>'
    ) : '';

    var ring = 'background:conic-gradient(currentColor ' + Math.round(ctxPct * 3.6) + 'deg, var(--stroke-base) 0);';

    return (
      '<div class="glass-composer">' +
        refsHtml +
        '<textarea class="composer-input" rows="1" data-composer-lane="' + thread.id + '" placeholder="' +
          (refs.length
            ? '针对引用的产物继续说…'
            : (isRunning ? '正在执行本轮，输入可直接插话…' : '给 ' + getThreadModelLabel(thread) + ' 发消息…')) +
        '">' + esc(draft) + '</textarea>' +
        '<div class="composer-bar">' +
          '<div class="composer-left">' +
            '<button class="icon-btn" data-act="attach-mock" data-thread="' + thread.id + '" title="添加文件，或 ⌘V 粘贴截图" aria-label="添加附件">' + ico('clip') + '</button>' +
            '<label class="model-pill" title="切换模型与思考档位（额度用尽时一键无缝切）">' +
              '<select class="agent-select" data-act="select-model" data-thread="' + thread.id + '">' + modelGroupsHtml + '</select>' +
              '<span class="model-pill-chev">' + ico('updown', 12) + '</span>' +
            '</label>' +
            '<div class="ctx-wrap">' +
              '<button class="ctx-btn nums' + (ctxWarn ? ' is-warn' : '') + (state.aCtxMenuOpen ? ' is-active' : '') + '" data-act="toggle-ctx-menu" title="上下文占用 · /compact 压缩 · Handoff 交接"><span class="ctx-ring" style="' + ring + '"></span>' + ctxPct + '%</button>' +
              ctxPopoverHtml +
            '</div>' +
            (d22 ? '<span class="meta-owner-lock" title="D22 · 此角色原生工具未关"><span class="dot dot-pending"></span>D22</span>' : '') +
          '</div>' +
          '<div class="composer-right">' + rightButtons + '</div>' +
        '</div>' +
      '</div>'
    );
  }

  // ② Project Tracking Editorial Document (态势 + 谁欠谁跟进表 + 已拍板决定)

  // v7 · Feishu interactive-card preview (what the recipient will actually see)
  function renderFeishuCard(ob) {
    var c = ob.card || {};
    return (
      '<div class="fs-card-frame">' +
        '<div class="fs-card-caption"><span>飞书卡片预览</span><span class="meta-dot">·</span><span>收件人看到的样子</span></div>' +
        '<div class="fs-card tone-' + esc(c.tone || 'blue') + '" data-fs-card="' + esc(ob.id) + '">' +
          '<div class="fs-card-head">' +
            '<span class="fs-card-title">' + esc(c.header || ob.title) + '</span>' +
            (c.tag ? '<span class="fs-card-tag">' + esc(c.tag) + '</span>' : '') +
          '</div>' +
          '<div class="fs-card-body">' +
            ((c.fields && c.fields.length) ? (
              '<div class="fs-fields">' +
                c.fields.map(function (f) {
                  return '<div class="fs-field"><div class="fs-field-k">' + esc(f[0]) + '</div><div class="fs-field-v">' + esc(f[1]) + '</div></div>';
                }).join('') +
              '</div>'
            ) : '') +
            '<div class="fs-md" data-fs-md="' + esc(ob.id) + '">' + formatMd(c.md || '') + '</div>' +
            ((c.actions && c.actions.length) ? (
              '<div class="fs-divider"></div>' +
              '<div class="fs-actions">' +
                c.actions.map(function (a) {
                  return '<span class="fs-btn' + (a.primary ? ' is-primary' : '') + '">' + esc(a.label) + '</span>';
                }).join('') +
              '</div>'
            ) : '') +
            (c.note ? '<div class="fs-note">' + esc(c.note) + '</div>' : '') +
          '</div>' +
        '</div>' +
      '</div>'
    );
  }

  function outboxPlain(ob) {
    return ob.format === 'card' && ob.card ? Data.cardToPlain(ob.card) : (ob.body || '');
  }

  function outboxDiffBase(ob) {
    var v = (ob.versions || [])[ob.versions.length - 1];
    if (v) return { label: 'v' + v.version + ' → v' + ob.version, text: v.format === 'card' && v.card ? Data.cardToPlain(v.card) : v.body };
    var orig = ob.format === 'card' && ob.originalCard ? Data.cardToPlain(ob.originalCard) : ob.originalBody;
    return { label: '原稿 → 当前稿', text: orig };
  }

  function renderOutboxBand(ob, opts) {
    opts = opts || {};
    var hash = computeOutboxHash(ob);
    var isOwner = ob.identity === 'owner';
    var isSent = ob.status === 'sent';
    var isRejected = ob.status === 'rejected';
    var isPending = !isSent && !isRejected;
    var isCard = isFeishuChannel(ob) && ob.format === 'card' && !!ob.card;
    var allowFeishuCard = isFeishuChannel(ob);
    var channelFormatLabel = /^邮件/.test(ob.channel) ? '邮件正文' : (/GitHub|GitLab/i.test(ob.channel) ? '评论正文' : (isCard ? '飞书卡片' : '纯文本'));
    var base = outboxDiffBase(ob);
    var curPlain = outboxPlain(ob);
    var canDiff = base.text != null && base.text !== curPlain;
    var showDiff = canDiff && (!!state.obRevDiff[ob.id] || !!state.editingOutboxDiff[ob.id]);
    var isDirty = (ob.versions && ob.versions.length) || ob.body !== ob.originalBody || (isCard && ob.originalCard && JSON.stringify(ob.card) !== JSON.stringify(ob.originalCard));
    var revPending = !!state.obRevPending[ob.id];
    var revDraft = state.obRevDrafts[ob.id] || '';
    var cardEdit = !!state.obCardEdit[ob.id];

    var statusText = isSent ? '已发出 · 审计已封存' : (isRejected ? '已退回' : '待批 · 未发出');
    var toneCls = isSent ? ' is-sent' : (isRejected ? ' is-rejected' : (isOwner ? ' is-owner' : ' is-bot'));

    var verLine = (
      '<span class="ob-ver-line nums">' +
        '<span data-outbox-ver="' + ob.id + '">v' + ob.version + '</span>' +
        (ob.lastRevNote ? '<span class="meta-dot">·</span><span class="ob-ver-note">按「' + esc(ob.lastRevNote) + '」改写</span>' : '') +
        (canDiff ? '<button class="text-link is-weak ob-diff-toggle' + (showDiff ? ' is-on' : '') + '" data-act="toggle-ob-diff" data-outbox="' + ob.id + '" title="对照上一版改动">' + (showDiff ? '收起对比' : '改稿对比') + '</button>' : '') +
        ((ob.versions && ob.versions.length && isPending) ? '<button class="text-link is-weak" data-act="ob-undo-rev" data-outbox="' + ob.id + '" title="撤回到上一版">撤回</button>' : '') +
      '</span>'
    );

    var paperHtml = isCard ? (
      '<div class="ob-paper is-card">' +
        renderFeishuCard(ob) +
        (isPending ? (
          '<div class="ob-card-edit-row">' +
            '<button class="text-link is-weak" data-act="ob-card-edit" data-outbox="' + ob.id + '">' + (cardEdit ? '收起正文编辑' : '编辑卡片正文') + '</button>' +
          '</div>' +
          (cardEdit ? '<textarea class="outbox-editor is-card-md" data-ob-card-md="' + ob.id + '">' + esc(ob.card.md || '') + '</textarea>' : '')
        ) : '') +
        '<div class="hash-meta-line">' +
          '<span class="ob-hash" title="改稿后自动重算哈希；点击发出时自动完成预检与哈希锁校验">' +
            '<span class="dot ' + (ob.preflight ? 'dot-online' : 'dot-muted') + '" data-outbox-dot="' + ob.id + '"></span>' +
            'sha256 <code class="nums" data-outbox-hash="' + ob.id + '">' + hash + '</code>' +
          '</span>' +
          '<span>卡片 JSON 参与哈希</span>' +
        '</div>' +
      '</div>'
    ) : (
      '<div class="ob-paper">' +
        '<textarea class="outbox-editor" data-outbox-input="' + ob.id + '" ' + (isPending ? '' : 'disabled') + '>' + esc(ob.body) + '</textarea>' +
        '<div class="hash-meta-line">' +
          '<span class="ob-hash" title="改稿后自动重算哈希；点击发出时自动完成预检与哈希锁校验">' +
            '<span class="dot ' + (ob.preflight ? 'dot-online' : 'dot-muted') + '" data-outbox-dot="' + ob.id + '"></span>' +
            'sha256 <code class="nums" data-outbox-hash="' + ob.id + '">' + hash + '</code>' +
          '</span>' +
          '<span>改稿后自动重算</span>' +
        '</div>' +
      '</div>'
    );

    var aiHtml = isPending ? (
      '<div class="ob-ai' + (revPending ? ' is-pending' : '') + '">' +
        '<div class="ob-ai-row">' +
          '<span class="ob-ai-mark">' + ico('spark', 14) + '</span>' +
          (revPending
            ? '<span class="ob-ai-thinking">AI 正在改稿<span class="ob-ai-dots"><i></i><i></i><i></i></span></span>'
            : '<input type="text" class="ob-ai-input" data-ob-rev="' + ob.id + '" placeholder="让 AI 帮我改稿：例如 语气再缓和一点，补上周五前答复…" value="' + esc(revDraft) + '">') +
          '<button class="ob-ai-send" data-act="ob-revise" data-outbox="' + ob.id + '" title="让 AI 改稿 (Enter)" aria-label="让 AI 改稿"' + (revPending ? ' disabled' : '') + '>' + ico('send', 13) + '</button>' +
        '</div>' +
        '<div class="ob-ai-chips">' +
          ['更简短', '更委婉', '补截止日'].map(function (c) {
            return '<button class="ob-ai-chip" data-act="ob-revise" data-outbox="' + ob.id + '" data-instr="' + c + '"' + (revPending ? ' disabled' : '') + '>' + c + '</button>';
          }).join('') +
          '<span class="ob-ai-hint">改稿后版本 +1 并重算哈希；发出时自动预检</span>' +
        '</div>' +
      '</div>'
    ) : '';

    return (
      '<article class="band-item ob-letter' + toneCls + (opts.compact ? ' is-compact' : '') + '" data-outbox-card="' + ob.id + '">' +
        '<header class="ob-head">' +
          '<div class="ob-eyebrow">' +
            '<span class="ob-identity"><span class="dot ' + (isSent ? 'dot-online' : (isRejected ? 'dot-danger' : (isOwner ? 'dot-pending' : 'dot-muted'))) + '"></span>' + (isOwner ? '以我名义' : '以机器人名义') + '</span>' +
            '<span class="meta-dot">·</span><span>' + esc(ob.channel) + '</span>' +
            '<span class="meta-dot">·</span><span title="' + (isSent ? 'sent' : (isRejected ? 'rejected' : 'queued_unsent')) + '">' + statusText + '</span>' +
          '</div>' +
          '<h4 class="ob-title">' + esc(ob.title) + '</h4>' +
          '<div class="ob-to">致 ' + esc(ob.target) + '<span class="meta-dot">·</span>' + esc(ob.createdAt) + '</div>' +
        '</header>' +

        '<div class="ob-format-row">' +
          (isPending && allowFeishuCard ? (
            '<div class="mentha-segmented ob-format-seg" role="group" aria-label="外发格式">' +
              '<button class="mentha-seg-btn' + (!isCard ? ' is-active' : '') + '" data-act="ob-set-format" data-outbox="' + ob.id + '" data-format="text">纯文本</button>' +
              '<button class="mentha-seg-btn' + (isCard ? ' is-active' : '') + '" data-act="ob-set-format" data-outbox="' + ob.id + '" data-format="card">飞书卡片</button>' +
            '</div>'
          ) : '<span class="faint-meta">' + esc(channelFormatLabel) + '</span>') +
          verLine +
        '</div>' +

        (showDiff ? (
          '<div class="ob-revdiff">' +
            '<div class="ob-revdiff-head"><span class="section-label">改稿对比 · ' + esc(base.label) + '</span><span class="ob-revdiff-legend"><del>删</del><ins>增</ins></span></div>' +
            '<div class="ob-revdiff-body">' + charDiffHtml(base.text, curPlain) + '</div>' +
          '</div>'
        ) : '') +

        paperHtml +
        aiHtml +

        (ob.preflight ? (
          '<div class="ob-preflight" data-outbox-preflight="' + ob.id + '">' +
            '<span class="ob-preflight-ok">预检通过</span>' +
            '<span>Dry-run ' + esc(ob.preflight.time) + ' · 渠道鉴权有效 · ' + (isCard ? '卡片 schema 与无内部 ID 校验通过' : '正文非空且无内部 ID') + ' · 已锁定 <code class="mono">' + esc(ob.preflight.hash) + '</code></span>' +
          '</div>'
        ) : '') +

        (ob.cites && ob.cites.length ? (
          '<div class="provenance-row">' +
            '<span class="provenance-label">出处</span>' +
            ob.cites.map(function (c) {
              return '<button class="cite-link" data-act="open-cite" data-cite="' + esc(c) + '">' + esc(c) + '</button>';
            }).join('') +
          '</div>'
        ) : '') +

        (!opts.compact ? '<p class="ob-footnote">对外草稿默认停在发件箱；改稿后自动重算哈希；点击发出时自动完成预检与哈希锁校验，绝不静默代发。</p>' : '') +

        (isPending ? (
          '<div class="ob-actions">' +
            '<div class="ob-actions-meta">' +
              '<span class="ob-lock-pill">' +
                '<span class="dot ' + (ob.preflight ? 'dot-online' : 'dot-muted') + '" data-outbox-dot="' + ob.id + '"></span>' +
                '<span>哈希锁 <code class="nums" data-outbox-hash-short="' + ob.id + '">' + hash.slice(0, 8) + '</code></span>' +
              '</span>' +
              '<span class="ob-lock-note">点击发出自动完成预检与校验 (A)</span>' +
            '</div>' +
            '<div class="ob-actions-bar">' +
              '<button class="glass-pill-btn is-primary ob-send-btn" data-act="approve-outbox" data-outbox="' + ob.id + '" data-hash="' + hash + '" title="点击即完成预检与哈希锁校验并发出 (A)">' + ico('send', 14) + '<span>' + (isOwner ? '以我名义发出' : '以机器人名义发出') + '</span></button>' +
              '<div class="ob-secondary">' +
                '<button class="quiet-btn" data-act="preflight-outbox" data-outbox="' + ob.id + '" title="提前试跑一次 dry-run 预检">预检</button>' +
                '<button class="quiet-btn" data-act="reset-outbox" data-outbox="' + ob.id + '" data-outbox-reset="' + ob.id + '"' + (isDirty ? '' : ' hidden') + '>重置</button>' +
                '<button class="quiet-btn is-danger" data-act="reject-outbox" data-outbox="' + ob.id + '" title="退回 (R)">退回</button>' +
              '</div>' +
            '</div>' +
          '</div>'
        ) : (
          '<div class="ob-after">' + (isSent ? '已锁定 sha256 ' + esc(ob.sealedHash || hash) + ' 发出，' : '') + '结果已作为 passive 事件记回发起线程，不额外空转一轮 agent。</div>'
        )) +
      '</article>'
    );
  }

  function renderWaitingDetail(w, opts) {
    opts = opts || {};
    if (!w) {
      return (
        '<div class="band-item" style="padding:48px 28px;align-items:center;text-align:center;">' +
          '<span class="meta-inline"><span class="dot dot-online"></span>等你队列已清零</span>' +
          '<h3 style="font-size:16px;font-weight:600;">此刻没有需要你拍板的事</h3>' +
          '<p style="color:var(--ink-secondary);font-size:13px;">所有外发审批、询问卡、D23 复核与设备版本均已对齐。</p>' +
        '</div>'
      );
    }

    if (w.kind === 'approval_owner' || w.kind === 'outbox_bot') {
      var ob = getOutbox(w.outboxId);
      if (ob) return renderOutboxBand(ob, opts);
    }

    if (w.kind === 'ask') {
      var resolved = w.status !== 'pending';
      return (
        '<article class="band-item">' +
          '<div style="display:flex;align-items:center;justify-content:space-between;gap:8px;flex-wrap:wrap;">' +
            '<span class="meta-inline"><span class="dot dot-pending"></span>看一眼 · 阻塞询问卡<span class="meta-sep">·</span>' + esc(w.projectId) + '</span>' +
            '<span class="meta-inline nums" style="color:var(--ink-tertiary);">' + esc(w.time) + '</span>' +
          '</div>' +
          '<h3 style="font-size:16px;font-weight:600;letter-spacing:-0.015em;">' + esc(w.title) + '</h3>' +
          '<div class="rule-notice" style="font-size:13.5px;line-height:1.65;color:var(--ink-primary);">' + esc(w.question) + '</div>' +
          '<div class="provenance-row">' +
            w.cites.map(function (c) {
              return '<button class="cite-link" data-act="open-cite" data-cite="' + esc(c) + '">' + esc(c) + ' ↗</button>';
            }).join('') +
          '</div>' +
          (!resolved ? (
            '<div style="display:flex;flex-direction:column;gap:12px;padding-top:4px;">' +
              '<div class="glass-btn-group" style="align-self:flex-start;">' +
                w.options.map(function (opt, idx) {
                  return '<button class="glass-btn' + (idx === 0 ? ' is-primary' : '') + '" data-act="answer-ask" data-waiting="' + w.id + '" data-answer="' + esc(opt) + '">' + esc(opt) + '</button>';
                }).join('') +
              '</div>' +
              '<div style="display:flex;align-items:center;gap:10px;">' +
                '<input type="text" class="outbox-editor" style="min-height:32px;height:32px;padding:4px 10px;resize:none;" data-ask-input="' + w.id + '" placeholder="或者输入自定义答复直接回传线程继续执行…" value="' + esc(w.replyText || '') + '">' +
                '<button class="glass-pill-btn is-sm" data-act="answer-ask-custom" data-waiting="' + w.id + '">回传继续</button>' +
              '</div>' +
            '</div>'
          ) : '<span class="meta-inline"><span class="dot dot-online"></span>已答复并唤醒线程继续执行</span>') +
        '</article>'
      );
    }

    if (w.kind === 'd23_review') {
      var done = w.status !== 'pending';
      return (
        '<article class="band-item">' +
          '<div style="display:flex;align-items:center;justify-content:space-between;gap:8px;flex-wrap:wrap;">' +
            '<span class="meta-inline"><span class="dot dot-accent"></span>D23 · 兜底回来复核结论<span class="meta-sep">·</span>' + esc(w.range) + '<span class="meta-sep">·</span>' + esc(w.stats) + '</span>' +
            '<span class="meta-inline nums" style="color:var(--ink-tertiary);">' + esc(w.time) + '</span>' +
          '</div>' +
          '<h3 style="font-size:16px;font-weight:600;letter-spacing:-0.015em;">' + esc(w.title) + '</h3>' +
          '<div class="kv-strip">' +
            '<div class="kv-cell"><span class="section-label">兜底产出方</span><strong style="font-size:13px;">' + esc(w.executor) + '</strong></div>' +
            '<div class="kv-cell"><span class="section-label">回来复核方</span><strong style="font-size:13px;">' + esc(w.reviewer) + '</strong></div>' +
          '</div>' +
          '<div style="font-size:13.5px;line-height:1.65;"><strong>复核结论：</strong>' + esc(w.verdict) + '</div>' +
          '<div class="rule-notice is-pending">' +
            '<strong style="font-size:12.5px;">复核期间改了这些文件（D23 工作区前后比对）</strong>' +
            '<ul style="margin:2px 0 2px 16px;list-style:disc;">' +
              w.auditFiles.map(function (f) { return '<li class="mono" style="font-size:12px;">' + esc(f) + '</li>'; }).join('') +
            '</ul>' +
            '<span style="font-size:12px;color:var(--ink-secondary);">' + esc(w.auditNote) + '</span>' +
          '</div>' +
          '<div class="provenance-row">' +
            w.cites.map(function (c) {
              return '<button class="cite-link" data-act="open-cite" data-cite="' + esc(c) + '">' + esc(c) + ' ↗</button>';
            }).join('') +
          '</div>' +
          (!done ? (
            '<div style="display:flex;align-items:center;justify-content:space-between;gap:10px;padding-top:4px;">' +
              '<button class="quiet-btn" data-act="jump-thread" data-thread="' + w.laneId + '">查看线程与变更 →</button>' +
              '<button class="glass-pill-btn is-primary" data-act="ack-waiting" data-waiting="' + w.id + '">✓ 收下复核结论 (A)</button>' +
            '</div>'
          ) : '<span class="meta-inline"><span class="dot dot-online"></span>已收下复核结论</span>') +
        '</article>'
      );
    }

    if (w.kind === 'rule_candidate') {
      var ruleResolved = w.status !== 'pending';
      return (
        '<article class="band-item">' +
          '<div style="display:flex;align-items:center;justify-content:space-between;gap:8px;flex-wrap:wrap;">' +
            '<span class="meta-inline"><span class="dot dot-accent"></span>S28 · 长期规则候选卡</span>' +
            '<span class="meta-inline nums" style="color:var(--ink-tertiary);">' + esc(w.time) + '</span>' +
          '</div>' +
          '<h3 style="font-size:16px;font-weight:600;letter-spacing:-0.015em;">' + esc(w.title) + '</h3>' +
          '<div class="rule-notice is-online" style="font-size:13px;line-height:1.65;color:var(--ink-primary);">' +
            '<strong>拟写入规则：</strong>' + esc(w.ruleText) +
            '<div class="mono" style="font-size:11px;color:var(--ink-tertiary);margin-top:4px;">落点：' + esc(w.targetFile) + '</div>' +
          '</div>' +
          '<div style="display:flex;flex-direction:column;gap:5px;">' +
            '<span class="section-label">提炼证据（来自你近两天真实纠正）</span>' +
            w.evidence.map(function (ev) {
              return '<div style="font-size:12.5px;color:var(--ink-secondary);padding-left:10px;border-left:1px solid var(--rail);">' + esc(ev) + '</div>';
            }).join('') +
          '</div>' +
          (!ruleResolved ? (
            '<div style="display:flex;align-items:center;justify-content:space-between;gap:10px;padding-top:6px;">' +
              '<button class="glass-pill-btn is-sm" data-act="ignore-rule" data-waiting="' + w.id + '">忽略</button>' +
              '<button class="glass-pill-btn is-primary" data-act="accept-rule" data-waiting="' + w.id + '">✓ 收进长期规则 (A)</button>' +
            '</div>'
          ) : '<span class="meta-inline"><span class="dot dot-online"></span>' + (w.status === 'ignored' ? '已忽略此条候选规则' : '已收进长期规则并同步用户级 UT 管理段') + '</span>') +
        '</article>'
      );
    }

    if (w.kind === 'version_stale') {
      var aligned = w.status !== 'pending';
      return (
        '<article class="band-item">' +
          '<div style="display:flex;align-items:center;justify-content:space-between;gap:8px;flex-wrap:wrap;">' +
            '<span class="meta-inline"><span class="dot dot-pending"></span>§4.4 · 还没装上<span class="meta-sep">·</span>' + esc(w.fixCommit) + '</span>' +
            '<span class="meta-inline nums" style="color:var(--ink-tertiary);">' + esc(w.time) + '</span>' +
          '</div>' +
          '<h3 style="font-size:16px;font-weight:600;letter-spacing:-0.015em;">' + esc(w.title) + '</h3>' +
          '<p style="font-size:13px;color:var(--ink-secondary);">' + esc(w.fixTitle) + ' — 只有你正在用的设备报出包含该提交的版本才算交付，未装上前持续留在「等你」。</p>' +
          '<div class="kv-strip">' +
            '<div class="kv-cell"><span class="section-label">VPS 常驻主已部署</span><span class="mono" style="font-weight:600;color:var(--status-online);">' + esc(w.hubVersion) + '</span></div>' +
            '<div class="kv-cell"><span class="section-label">' + esc(w.deviceName) + ' 当前版本</span><span class="mono" style="font-weight:600;color:' + (aligned ? 'var(--status-online)' : 'var(--status-pending-ink)') + ';">' + esc(aligned ? w.hubVersion : w.deviceVersion) + '</span></div>' +
          '</div>' +
          (!aligned ? (
            '<div style="display:flex;align-items:center;justify-content:space-between;gap:10px;padding-top:4px;">' +
              '<button class="quiet-btn" data-act="open-seat" data-tab="pairing">查看所有设备版本 →</button>' +
              '<button class="glass-pill-btn is-primary" data-act="apply-update" data-waiting="' + w.id + '">↻ 触发 nsh-updater 升级对齐 (A)</button>' +
            '</div>'
          ) : '<span class="meta-inline"><span class="dot dot-online"></span>设备已上报 ' + esc(w.hubVersion) + '，修复已正式交付</span>') +
        '</article>'
      );
    }

    return '';
  }

  // ==========================================================================
  // Right-Hand Artifact-Primary Stage (活页) Renderers
  // 1. Live HTML Browser Viewport (<iframe srcdoc>, fluid / 1280 / 390)
  // 2. Process Screenshots Filmstrip + Before/After Split Curtain + 100% Raw
  // 3. Unboxed Markdown / Spec Deliverable Viewer
  // ==========================================================================

  function renderHtmlArtifactViewer(art, thread) {
    var lens = state.aHtmlLens;
    var srcdocAttr = esc(art.html);
    var viewportHtml = '';

    if (lens === 'desktop1280') {
      viewportHtml = (
        '<div class="webview-viewport is-desktop" id="webview-viewport">' +
          '<div class="webview-desktop-stage" id="webview-desktop-stage">' +
            '<iframe id="artifact-iframe" data-nonce="' + state.aIframeNonce + '" sandbox="allow-scripts" title="' + esc(art.name) + '" srcdoc="' + srcdocAttr + '"></iframe>' +
          '</div>' +
        '</div>'
      );
    } else if (lens === 'mobile390') {
      viewportHtml = (
        '<div class="webview-viewport is-mobile" id="webview-viewport">' +
          '<div class="webview-mobile-bezel">' +
            '<div class="webview-mobile-notch">390 × 844 · WKWebView Mobile Viewport</div>' +
            '<iframe id="artifact-iframe" data-nonce="' + state.aIframeNonce + '" sandbox="allow-scripts" title="' + esc(art.name) + '" srcdoc="' + srcdocAttr + '"></iframe>' +
          '</div>' +
        '</div>'
      );
    } else {
      viewportHtml = (
        '<div class="webview-viewport is-fluid" id="webview-viewport">' +
          '<iframe class="webview-frame" id="artifact-iframe" data-nonce="' + state.aIframeNonce + '" sandbox="allow-scripts" title="' + esc(art.name) + '" srcdoc="' + srcdocAttr + '"></iframe>' +
        '</div>'
      );
    }

    return (
      '<div class="mentha-frame">' +
        '<div class="mentha-frame-caption">' +
          '<div class="stage-toolbar-left">' +
            '<button class="icon-btn" data-act="refresh-html" title="重新加载当前 HTML 产物" aria-label="刷新">' + ico('refresh', 14) + '</button>' +
            '<span class="stage-artifact-turn">' + esc(art.turn) + '</span>' +
            (lens === 'desktop1280' ? '<span class="webview-scale-badge nums" id="desktop-scale-badge">1280px</span>' : '') +
          '</div>' +
          '<div class="stage-toolbar-right">' +
            '<div class="mentha-segmented" role="group" aria-label="响应式视口镜头">' +
              '<button class="mentha-seg-btn' + (lens === 'fluid' ? ' is-active' : '') + '" data-act="set-html-lens" data-lens="fluid">自适应</button>' +
              '<button class="mentha-seg-btn' + (lens === 'desktop1280' ? ' is-active' : '') + '" data-act="set-html-lens" data-lens="desktop1280">1280</button>' +
              '<button class="mentha-seg-btn' + (lens === 'mobile390' ? ' is-active' : '') + '" data-act="set-html-lens" data-lens="mobile390">390</button>' +
            '</div>' +
            '<button class="quiet-btn" data-act="quote-artifact" data-thread="' + thread.id + '" data-artifact="' + esc(art.id) + '" title="插入 @产物 引用到左侧对话框">' + ico('quote', 14) + '<span>引用</span></button>' +
            '<button class="icon-btn" data-act="open-html-blob" data-artifact="' + esc(art.id) + '" title="在浏览器新标签页独立打开" aria-label="独立打开">' + ico('external', 14) + '</button>' +
          '</div>' +
        '</div>' +
        '<div class="mentha-frame-viewport">' +
          viewportHtml +
        '</div>' +
      '</div>'
    );
  }

  function renderScreenshotArtifactViewer(art, thread) {
    var shots = art.shots || [];
    var idx = Math.max(0, Math.min(state.aShotIndex, shots.length - 1));
    var cur = shots[idx];
    var mode = state.aShotMode;
    var firstShot = shots[0];
    var lastShot = shots[shots.length - 1];
    var splitPct = state.aCompareSplit;

    var mainCanvasHtml = '';
    if (mode === 'compare' && firstShot && lastShot) {
      mainCanvasHtml = (
        '<div class="shot-canvas">' +
          '<div class="compare-curtain" data-compare-curtain="true" role="slider" tabindex="0" aria-label="左右拖动对比 Step 1 与 Step 4" aria-valuemin="0" aria-valuemax="100" aria-valuenow="' + Math.round(splitPct) + '">' +
            '<div class="compare-layer">' + firstShot.svg + '</div>' +
            '<div class="compare-layer" data-compare-after="true" style="clip-path:inset(0 0 0 ' + splitPct + '%);">' + lastShot.svg + '</div>' +
            '<span class="compare-label-pill is-left">Before · ' + esc(firstShot.shortTitle) + '</span>' +
            '<span class="compare-label-pill is-right">After · ' + esc(lastShot.shortTitle) + '</span>' +
            '<div class="compare-divider" data-compare-divider="true" style="left:' + splitPct + '%;">' +
              '<div class="compare-handle">↔</div>' +
            '</div>' +
          '</div>' +
          '<div class="shot-meta-caption">' +
            '<div>' +
              '<strong style="color:var(--ink-primary);">前后对比</strong>' +
              '<span style="margin-left:8px;">拖动拉手对比 Step 1 初始态与 Step 4 终态</span>' +
            '</div>' +
            '<span class="mono nums" style="color:var(--ink-tertiary);" data-compare-readout="true">' + Math.round(splitPct) + '% / ' + Math.round(100 - splitPct) + '%</span>' +
          '</div>' +
        '</div>'
      );
    } else if (mode === 'raw' && cur) {
      mainCanvasHtml = (
        '<div class="shot-canvas">' +
          '<div class="shot-frame-raw">' + cur.svg + '</div>' +
          '<div class="shot-meta-caption" style="max-width:1280px;align-self:flex-start;">' +
            '<span class="mono">100% 原始像素比例 · ' + esc(cur.viewport) + ' · 可横向/纵向滚动画布检视细节</span>' +
            '<span class="mono">' + esc(cur.source) + '</span>' +
          '</div>' +
        '</div>'
      );
    } else if (cur) {
      mainCanvasHtml = (
        '<div class="shot-canvas">' +
          '<div class="shot-frame-fit">' + cur.svg + '</div>' +
          '<div class="shot-meta-caption">' +
            '<div style="display:flex;flex-direction:column;gap:3px;">' +
              '<div class="meta-inline">' +
                '<strong>Step ' + cur.step + ' / ' + shots.length + ' · ' + esc(cur.title) + '</strong>' +
                '<span class="meta-sep">·</span>' +
                '<span>' + esc(cur.time) + '</span>' +
                '<span class="meta-sep">·</span>' +
                '<span>' + esc(cur.source) + '</span>' +
              '</div>' +
              '<span>' + esc(cur.note) + '</span>' +
            '</div>' +
            '<div class="shot-step-nav">' +
              '<button class="icon-btn" data-act="step-shot" data-delta="-1" title="上一步 (←)" aria-label="上一步">' + ico('back', 14) + '</button>' +
              '<button class="icon-btn" data-act="step-shot" data-delta="1" title="下一步 (→)" aria-label="下一步">' + ico('arrow', 14) + '</button>' +
            '</div>' +
          '</div>' +
        '</div>'
      );
    }

    var filmstripHtml = (
      '<div class="shot-filmstrip" tabindex="0" data-shot-filmstrip="true">' +
        '<div class="shot-filmstrip-head">' +
          '<span>过程胶片 · ← / → 切换</span>' +
          '<span class="nums">' + (cur ? cur.step : 1) + ' / ' + shots.length + ' · ' + (cur ? esc(cur.viewport) : '') + '</span>' +
        '</div>' +
        '<div class="shot-filmstrip-track">' +
          shots.map(function (sh, i) {
            var active = i === idx;
            return (
              '<button class="shot-film-item' + (active ? ' is-active' : '') + '" data-act="select-shot" data-idx="' + i + '">' +
                '<div class="shot-film-thumb">' + sh.svg + '</div>' +
                '<div class="shot-film-title"><span class="nums">' + sh.step + '</span> ' + esc(sh.shortTitle || sh.title) + '</div>' +
                '<div class="shot-film-sub nums">' + esc(sh.time) + '</div>' +
              '</button>'
            );
          }).join('') +
        '</div>' +
      '</div>'
    );

    return (
      '<div class="shot-stage-wrap">' +
        '<div class="mentha-frame">' +
          '<div class="mentha-frame-caption">' +
            '<div class="stage-toolbar-left">' +
              '<span class="stage-artifact-turn">' + esc(art.turn) + '</span>' +
            '</div>' +
            '<div class="stage-toolbar-right">' +
              '<div class="mentha-segmented" role="group" aria-label="截图检视模式">' +
                '<button class="mentha-seg-btn' + (mode === 'single' ? ' is-active' : '') + '" data-act="set-shot-mode" data-mode="single">单张</button>' +
                '<button class="mentha-seg-btn' + (mode === 'compare' ? ' is-active' : '') + '" data-act="set-shot-mode" data-mode="compare">前后对比</button>' +
                '<button class="mentha-seg-btn' + (mode === 'raw' ? ' is-active' : '') + '" data-act="set-shot-mode" data-mode="raw">100%</button>' +
              '</div>' +
              '<button class="quiet-btn" data-act="quote-shot" data-thread="' + thread.id + '" data-artifact="' + esc(art.id) + '" data-idx="' + idx + '" title="把当前截图引用到左侧对话框">' + ico('quote', 14) + '<span>引用此图</span></button>' +
            '</div>' +
          '</div>' +
          '<div class="mentha-frame-viewport">' +
            mainCanvasHtml +
          '</div>' +
        '</div>' +
        filmstripHtml +
      '</div>'
    );
  }

  function renderDocArtifactViewer(art, thread) {
    var sections = art.sections || [];
    var tocHtml = sections.length ? (
      '<div class="doc-toc-strip">' +
        sections.map(function (s) {
          return '<button class="doc-toc-btn" data-act="jump-doc-sec" data-sec="doc-' + esc(art.id + '-' + s.id) + '">' + esc(s.heading) + '</button>';
        }).join('') +
      '</div>'
    ) : '';

    var bodyHtml = sections.map(function (sec) {
      var blocks = sec.blocks.map(function (b) {
        if (b.type === 'p') return '<p>' + esc(b.text) + '</p>';
        if (b.type === 'list') {
          return '<ul>' + b.items.map(function (it) { return '<li>' + esc(it) + '</li>'; }).join('') + '</ul>';
        }
        if (b.type === 'code') {
          return '<pre class="tool-code-pre">' + esc(b.text) + '</pre>';
        }
        if (b.type === 'callout') {
          var toneCls = b.tone === 'online' ? ' is-online' : (b.tone === 'pending' ? ' is-pending' : '');
          return '<div class="rule-notice' + toneCls + '">' + esc(b.text) + '</div>';
        }
        if (b.type === 'table') {
          return (
            '<table class="doc-table">' +
              '<thead><tr>' + b.headers.map(function (h) { return '<th>' + esc(h) + '</th>'; }).join('') + '</tr></thead>' +
              '<tbody>' + b.rows.map(function (r) {
                return '<tr>' + r.map(function (c, ci) {
                  return '<td class="' + (ci > 0 ? 'mono' : '') + '">' + esc(c) + '</td>';
                }).join('') + '</tr>';
              }).join('') + '</tbody>' +
            '</table>'
          );
        }
        return '';
      }).join('');
      return (
        '<section class="doc-sec" id="doc-' + esc(art.id + '-' + sec.id) + '">' +
          '<h3>' + esc(sec.heading) + '</h3>' +
          blocks +
        '</section>'
      );
    }).join('');

    return (
      '<div class="stage-toolbar">' +
        '<div class="stage-toolbar-left">' +
          '<span class="stage-artifact-turn">' + esc(art.turn) + (art.size ? ' · ' + esc(art.size) : '') + '</span>' +
        '</div>' +
        '<div class="stage-toolbar-right">' +
          '<button class="quiet-btn" data-act="copy-doc" data-artifact="' + esc(art.id) + '">复制全文</button>' +
          '<button class="quiet-btn" data-act="quote-artifact" data-thread="' + thread.id + '" data-artifact="' + esc(art.id) + '">' + ico('quote', 14) + '<span>引用</span></button>' +
        '</div>' +
      '</div>' +
      '<div class="doc-reader-wrap" id="doc-reader-wrap">' +
        tocHtml +
        '<article class="doc-editorial">' +
          '<div>' +
            '<div class="doc-eyebrow">' + esc(art.name) + '</div>' +
            '<h2>' + esc(art.title) + '</h2>' +
          '</div>' +
          bodyHtml +
        '</article>' +
      '</div>'
    );
  }

  // ① Morning Briefing Editorial Folio in Right-Hand 活页
  function renderBriefingViewer(art, thread) {
    var b = state.briefing;
    return (
      '<div class="stage-toolbar">' +
        '<div class="stage-toolbar-left">' +
          '<span class="stage-artifact-title">《今日早报 · ' + esc(b.dateLabel) + '》</span>' +
          '<span class="meta-inline" style="color:var(--ink-tertiary);font-size:11px;">' + esc(b.generatedAt) + ' 自动汇总</span>' +
        '</div>' +
        '<div class="stage-toolbar-right">' +
          '<button class="glass-pill-btn is-sm" data-act="quote-artifact" data-thread="' + thread.id + '" data-artifact="' + esc(art.id) + '">↳ 引用早报继续聊</button>' +
        '</div>' +
      '</div>' +
      '<div class="doc-reader-wrap">' +
        '<article class="briefing-folio">' +
          '<div class="briefing-head">' +
            '<div>' +
              '<div class="section-label">DAILY BRIEFING · 静默汇总，只列值得你动手的</div>' +
              '<h2 style="font-size:20px;font-weight:600;letter-spacing:-0.02em;margin-top:4px;">今日早报 · ' + esc(b.dateLabel) + '</h2>' +
            '</div>' +
            '<span class="mono" style="font-size:11px;color:var(--ink-tertiary);">看可以主动，说要克制</span>' +
          '</div>' +

          '<section class="briefing-sec">' +
            '<div class="patrol-section-title"><span class="dot dot-pending"></span><span>今日重点与必回（' + b.mustReply.length + '）</span></div>' +
            b.mustReply.map(function (item) {
              return (
                '<div class="briefing-row">' +
                  '<div style="min-width:0;flex:1;">' +
                    '<div style="font-size:13.5px;font-weight:600;color:var(--ink-primary);">' + esc(item.person) + ' <span class="mono" style="font-size:11px;font-weight:400;color:var(--ink-tertiary);margin-left:6px;">' + esc(item.source) + '</span></div>' +
                    '<div style="font-size:13px;color:var(--ink-secondary);margin-top:3px;line-height:1.58;">' + esc(item.summary) + '</div>' +
                  '</div>' +
                  '<div class="glass-btn-group is-sm" style="flex-shrink:0;">' +
                    (item.draftedOutboxId
                      ? '<button class="glass-btn" style="color:var(--status-online);" data-act="a-open-outbox-draft" data-project="' + esc(item.projectId) + '" data-outbox="' + esc(item.draftedOutboxId) + '" data-waiting="w-' + esc(item.draftedOutboxId) + '">✓ 已入发件箱</button>'
                      : '<button class="glass-btn" data-act="briefing-draft-reply" data-id="' + esc(item.id) + '">代拟回复</button>') +
                    '<button class="glass-btn" data-act="jump-thread" data-thread="' + esc(item.threadId) + '">转入线程</button>' +
                  '</div>' +
                '</div>'
              );
            }).join('') +
          '</section>' +

          '<section class="briefing-sec">' +
            '<div class="patrol-section-title"><span class="dot dot-online"></span><span>项目异动一句话（无动静项目不刷屏）</span></div>' +
            b.projectDeltas.map(function (pd) {
              return (
                '<div class="briefing-row" style="align-items:center;">' +
                  '<div style="flex:1;font-size:13px;line-height:1.58;">' +
                    '<strong style="margin-right:8px;">' + esc(pd.name) + '</strong>' +
                    '<span style="color:var(--ink-secondary);">' + esc(pd.line) + '</span>' +
                  '</div>' +
                  '<button class="quiet-btn" style="flex-shrink:0;" data-act="a-open-proj-status" data-project="' + esc(pd.projectId) + '">看追踪 →</button>' +
                '</div>'
              );
            }).join('') +
            '<div class="mono" style="font-size:11px;color:var(--ink-tertiary);padding-top:2px;">' + esc(b.quietNote) + '</div>' +
          '</section>' +

          '<section class="briefing-sec">' +
            '<div class="patrol-section-title"><span class="dot dot-danger"></span><span>等对方回 · 到期该催（' + b.overdueChasing.length + '）</span></div>' +
            b.overdueChasing.map(function (ch) {
              return (
                '<div class="briefing-row">' +
                  '<div style="flex:1;min-width:0;">' +
                    '<div style="font-size:13px;font-weight:500;color:var(--ink-primary);">' + esc(ch.summary) + '</div>' +
                    '<div class="mono" style="font-size:11px;color:var(--ink-tertiary);margin-top:2px;">出处：' + esc(ch.source) + '</div>' +
                  '</div>' +
                  (ch.draftedOutboxId
                    ? '<button class="quiet-btn" style="color:var(--status-online);flex-shrink:0;" data-act="a-open-outbox-draft" data-project="' + esc(ch.projectId) + '" data-outbox="' + esc(ch.draftedOutboxId) + '" data-waiting="w-' + esc(ch.draftedOutboxId) + '">✓ 已入发件箱 →</button>'
                    : '<button class="glass-pill-btn is-sm" style="flex-shrink:0;" data-act="briefing-draft-chase" data-id="' + esc(ch.id) + '">生成催办草稿</button>') +
                '</div>'
              );
            }).join('') +
          '</section>' +

          '<section class="briefing-sec">' +
            '<div style="display:flex;align-items:center;justify-content:space-between;gap:8px;flex-wrap:wrap;">' +
              '<div class="patrol-section-title"><span class="dot dot-accent"></span><span>今日一卦与功课留意</span></div>' +
              '<span class="priv-mark">' + esc(b.privateLens.badge) + '</span>' +
            '</div>' +
            '<div class="briefing-private-band">' +
              '<div style="display:flex;align-items:center;justify-content:space-between;gap:10px;flex-wrap:wrap;">' +
                '<strong style="font-size:13.5px;">今日日卦：' + esc(b.privateLens.hexTitle) + '</strong>' +
                '<button class="cite-link" data-act="a-open-reading" data-reading="' + esc(b.privateLens.readingId) + '">去起卦账本看全盘 →</button>' +
              '</div>' +
              '<div style="font-size:12.5px;color:var(--ink-secondary);line-height:1.6;">' + esc(b.privateLens.hexBrief) + '</div>' +
              '<div class="mono" style="font-size:11px;color:var(--ink-tertiary);padding-top:4px;border-top:1px solid var(--rail);">' + esc(b.privateLens.practice) + '</div>' +
              '<div style="font-size:13px;color:var(--ink-primary);line-height:1.62;">' + esc(b.privateLens.notice) + '</div>' +
            '</div>' +
          '</section>' +
        '</article>' +
      '</div>'
    );
  }

  // Local Office .docx Unboxed Annotation Preview in Right-Hand 活页
  function renderDocxArtifactViewer(art, thread) {
    var anns = art.annotations || [];
    return (
      '<div class="stage-toolbar">' +
        '<div class="stage-toolbar-left">' +
          '<span class="docx-intact" title="原件 SHA-256 ' + esc(art.originalHash) + ' · 副本 ' + esc(art.outputFile) + '"><span class="dot dot-online"></span>原件未改动</span>' +
          '<span class="stage-artifact-turn">批注写入副本' + (art.size ? ' · ' + esc(art.size) : '') + '</span>' +
        '</div>' +
        '<div class="stage-toolbar-right">' +
          '<button class="icon-btn" data-act="open-finder" data-path="' + esc(art.outputFile || art.name) + '" title="在 Finder 显示" aria-label="在 Finder 显示">' + ico('folder', 14) + '</button>' +
          '<button class="icon-btn" data-act="open-default-app" data-path="' + esc(art.outputFile || art.name) + '" title="用默认应用打开" aria-label="用默认应用打开">' + ico('external', 14) + '</button>' +
          '<button class="quiet-btn" data-act="quote-artifact" data-thread="' + thread.id + '" data-artifact="' + esc(art.id) + '">' + ico('quote', 14) + '<span>引用</span></button>' +
        '</div>' +
      '</div>' +
      '<div class="doc-reader-wrap">' +
        '<article class="doc-editorial">' +
          '<div>' +
            '<div class="doc-eyebrow">' + esc(art.name) + ' · ' + anns.length + ' 处条款批注</div>' +
            '<h2>' + esc(art.title) + '</h2>' +
          '</div>' +
          '<div class="docx-ann-list">' +
            anns.map(function (a, i) {
              var dotCls = a.severity === 'high' ? 'dot-danger' : (a.severity === 'medium' ? 'dot-pending' : 'dot-accent');
              return (
                '<section class="docx-ann-row">' +
                  '<div class="docx-ann-head">' +
                    '<span class="docx-ann-title"><span class="docx-ann-no nums">' + (i + 1 < 10 ? '0' : '') + (i + 1) + '</span>' + esc(a.clause) + '<span class="docx-sev sev-' + esc(a.severity || 'low') + '">' + esc(a.severityLabel) + '</span></span>' +
                    '<button class="quiet-btn" data-act="quote-clause" data-thread="' + thread.id + '" data-artifact="' + esc(art.id) + '" data-clause="' + esc(a.clause) + '">' + ico('quote', 14) + '<span>引用</span></button>' +
                  '</div>' +
                  '<blockquote class="docx-quote">' + esc(a.quote) + '</blockquote>' +
                  '<div class="docx-detail-grid">' +
                    '<div class="docx-detail-cell"><span class="section-label">风险点</span><div>' + esc(a.risk) + '</div></div>' +
                    '<div class="docx-detail-cell"><span class="section-label">修改建议与退路</span><div style="color:var(--ink-primary);">' + esc(a.suggestion) + '</div></div>' +
                  '</div>' +
                '</section>'
              );
            }).join('') +
          '</div>' +
        '</article>' +
      '</div>'
    );
  }

  function renderArtifactsStageBody(thread) {
    var all = getThreadArtifacts(thread);
    if (!all.length) {
      return (
        '<div class="inspector-body">' +
          '<div class="inspector-section" style="padding:36px 24px;text-align:center;color:var(--ink-tertiary);">' +
            '<div style="font-size:13.5px;font-weight:600;color:var(--ink-secondary);">当前线程尚未产出网页、截图或文档</div>' +
            '<p style="font-size:12px;margin-top:6px;">当 Agent 生成 HTML 报告、批注 .docx、抓取过程截图或写入规格文档时，会直接在此宽幅活页呈现。</p>' +
          '</div>' +
        '</div>'
      );
    }

    var activeArt = getResolvedActiveArtifact(thread);

    // v4 De-clutter: NO redundant secondary filter row (全部|网页|截图|文档) — just one clean horizontal deliverable selector strip!
    var selectorStrip = (
      '<div class="artifact-strip">' +
        all.map(function (a) {
          var isAct = activeArt && activeArt.id === a.id;
          var tag = a.kind === 'html' ? 'HTML' : (a.kind === 'screenshots' ? (a.shots ? a.shots.length + '张' : '截图') : (a.kind === 'docx' ? 'DOCX' : (a.kind === 'briefing' ? '早报' : 'MD')));
          return (
            '<button class="artifact-strip-item' + (isAct ? ' is-active' : '') + '" data-act="select-artifact" data-artifact="' + esc(a.id) + '">' +
              '<span class="artifact-strip-name">' + esc(a.name) + '</span>' +
              '<span class="artifact-kind-tag">' + esc(tag) + '</span>' +
            '</button>'
          );
        }).join('') +
      '</div>'
    );

    var viewerHtml = '';
    if (activeArt) {
      if (activeArt.kind === 'briefing') viewerHtml = renderBriefingViewer(activeArt, thread);
      else if (activeArt.kind === 'docx') viewerHtml = renderDocxArtifactViewer(activeArt, thread);
      else if (activeArt.kind === 'html') viewerHtml = renderHtmlArtifactViewer(activeArt, thread);
      else if (activeArt.kind === 'screenshots') viewerHtml = renderScreenshotArtifactViewer(activeArt, thread);
      else viewerHtml = renderDocArtifactViewer(activeArt, thread);
    }

    return (
      '<div class="inspector-body is-stage-flex">' +
        selectorStrip +
        viewerHtml +
      '</div>'
    );
  }

  // ==========================================================================
  // ③ 复盘与互参 + ④ 起卦与镜头账本 (Private Personal Domain: 回看 · 起卦)
  // ==========================================================================
  function reflectInspectorLabel(mode) {
    return { review: '互参', liuyao: '盘面', ziwei: '十二宫方盘', bazi: '大运流年' }[mode] || '活页';
  }

  function renderReflectCenter() {
    var mode = state.aReflectTab || 'review';
    if (mode === 'divination') mode = 'liuyao';
    var tabs = [
      { k: 'review', l: '复盘' },
      { k: 'liuyao', l: '六爻' },
      { k: 'ziwei', l: '紫微' },
      { k: 'bazi', l: '八字' }
    ];
    var headerHtml = (
      '<div class="dir-a-header rf-header">' +
        '<div class="dir-a-header-left">' +
          '<div class="mentha-tabs rf-tabs">' +
            tabs.map(function (t) {
              return '<button class="mentha-tab' + (mode === t.k ? ' is-active' : '') + '" data-act="a-reflect-tab" data-tab="' + t.k + '">' + t.l + '</button>';
            }).join('') +
          '</div>' +
        '</div>' +
        '<div class="dir-a-header-right">' +
          '<button class="quiet-btn' + (state.aInspectorOpen ? ' is-on' : '') + '" data-act="toggle-inspector" title="切换右侧活页 (⌘\\\\)">' + ico('panel') + '<span>' + reflectInspectorLabel(mode) + '</span></button>' +
        '</div>' +
      '</div>'
    );

    if (mode === 'review') {
      var rev = state.reflect;
      var reviewThreadProxy = { id: 'review-week', agent: 'agy', model: 'agy:carbon-high', ctxPct: 24, status: 'idle', messages: rev.messages };
      var draftVal = state.composerDrafts['review-week'] || '';
      return (
        '<main class="dir-a-main">' +
          headerHtml +
          '<div class="thread-stage rf-review-stage">' +
            '<div class="thread-stream" id="main-stream"><div class="thread-stream-inner">' +
              '<header class="page-head rf-page-head">' +
                '<div class="page-eyebrow">每周一次 · 不打分 · 工作与生活一起看</div>' +
                '<h1 class="dossier-h1">' + esc(rev.periodLabel) + '</h1>' +
                '<p class="page-lede">' + (rev.unchattedArchived
                  ? '本周已仅归档事实，不展开聊。'
                  : '回看这一周，只问一两句；不想聊也可以<button class="text-link" data-act="review-archive-facts">仅归档事实</button>。') + '</p>' +
              '</header>' +
              renderThreadMessages(reviewThreadProxy) +
            '</div></div>' +
            '<div class="glass-composer">' +
              '<textarea class="composer-input" rows="1" data-composer-lane="review-week" placeholder="随手说一句当时的感受，一句也算数…">' + esc(draftVal) + '</textarea>' +
              '<div class="composer-bar">' +
                '<div class="composer-left"><span class="composer-note" title="src=owner · 原话落档至 self/reviews/">原话落档到 self/reviews/</span></div>' +
                '<div class="composer-right">' +
                  '<span class="composer-hint nums">⌘↵</span>' +
                  '<button class="send-btn" data-act="send-review-reply" title="记下这句话 (⌘Enter)" aria-label="记下这句话">' + ico('send') + '</button>' +
                '</div>' +
              '</div>' +
            '</div>' +
          '</div>' +
        '</main>'
      );
    }

    var bodyHtml = '';
    if (mode === 'liuyao') bodyHtml = renderLiuyaoCenter();
    else if (mode === 'ziwei') bodyHtml = renderZiweiCenter();
    else bodyHtml = renderBaziCenter();

    return (
      '<main class="dir-a-main">' +
        headerHtml +
        '<div class="dossier-stage">' +
          '<div class="dossier-scroll" id="main-stream">' +
            '<div class="dossier-folio rf-folio">' + bodyHtml + '</div>' +
          '</div>' +
        '</div>' +
      '</main>'
    );
  }

  function readingContextLabel(r) {
    if (r.projectId) {
      var p = getProject(r.projectId);
      return p ? p.name : '项目';
    }
    if (r.horizon === 'day') return '日卦';
    if (r.horizon === 'week') return '周卦';
    return '独立问事';
  }

  function renderLiuyaoCenter() {
    var div = state.divination;
    var readings = (div.readings || []).filter(function (r) { return r.lens === 'liuyao'; });
    var curLink = div.linkProjectId || '';
    var groupedOpts = (state.groups || []).map(function (g) {
      var ps = state.projects.filter(function (p) { return p.groupId === g.id; });
      if (!ps.length) return '';
      return '<optgroup label="' + esc(g.name) + '">' +
        ps.map(function (p) {
          return '<option value="' + esc(p.id) + '"' + (curLink === p.id ? ' selected' : '') + '>' + esc(p.name) + '</option>';
        }).join('') +
      '</optgroup>';
    }).join('');
    var ungrouped = state.projects.filter(function (p) {
      return !(state.groups || []).some(function (g) { return g.id === p.groupId; });
    });
    if (ungrouped.length) {
      groupedOpts += '<optgroup label="本地目录">' + ungrouped.map(function (p) {
        return '<option value="' + esc(p.id) + '"' + (curLink === p.id ? ' selected' : '') + '>' + esc(p.name) + '</option>';
      }).join('') + '</optgroup>';
    }
    return (
      '<header class="page-head rf-page-head">' +
        '<div class="page-eyebrow">六爻 · 问具体的事 · 日卦与周卦例行</div>' +
        '<h1 class="dossier-h1">起一卦</h1>' +
        '<p class="page-lede">写下此刻真正在意的一件事，可以挂到某个项目上；起卦即以哈希冻结原文，事后只追加回看。</p>' +
      '</header>' +
      '<section class="cast-card">' +
        '<input type="text" class="cast-input" data-div-question="true" placeholder="此刻真正在意的一件事…" value="' + esc(div.questionDraft || '') + '">' +
        '<div class="cast-foot">' +
          '<label class="quiet-select" title="关联项目：起卦记录会同时出现在该项目档案的时间线">' +
            '<span class="quiet-select-k">关联项目</span>' +
            '<select data-act="div-link-project">' +
              '<option value=""' + (!curLink ? ' selected' : '') + '>独立问事</option>' +
              groupedOpts +
            '</select>' +
            '<span class="quiet-select-chev">' + ico('updown', 12) + '</span>' +
          '</label>' +
          '<span class="cast-rule">渎则不告 · 同一件事情势未变前不重占</span>' +
          '<button class="glass-pill-btn is-primary is-sm" data-act="div-cast">起卦</button>' +
        '</div>' +
      '</section>' +
      '<section class="rf-sec">' +
        '<div class="band-head"><h2 class="dossier-sec-heading">冻结账本<span class="heading-count nums">' + readings.length + '</span></h2><span class="band-hint">点开在右侧看盘面</span></div>' +
        '<div class="ledger-list v7">' +
          readings.map(function (r) {
            var sel = state.aInspectorOpen && div.activeReadingId === r.id;
            return (
              '<button class="ledger-row' + (sel ? ' is-active' : '') + '" data-act="div-select-reading" data-reading="' + esc(r.id) + '">' +
                '<span class="ledger-ctx' + (r.projectId ? ' is-project' : '') + '">' + esc(readingContextLabel(r)) + '</span>' +
                '<span class="ledger-main">' +
                  '<span class="ledger-title">' + esc(r.topic || r.title) + '</span>' +
                  '<span class="ledger-hex">' + esc(r.mainHex) + '<span class="ledger-arrow">→</span>' + esc(r.changedHex) + '</span>' +
                '</span>' +
                '<span class="ledger-side"><span class="nums">' + esc(r.date.split(' ')[0]) + '</span><span class="ledger-revisit">' + (r.revisits && r.revisits.length ? '已回看' : '回看 ' + esc(String(r.revisitAt).split('·')[0].trim())) + '</span></span>' +
              '</button>'
            );
          }).join('') +
        '</div>' +
      '</section>'
    );
  }

  function renderZiweiCenter() {
    var z = state.ziwei;
    var selBranch = state.aZiweiPalace || null;
    var selPalace = selBranch ? z.palaces.filter(function (p) { return p.branch === selBranch; })[0] : null;
    var matchedFocus = selBranch ? z.focus.some(function (f) { return f.branch === selBranch; }) : false;
    return (
      '<header class="page-head rf-page-head' + (selBranch === '子' ? ' is-palace-linked' : '') + '">' +
        '<div class="page-eyebrow">紫微 · ' + esc(z.flowYear) + ' · ' + esc(z.flowMonth) + '</div>' +
        '<h1 class="dossier-h1">十二月流月焦点</h1>' +
        '<p class="page-lede rf-lede-wide">' + esc(z.monthFocus) + '</p>' +
        '<div class="rf-meta-line">' +
          '<span>' + esc(z.title) + '</span>' + z.meta.map(function (m) { return '<span class="meta-dot">·</span><span>' + esc(m) + '</span>'; }).join('') +
          '<button class="text-link" data-act="open-ziwei-board">' + (state.aInspectorOpen ? '十二宫方盘已在右侧' : '查看十二宫方盘') + '</button>' +
        '</div>' +
      '</header>' +
      (selPalace && !matchedFocus ? (
        '<section class="zw-palace-banner">' +
          '<div class="zw-palace-banner-head">' +
            '<span class="section-label">当前点选宫位 · ' + esc(selPalace.name + '（' + selPalace.stem + selPalace.branch + '）') + '</span>' +
            '<button class="text-link is-weak" data-act="select-ziwei-palace" data-branch="' + esc(selPalace.branch) + '">取消选中</button>' +
          '</div>' +
          '<div class="zw-palace-banner-stars">' +
            (selPalace.major.length ? selPalace.major.map(function (m) { return esc(m[0] + (m[1] ? '化' + m[1] : '')); }).join(' · ') : '空宫借对宫') +
            (selPalace.minor.length ? ' · ' + esc(selPalace.minor.join(' ')) : '') +
            '<span class="meta-dot">·</span><span class="nums">大限 ' + esc(selPalace.daxian) + '</span>' +
          '</div>' +
          '<p class="zw-palace-banner-text">' + esc(selPalace.note || '') + '</p>' +
        '</section>'
      ) : '') +
      '<section class="rf-sec">' +
        '<div class="band-head"><h2 class="dossier-sec-heading">关键宫位留意</h2><span class="band-hint">点击左侧留意或右侧任意宫位可联动查看简注</span></div>' +
        '<div class="zw-focus-list">' +
          z.focus.map(function (f) {
            var isSel = !!(selBranch && f.branch === selBranch);
            return (
              '<article class="zw-focus' + (isSel ? ' is-selected' : '') + '" id="zw-focus-' + esc(f.branch || '') + '">' +
                '<div class="zw-focus-palace">' +
                  '<button class="text-link is-weak zw-focus-palace-btn" data-act="select-ziwei-palace" data-branch="' + esc(f.branch || '') + '">' + esc(f.palace) + '</button>' +
                  '<span class="zw-focus-stars">' + esc(f.stars) + '</span>' +
                '</div>' +
                '<h3 class="zw-focus-title">' + esc(f.title) + '</h3>' +
                '<p class="zw-focus-text">' + esc(f.text) + '</p>' +
                (f.projects && f.projects.length ? (
                  '<div class="zw-focus-links"><span class="zw-k">对照项目</span>' +
                    f.projects.map(function (pid) {
                      var p = getProject(pid);
                      return p ? '<button class="text-link is-weak" data-act="a-open-project" data-project="' + esc(p.id) + '">' + esc(p.name) + '</button>' : '';
                    }).join('<span class="meta-dot">·</span>') +
                  '</div>'
                ) : '') +
              '</article>'
            );
          }).join('') +
        '</div>' +
      '</section>' +
      '<p class="rf-quiet">' + esc(z.quiet) + '</p>'
    );
  }

  function renderZiweiBoard() {
    var z = state.ziwei;
    var selBranch = state.aZiweiPalace || null;
    var byBranch = {};
    z.palaces.forEach(function (p) { byBranch[p.branch] = p; });
    var selPalace = selBranch ? byBranch[selBranch] : null;
    var selFocus = selBranch ? z.focus.filter(function (f) { return f.branch === selBranch; })[0] : null;
    // Standard fixed layout: 巳午未申 / 辰 · 酉 / 卯 · 戌 / 寅丑子亥
    var layout = [
      ['巳', 1, 1], ['午', 1, 2], ['未', 1, 3], ['申', 1, 4],
      ['辰', 2, 1], ['酉', 2, 4],
      ['卯', 3, 1], ['戌', 3, 4],
      ['寅', 4, 1], ['丑', 4, 2], ['子', 4, 3], ['亥', 4, 4]
    ];
    var cells = layout.map(function (L) {
      var p = byBranch[L[0]];
      if (!p) return '';
      var isSel = selBranch === p.branch;
      return (
        '<button type="button" class="zw-cell' + (p.hl ? ' is-hl' : '') + (isSel ? ' is-selected' : '') + '" style="grid-row:' + L[1] + ';grid-column:' + L[2] + ';" data-act="select-ziwei-palace" data-branch="' + esc(p.branch) + '" aria-pressed="' + isSel + '" title="点击查看' + esc(p.name) + '（' + esc(p.stem + p.branch) + '）简注">' +
          '<div class="zw-stars">' +
            (p.major.length ? p.major.map(function (m) {
              return '<span class="zw-major">' + esc(m[0]) + (m[1] ? '<span class="zw-hua is-' + esc(m[1]) + '">' + esc(m[1]) + '</span>' : '') + '</span>';
            }).join('') : '<span class="zw-empty">借对宫</span>') +
          '</div>' +
          (p.minor.length ? '<div class="zw-minor">' + esc(p.minor.join(' ')) + '</div>' : '<div class="zw-minor"></div>') +
          '<div class="zw-foot">' +
            '<span class="zw-name">' + esc(p.name) + (p.flags.length ? '<span class="zw-flag">' + esc(p.flags.join(' · ')) + '</span>' : '') + '</span>' +
            '<span class="zw-gz nums">' + esc(p.stem + p.branch) + '<span class="zw-dx">' + esc(p.daxian) + '</span></span>' +
          '</div>' +
        '</button>'
      );
    }).join('');
    var palaceNoteHtml = selPalace ? (
      '<div class="zw-palace-note">' +
        '<div class="zw-palace-note-head">' +
          '<strong>' + esc(selPalace.name + ' · ' + selPalace.stem + selPalace.branch) + '</strong>' +
          '<span class="nums">大限 ' + esc(selPalace.daxian) + '</span>' +
          (selFocus ? '<span class="zw-palace-linked-tag">已联动左侧留意</span>' : '') +
        '</div>' +
        '<div class="zw-palace-note-stars">' +
          (selPalace.major.length ? selPalace.major.map(function (m) { return esc(m[0] + (m[1] ? '化' + m[1] : '')); }).join(' · ') : '空宫借对宫') +
          (selPalace.minor.length ? ' · ' + esc(selPalace.minor.join(' ')) : '') +
        '</div>' +
        '<p class="zw-palace-note-body">' + esc(selPalace.note || '') + '</p>' +
      '</div>'
    ) : '<p class="zw-board-hint">点任意宫位查看该宫简注，并与左侧留意点联动</p>';
    return (
      '<div class="zw-board-wrap">' +
        '<div class="zw-board">' +
          cells +
          '<div class="zw-center">' +
            '<div class="zw-center-eyebrow">' + esc(z.title) + '</div>' +
            '<div class="zw-center-title">' + esc(z.meta.slice(0, 2).join(' · ')) + '</div>' +
            '<div class="zw-center-rows">' +
              z.meta.slice(2).map(function (m) { return '<span>' + esc(m) + '</span>'; }).join('') +
              '<span>' + esc(z.flowYear) + ' · ' + esc(z.flowMonth) + '</span>' +
            '</div>' +
            '<div class="zw-legend">' +
              '<span><i class="zw-legend-mark"></i>本月留意：流月命 · 事业 · 迁移</span>' +
              '<span>禄 权 科 忌 · 四化</span>' +
            '</div>' +
          '</div>' +
        '</div>' +
        palaceNoteHtml +
        '<p class="zw-board-note">十二宫按地支固定排布 · 虚构示例数据</p>' +
      '</div>'
    );
  }

  function renderBaziCenter() {
    var b = state.bazi;
    var luckIdx = state.aBaziLuckIdx != null ? state.aBaziLuckIdx : 3;
    var selLuck = (b.luck && b.luck[luckIdx]) || b.luck[3] || b.luck[0];
    var isCurrentLuck = !!(selLuck && selLuck.current);
    var activeFlowLuck = selLuck ? {
      label: isCurrentLuck ? '大运' : '所选大运',
      god: selLuck.god || b.flows[0].god,
      stem: selLuck.gz.slice(0, 1),
      branch: selLuck.gz.slice(1, 2),
      hidden: selLuck.hidden || b.flows[0].hidden,
      nayin: selLuck.nayin || b.flows[0].nayin,
      range: selLuck.range + ' 岁',
      isPreview: !isCurrentLuck
    } : b.flows[0];
    var cols = b.pillars.concat([activeFlowLuck, b.flows[1]]);
    function col(c, i) {
      var isFlow = i >= b.pillars.length;
      return (
        '<div class="bz-col' + (c.isDay ? ' is-day' : '') + (isFlow ? ' is-flow' : '') + (i === b.pillars.length ? ' is-first-flow' : '') + (c.isPreview ? ' is-preview' : '') + '">' +
          '<div class="bz-label">' + esc(c.label) + (c.range ? '<span class="bz-range nums">' + esc(c.range) + '</span>' : '') + '</div>' +
          '<div class="bz-god">' + esc(c.god) + '</div>' +
          '<div class="bz-char">' + esc(c.stem) + '</div>' +
          '<div class="bz-char">' + esc(c.branch) + '</div>' +
          '<div class="bz-hidden">' + esc(c.hidden) + '</div>' +
          '<div class="bz-nayin">' + esc(c.nayin) + '</div>' +
        '</div>'
      );
    }
    var maxV = Math.max.apply(null, b.elements.map(function (e) { return e.v; }));
    return (
      '<header class="page-head rf-page-head">' +
        '<div class="page-eyebrow">八字 · 五行底盘 · 流年节律与精力耗养</div>' +
        '<h1 class="dossier-h1">四柱</h1>' +
        '<p class="page-lede rf-lede-wide">' + esc(b.dayMaster) + '</p>' +
      '</header>' +
      '<section class="bz-pillars" aria-label="四柱与大运流年">' +
        '<div class="bz-rowlabels"><span></span><span>十神</span><span>天干</span><span>地支</span><span>藏干</span><span>纳音</span></div>' +
        cols.map(col).join('') +
      '</section>' +
      '<p class="bz-caption">' + esc(b.title) + ' · 年 / 月 / 日 / 时，右侧为' + (isCurrentLuck ? '当前大运' : '所选大运（' + esc(selLuck.gz) + ' · ' + esc(selLuck.range) + ' 岁）') + '与 2026 流年' +
        (!isCurrentLuck ? ' <button class="text-link is-weak" data-act="select-bazi-luck" data-idx="3">回到当前大运</button>' : '') +
      '</p>' +
      (selLuck ? (
        '<section class="bz-stage-banner' + (isCurrentLuck ? '' : ' is-preview') + '">' +
          '<div class="bz-stage-head">' +
            '<span class="section-label">大运阶段 · ' + esc(selLuck.gz) + '（' + esc(selLuck.range) + ' 岁 · ' + esc(selLuck.years || '') + '）</span>' +
            '<span class="bz-stage-tag">' + esc(selLuck.stage || '') + '</span>' +
          '</div>' +
          '<p class="bz-stage-text">' + esc(selLuck.note || '') + '</p>' +
        '</section>'
      ) : '') +
      '<section class="rf-sec">' +
        '<div class="band-head"><h2 class="dossier-sec-heading">五行均衡</h2><span class="band-hint">天干地支本气与藏干加权</span></div>' +
        '<div class="bz-elements">' +
          b.elements.map(function (e) {
            return (
              '<div class="bz-el">' +
                '<span class="bz-el-k">' + esc(e.k) + '</span>' +
                '<span class="bz-el-track"><span class="bz-el-fill" style="width:' + Math.round(e.v / maxV * 100) + '%;"></span></span>' +
                '<span class="bz-el-v nums">' + e.v + '%</span>' +
                '<span class="bz-el-note">' + esc(e.note) + '</span>' +
              '</div>'
            );
          }).join('') +
        '</div>' +
      '</section>' +
      '<section class="rf-sec">' +
        '<div class="band-head"><h2 class="dossier-sec-heading">近期节律留意</h2><span class="band-hint">与复盘里的真实精力痕迹并列对照</span></div>' +
        '<div class="bz-rhythm">' +
          b.rhythm.map(function (r) {
            return (
              '<div class="bz-rh-row">' +
                '<span class="bz-rh-period">' + esc(r.period) + '</span>' +
                '<span class="bz-rh-tone is-' + esc(r.tone) + '">' + esc(r.label) + '</span>' +
                '<span class="bz-rh-main"><span class="bz-rh-text">' + esc(r.text) + '</span><span class="bz-rh-work">' + esc(r.work) + '</span></span>' +
              '</div>'
            );
          }).join('') +
        '</div>' +
      '</section>' +
      '<section class="rf-sec">' +
        '<div class="band-head"><h2 class="dossier-sec-heading">精力耗养对照</h2><span class="band-hint">来自复盘痕迹，不来自命盘</span></div>' +
        '<div class="bz-dn">' +
          '<div class="bz-dn-col"><div class="section-label">易耗</div>' + b.drain.map(function (d) { return '<div class="bz-dn-item">' + esc(d) + '</div>'; }).join('') + '</div>' +
          '<div class="bz-dn-col"><div class="section-label">易养</div>' + b.nourish.map(function (d) { return '<div class="bz-dn-item">' + esc(d) + '</div>'; }).join('') + '</div>' +
        '</div>' +
      '</section>' +
      '<p class="rf-quiet">' + esc(b.quiet) + '</p>'
    );
  }

  function renderBaziStage(widthPresetHtml) {
    var b = state.bazi;
    var luckIdx = state.aBaziLuckIdx != null ? state.aBaziLuckIdx : 3;
    var selLuck = (b.luck && b.luck[luckIdx]) || b.luck[3] || b.luck[0];
    return (
      '<div class="inspector-head"><span class="section-label">大运 · 流年</span>' + widthPresetHtml + '</div>' +
      '<div class="inspector-body">' +
        '<div class="inspector-section rf-insp-sec">' +
          '<div class="rf-insp-head"><span class="section-label">大运（十年一步）</span><span class="faint-meta">点选切换阶段说明</span></div>' +
          '<div class="bz-luck">' +
            b.luck.map(function (l, idx) {
              var isSel = idx === luckIdx;
              return '<button type="button" class="bz-luck-cell' + (l.current ? ' is-current' : '') + (isSel ? ' is-selected' : '') + '" data-act="select-bazi-luck" data-idx="' + idx + '" aria-pressed="' + isSel + '"><span class="bz-luck-gz">' + esc(l.gz) + '</span><span class="bz-luck-range nums">' + esc(l.range) + '</span></button>';
            }).join('') +
          '</div>' +
          (selLuck ? (
            '<div class="bz-luck-detail">' +
              '<div class="bz-luck-detail-head">' +
                '<strong>' + esc(selLuck.gz) + ' 大运 · ' + esc(selLuck.god || '') + '</strong>' +
                '<span class="nums">' + esc(selLuck.range) + ' 岁' + (selLuck.years ? ' · ' + esc(selLuck.years) : '') + '</span>' +
              '</div>' +
              '<div class="bz-luck-detail-stage">' + esc(selLuck.stage || '') + '</div>' +
              '<p class="bz-luck-detail-note">' + esc(selLuck.note || '') + '</p>' +
            '</div>'
          ) : '') +
        '</div>' +
        '<div class="inspector-section rf-insp-sec">' +
          '<div class="section-label">流年</div>' +
          b.years.map(function (y) {
            return '<div class="bz-year' + (y.current ? ' is-current' : '') + '"><span class="bz-year-k nums">' + esc(y.year) + ' · ' + esc(y.gz) + '</span><span class="bz-year-note">' + esc(y.note) + '</span></div>';
          }).join('') +
        '</div>' +
      '</div>'
    );
  }

  function renderReadingFolio(rd, headRightHtml) {
    if (!rd) {
      return '<div class="inspector-head"><span class="section-label">盘面</span>' + headRightHtml + '</div><div class="inspector-body"><div class="inspector-section faint-meta">请选择一条账本记录</div></div>';
    }
    var chartHtml = '';
    if (rd.lens === 'ziwei' && rd.palaces) {
      chartHtml = (
        '<table class="hex-table">' +
          '<thead><tr><th>流月宫位</th><th>主星与四化</th><th>平实参看要点</th></tr></thead>' +
          '<tbody>' +
            rd.palaces.map(function (p) {
              return '<tr><td class="hx-strong">' + esc(p.palace) + '</td><td>' + esc(p.stars) + '</td><td class="hx-note">' + esc(p.note) + '</td></tr>';
            }).join('') +
          '</tbody>' +
        '</table>'
      );
    } else if (rd.lines) {
      chartHtml = (
        '<table class="hex-table">' +
          '<thead><tr><th>爻位</th><th>六神</th><th>伏神</th><th>本卦 · ' + esc(rd.mainHex) + '</th><th>卦象</th><th>动</th><th>世应</th><th>之卦 · ' + esc(rd.changedHex) + '</th></tr></thead>' +
          '<tbody>' +
            rd.lines.map(function (ln) {
              var isMove = !!ln.move;
              return (
                '<tr class="' + (isMove ? 'is-moving' : '') + '">' +
                  '<td class="hx-faint">' + esc(ln.pos) + '</td>' +
                  '<td>' + esc(ln.beast) + '</td>' +
                  '<td class="hx-faint hx-small">' + esc(ln.hidden || '—') + '</td>' +
                  '<td class="hx-strong">' + esc(ln.mainText) + '</td>' +
                  '<td><span class="hex-bar-wrap" aria-label="' + (ln.yinYang === 'yang' ? '阳爻' : '阴爻') + '">' + (ln.yinYang === 'yang' ? '<span class="hex-yang"></span>' : '<span class="hex-yin"></span>') + '</span></td>' +
                  '<td class="hex-move-mark">' + esc(ln.move || '·') + '</td>' +
                  '<td>' + (ln.shiYing ? '<span class="hex-shi-tag">' + esc(ln.shiYing) + '</span>' : '') + '</td>' +
                  '<td class="' + (isMove ? 'hx-strong' : 'hx-faint') + '">' + esc(ln.changedText) + '</td>' +
                '</tr>'
              );
            }).join('') +
          '</tbody>' +
        '</table>'
      );
    }
    var div = state.divination;
    var revDraft = (div.revisitDrafts && div.revisitDrafts[rd.id]) || '';
    var revFeeling = (div.revisitFeelings && div.revisitFeelings[rd.id]) || '有感应';
    var proj = rd.projectId ? getProject(rd.projectId) : null;

    return (
      '<div class="inspector-head">' +
        '<span class="section-label">' + esc(rd.lens === 'ziwei' ? '紫微流月' : '六爻盘面') + '</span>' +
        headRightHtml +
      '</div>' +
      '<div class="inspector-body">' +
        '<article class="hex-folio v7">' +
          '<div class="hx-head">' +
            '<div class="hx-eyebrow">' + esc(readingContextLabel(rd)) + '<span class="meta-dot">·</span>' + esc(rd.date) + '</div>' +
            '<h2 class="hx-title">' + esc(rd.mainHex) + ' <span class="hx-arrow">→</span> ' + esc(rd.changedHex) + '</h2>' +
            '<div class="hx-question">所问之事：' + esc(rd.question) + '</div>' +
            (proj ? '<div class="hx-proj">关联项目 <button class="text-link is-weak" data-act="a-open-project" data-project="' + esc(proj.id) + '">' + esc(proj.name) + '</button></div>' : '') +
          '</div>' +
          '<div class="hex-meta-strip">' +
            '<span>' + esc(rd.ganzhi) + '</span>' +
            '<span>frozen <code class="mono">' + esc(rd.frozenHash) + '</code> · 已冻结，不可改</span>' +
          '</div>' +
          chartHtml +
          '<div class="hx-sec">' +
            '<div class="section-label">冻结原文 · 双视角并列（只参不判）</div>' +
            '<div class="lens-compare-grid">' +
              '<div class="lens-compare-col"><span class="section-label">事实视角</span><div class="hx-fact">' + esc(rd.factView) + '</div></div>' +
              '<div class="lens-compare-col"><span class="section-label">镜头视角</span><div class="hx-lens">' + esc(rd.reading) + '</div></div>' +
            '</div>' +
            '<div class="hx-notices"><span class="section-label">当时写下的留意点</span>' +
              rd.notices.map(function (n) { return '<div class="hx-notice">' + esc(n) + '</div>'; }).join('') +
            '</div>' +
          '</div>' +
          '<div class="hx-sec is-last">' +
            '<div class="hx-revisit-head"><span class="section-label">回看 · ' + esc(rd.revisitAt) + '</span><span class="faint-meta">只追加，不改原文</span></div>' +
            (rd.revisits && rd.revisits.length ? rd.revisits.map(function (rv) {
              return '<div class="revisit-row"><div class="faint-meta">' + esc(rv.time) + ' · ' + esc(rv.feeling) + '</div><div>' + esc(rv.note) + '</div></div>';
            }).join('') : '<div class="faint-meta">尚未追加回看。到了回看点结合实际写一句即可。</div>') +
            '<div class="hx-feel">' +
              ['有感应', '没什么感觉', '还看不出来'].map(function (fl) {
                return '<button class="habit-stage-btn' + (revFeeling === fl ? ' is-active' : '') + '" data-act="div-set-revisit-feeling" data-reading="' + esc(rd.id) + '" data-feeling="' + esc(fl) + '">' + esc(fl) + '</button>';
              }).join('') +
            '</div>' +
            '<div class="hx-revisit-input">' +
              '<input type="text" class="cast-input is-sm" data-revisit-input="' + esc(rd.id) + '" placeholder="追加一句回看感受…" value="' + esc(revDraft) + '">' +
              '<button class="glass-pill-btn is-sm" data-act="div-add-revisit" data-reading="' + esc(rd.id) + '">追加</button>' +
            '</div>' +
          '</div>' +
        '</article>' +
      '</div>'
    );
  }

  function renderReflectStage(widthPresetHtml) {
    var mode = state.aReflectTab || 'review';
    if (mode === 'divination') mode = 'liuyao';
    if (mode === 'liuyao') return renderReadingFolio(getReadingById(state.divination.activeReadingId), widthPresetHtml);
    if (mode === 'ziwei') {
      return (
        '<div class="inspector-head"><span class="section-label">紫微十二宫 · 标准方盘</span>' + widthPresetHtml + '</div>' +
        '<div class="inspector-body">' + renderZiweiBoard() + '</div>'
      );
    }
    if (mode === 'bazi') return renderBaziStage(widthPresetHtml);

    var rev = state.reflect;
    var cc = rev.crosscheck;
    var stages = [
      { key: 'seen', label: '看见' },
      { key: 'accepted', label: '认可想改' },
      { key: 'guiding', label: '送一程' },
      { key: 'released', label: '放下' }
    ];
    return (
      '<div class="inspector-head"><span class="section-label">互参 · 这一周的痕迹</span>' + widthPresetHtml + '</div>' +
      '<div class="inspector-body rf-insp">' +
        '<section class="rf-insp-sec">' +
          '<div class="section-label">真实痕迹 · 12/04 – 12/10</div>' +
          '<div class="rf-trace">' +
            rev.timeline.map(function (t) {
              var p = t.projectId ? getProject(t.projectId) : null;
              return (
                '<div class="rf-trace-row">' +
                  '<span class="rf-trace-date nums">' + esc(t.date) + '</span>' +
                  '<span class="rf-trace-main">' +
                    '<span class="rf-trace-text">' + esc(t.text) + '</span>' +
                    '<span class="rf-trace-meta">' + esc(t.kind) + (p ? '<span class="meta-dot">·</span><button class="text-link is-weak" data-act="a-open-project" data-project="' + esc(p.id) + '">' + esc(p.name) + '</button>' : '<span class="meta-dot">·</span><span>个人节律</span>') + '</span>' +
                  '</span>' +
                '</div>'
              );
            }).join('') +
          '</div>' +
        '</section>' +
        '<section class="rf-insp-sec">' +
          '<div class="rf-insp-head"><span class="section-label">期初前瞻 · 周卦回看对照</span><span class="faint-meta nums">' + esc(rev.outlookReview.createdAt) + ' · ' + esc(rev.outlookReview.frozenHash.slice(0, 8)) + '</span></div>' +
          '<div class="rf-strong">' + esc(rev.outlookReview.hexSummary) + '</div>' +
          '<div class="rf-soft">' + esc(rev.outlookReview.outlookText) + '</div>' +
          '<div class="rf-feel"><span class="faint-meta">结合这一周的感受</span>' +
            ['有感应', '没什么感觉', '还看不出来'].map(function (f) {
              return '<button class="habit-stage-btn' + (rev.outlookReview.feeling === f ? ' is-active' : '') + '" data-act="review-set-feeling" data-feeling="' + esc(f) + '">' + esc(f) + '</button>';
            }).join('') +
          '</div>' +
        '</section>' +
        '<section class="rf-insp-sec">' +
          '<div class="rf-insp-head"><span class="section-label">多视角互参</span><span class="faint-meta">' + esc(cc.promptVersion) + ' · ' + esc(cc.frozenHash.slice(0, 8)) + '</span></div>' +
          '<div class="cc-grid v7">' +
            '<div class="cc-col"><span class="section-label">对得上</span>' + cc.agreements.map(function (a) { return '<p>' + esc(a) + '</p>'; }).join('') + '</div>' +
            '<div class="cc-col"><span class="section-label">对不上 · 盲区</span>' + cc.divergences.map(function (d) { return '<p>' + esc(d) + '</p>'; }).join('') + cc.blindSpots.map(function (b) { return '<p class="is-soft">' + esc(b) + '</p>'; }).join('') + '</div>' +
          '</div>' +
        '</section>' +
        '<section class="rf-insp-sec">' +
          '<div class="section-label">正在练的功课 · 自 ' + esc(rev.practice.since) + '</div>' +
          '<div class="rf-strong">' + esc(rev.practice.title) + '</div>' +
          '<div class="rf-soft">' + esc(rev.practice.note) + '</div>' +
        '</section>' +
        '<section class="rf-insp-sec is-last">' +
          '<div class="section-label">惯性小环</div>' +
          rev.habits.map(function (h) {
            var idx = 0;
            stages.forEach(function (s, i) { if (s.key === h.stage) idx = i; });
            return (
              '<div class="rf-habit' + (h.stage === 'released' ? ' is-released' : '') + '">' +
                '<div class="rf-strong">' + esc(h.title) + '</div>' +
                '<div class="rf-loop"><span>' + esc(h.trigger) + '</span><span class="rf-loop-arrow">→</span><span>' + esc(h.reaction) + '</span><span class="rf-loop-arrow">→</span><span>' + esc(h.impact) + '</span></div>' +
                '<div class="rf-try">想试试：' + esc(h.newTry) + '</div>' +
                '<div class="rf-steps" role="group" aria-label="惯性小环进度">' +
                  stages.map(function (st, i) {
                    return '<button class="rf-step' + (i < idx ? ' is-past' : '') + (i === idx ? ' is-current' : '') + '" data-act="set-habit-stage" data-habit="' + esc(h.id) + '" data-stage="' + st.key + '"><span class="rf-step-dot"></span><span>' + esc(st.label) + '</span></button>';
                  }).join('') +
                '</div>' +
              '</div>'
            );
          }).join('') +
          '<p class="rf-quiet is-tight">' + esc(rev.loopNote || '') + '</p>' +
        '</section>' +
      '</div>'
    );
  }

  // ---- v7 · 人物拓扑活页 (KB Phase 2: people × matters) ----
  function renderPersonStage(pid, widthPresetHtml) {
    var p = getPerson(pid);
    if (!p) return '<div class="inspector-head"><span class="section-label">人物拓扑</span>' + widthPresetHtml + '</div><div class="inspector-body"></div>';
    var blockers = [];
    state.projects.forEach(function (proj) {
      getOpenBlockers(proj).forEach(function (ev) {
        if (ev.assignee === p.id || ev.watcher === p.id) blockers.push({ ev: ev, proj: proj, role: ev.assignee === p.id ? '指派' : '盯办' });
      });
    });
    var statusLabel = { open: '进行中', done: '已兑现', overdue: '已逾期' };
    return (
      '<div class="inspector-head"><span class="section-label">人物拓扑</span>' + widthPresetHtml + '</div>' +
      '<div class="inspector-body">' +
        '<article class="pt-folio">' +
          '<header class="pt-head">' +
            '<span class="pt-avatar">' + esc(p.name.slice(0, 1)) + '</span>' +
            '<div class="pt-id">' +
              '<h2 class="pt-name">' + esc(p.name) + '</h2>' +
              '<div class="pt-role">' + esc(p.role) + '<span class="meta-dot">·</span>' + esc(p.team) + (p.org && p.org !== p.team ? '<span class="meta-dot">·</span>' + esc(p.org) : '') + '</div>' +
            '</div>' +
            '<button class="glass-pill-btn is-sm" data-act="person-draft-dm" data-person="' + esc(p.id) + '">起草私聊</button>' +
          '</header>' +
          '<section class="pt-sec">' +
            '<div class="section-label">汇报与升级链</div>' +
            '<div class="pt-chain">' +
              p.chain.map(function (cid, i) {
                var c = getPerson(cid);
                if (!c) return '';
                var node = c.id === p.id
                  ? '<span class="pt-node is-self"><span class="pt-node-name">' + esc(c.name) + '</span><span class="pt-node-role">' + esc(c.role) + '</span></span>'
                  : '<button class="pt-node" data-act="open-person" data-person="' + esc(c.id) + '"><span class="pt-node-name">' + esc(c.name) + '</span><span class="pt-node-role">' + esc(c.role) + '</span></button>';
                return (i ? '<span class="pt-chain-arrow">' + ico('arrow', 12) + '</span>' : '') + node;
              }).join('') +
            '</div>' +
          '</section>' +
          '<section class="pt-sec">' +
            '<div class="section-label">关联项目与群</div>' +
            '<div class="pt-projects">' +
              p.projects.map(function (prid) {
                var pr = getProject(prid);
                if (!pr) return '';
                var g = getGroup(pr.groupId);
                var hc = pr.health === 'red' ? 'is-red' : (pr.health === 'amber' ? 'is-amber' : '');
                return '<button class="pt-proj" data-act="a-open-project" data-project="' + esc(pr.id) + '"><span class="pt-proj-name">' + esc(pr.name) + (hc ? '<span class="proj-health-dot ' + hc + '"></span>' : '') + '</span><span class="pt-proj-group">' + esc(g ? g.name : '') + '</span></button>';
              }).join('') +
            '</div>' +
            '<div class="pt-groups">' + p.groups.map(esc).join('<span class="meta-dot">·</span>') + '</div>' +
          '</section>' +
          '<section class="pt-sec">' +
            '<div class="section-label">未解卡点 · 指派给 TA 或由 TA 盯办<span class="heading-count nums">' + blockers.length + '</span></div>' +
            (blockers.length ? blockers.map(function (b) {
              return (
                '<div class="pt-blk" role="button" tabindex="0" data-act="open-event" data-event="' + esc(b.ev.id) + '">' +
                  '<span class="pt-blk-role">' + b.role + '</span>' +
                  '<span class="pt-blk-main">' +
                    '<span class="pt-blk-title">' + esc(b.ev.short || b.ev.title) + '<span class="pt-blk-proj">' + esc(b.proj.name) + '</span></span>' +
                    (b.ev.response ? '<span class="blk-resp ' + respCls(b.ev.response) + '"><span class="blk-resp-dot"></span>' + esc(b.ev.response.label) + '</span>' : '') +
                  '</span>' +
                '</div>'
              );
            }).join('') : '<div class="faint-meta">目前没有挂在 TA 名下的卡点。</div>') +
          '</section>' +
          '<section class="pt-sec">' +
            '<div class="section-label">近期承诺 · KB 追踪</div>' +
            (p.commitments.length ? p.commitments.map(function (c) {
              return (
                '<div class="pt-cm is-' + esc(c.status) + '">' +
                  '<span class="pt-cm-status">' + esc(statusLabel[c.status] || c.status) + '</span>' +
                  '<span class="pt-cm-main"><span class="pt-cm-text">' + esc(c.text) + '</span><span class="pt-cm-src">' + esc(c.due) + '<span class="meta-dot">·</span>' + esc(c.source) + '</span></span>' +
                '</div>'
              );
            }).join('') : '<div class="faint-meta">暂无可追踪的承诺。</div>') +
          '</section>' +
          '<footer class="pt-foot">人 × 事拓扑 · KB 实体关联 · 由事件原话、群成员关系与承诺追踪自动归纳</footer>' +
        '</article>' +
      '</div>'
    );
  }

  // ==========================================================================
  // Direction A · Narrative dossier, event evidence & standalone stages
  // ==========================================================================
  function renderEventEvidenceStage(eventId, widthPresetHtml) {
    var headRight = widthPresetHtml || '<button class="icon-btn" data-act="close-inspector" title="收起活页 (⌘\\)" aria-label="收起活页">' + ico('close', 14) + '</button>';
    var found = findEventById(eventId);
    if (!found) {
      return (
        '<div class="inspector-head">' +
          '<span class="section-label">事件原话与出处</span>' +
          headRight +
        '</div>' +
        '<div class="inspector-body"><div class="inspector-section" style="color:var(--ink-tertiary);">点击左侧任意事件查看原话与详情。</div></div>'
      );
    }
    var ev = found.event;
    var proj = found.project;
    var cat = eventCategoryMeta(ev);
    var linkedTodayItem = (state.todayItems || []).filter(function (ti) { return ti.eventId === ev.id && ti.status === 'pending'; })[0];

    var evidenceHtml = (ev.evidence || []).length ? (
      '<div style="display:flex;flex-direction:column;gap:8px;">' +
        '<span class="section-label">原始出处 · ' + esc(ev.channel || ev.source || '外部记录') + '</span>' +
        '<div class="evidence-msg-list">' +
          ev.evidence.map(function (m) {
            return (
              '<div class="evidence-msg">' +
                '<div class="evidence-msg-meta">' +
                  '<span class="evidence-speaker-wrap">' + linkifySpeaker(m.speaker) + '</span>' +
                  '<span class="nums" style="color:var(--ink-tertiary);font-size:12px;">' + esc(m.time) + '</span>' +
                '</div>' +
                '<div class="evidence-msg-body">' + esc(m.text) + '</div>' +
              '</div>'
            );
          }).join('') +
        '</div>' +
      '</div>'
    ) : '';

    var logHtml = ev.logExcerpt ? (
      '<div style="display:flex;flex-direction:column;gap:6px;">' +
        '<span class="section-label">现场日志 / 仓库摘录</span>' +
        '<pre class="evidence-log-block">' + esc(ev.logExcerpt) + '</pre>' +
      '</div>'
    ) : '';

    var blockerToggleHtml = ev.category === 'blocker' ? (
      '<div class="ev-blk-sec">' +
      ((ev.assignee || ev.response) ? (
        '<div class="ev-blk-track">' +
          '<span class="section-label">响应与指派</span>' +
          renderBlockerLine(ev) +
        '</div>'
      ) : '') +
      '<div class="ev-blk-state">' +
        '<span class="section-label">卡点状态</span>' +
        '<div class="habit-stages">' +
          [
            { k: 'unresolved', l: '未解决' },
            { k: 'waiting', l: '等对方' },
            { k: 'resolved', l: '已消解' }
          ].map(function (st) {
            var act = (ev.blockerStatus || 'unresolved') === st.k;
            return '<button class="habit-stage-btn' + (act ? ' is-active' : '') + '" data-act="set-event-blocker" data-event="' + esc(ev.id) + '" data-status="' + st.k + '">' + st.l + '</button>';
          }).join('') +
        '</div>' +
      '</div>' +
      '</div>'
    ) : '';

    var miscAssignHtml = !proj ? (
      '<div class="ev-misc-assign">' +
        '<span class="section-label">未归项</span>' +
        renderMiscSelects(ev) +
      '</div>'
    ) : '';

    return (
      '<div class="inspector-head">' +
        '<div style="display:flex;align-items:center;gap:8px;min-width:0;">' +
          '<span class="tl-cat ' + cat.cls + '">' + esc(cat.statusLabel ? (cat.label + ' · ' + cat.statusLabel) : cat.label) + '</span>' +
          '<span class="inspector-head-meta nums">' + esc(formatMenthaDate(ev.date) + (ev.time ? ' ' + ev.time : '')) + (proj ? ' · ' + esc(proj.name) : ' · 零散事件') + '</span>' +
        '</div>' +
        headRight +
      '</div>' +
      '<div class="inspector-body is-stage-flex">' +
        '<div style="flex:1;overflow-y:auto;">' +
          '<div class="evidence-folio">' +
            '<div class="evidence-head">' +
              '<div class="evidence-title">' + esc(ev.title) + '</div>' +
              (ev.summary ? '<div class="evidence-summary">' + esc(ev.summary) + '</div>' : '') +
              '<div class="evidence-source">' +
                esc(ev.source || '外部事件') + ' · ' + (ev.hasChat ? '已关联对话线程' : '真实世界事件，无代理对话') +
              '</div>' +
            '</div>' +
            blockerToggleHtml +
            evidenceHtml +
            logHtml +
            (ev.attribution ? (
              '<div style="display:flex;flex-direction:column;gap:5px;">' +
                '<span class="section-label">巡检归因</span>' +
                '<div class="evidence-attr-note">' + esc(ev.attribution) + '</div>' +
              '</div>'
            ) : '') +
            miscAssignHtml +
          '</div>' +
        '</div>' +
        '<div class="evidence-footer-actions">' +
          '<div style="display:flex;align-items:center;gap:8px;flex-wrap:wrap;">' +
            '<button class="glass-pill-btn is-sm is-primary" data-act="event-draft-reply" data-event="' + esc(ev.id) + '">起草回复</button>' +
            (ev.threadId && state.threads[ev.threadId]
              ? '<button class="glass-pill-btn is-sm" data-act="jump-thread" data-thread="' + esc(ev.threadId) + '">打开关联线程</button>'
              : '<button class="glass-pill-btn is-sm" data-act="event-spawn-thread" data-event="' + esc(ev.id) + '">就此开线程跟进</button>') +
          '</div>' +
          (linkedTodayItem
            ? '<button class="quiet-btn" data-act="dismiss-today-item" data-item="' + esc(linkedTodayItem.id) + '">标为已阅</button>'
            : '') +
        '</div>' +
      '</div>'
    );
  }

  function renderStandaloneArtifactStage(artifactId, widthPresetHtml) {
    var found = findAnyArtifactById(artifactId);
    if (!found) {
      return (
        '<div class="inspector-head">' +
          '<span class="section-label">产物预览</span>' +
          '<button class="icon-btn" data-act="close-inspector" title="收起活页" aria-label="收起活页">' + ico('close', 14) + '</button>' +
        '</div>' +
        '<div class="inspector-body"><div class="inspector-section" style="color:var(--ink-tertiary);">未找到对应产物。</div></div>'
      );
    }
    var art = found.artifact;
    var th = found.thread;
    var linkedEvFound = state.aActiveEventId ? findEventById(state.aActiveEventId) : null;
    var linkedEv = linkedEvFound ? linkedEvFound.event : null;
    var siblingArts = [];
    if (linkedEv && linkedEv.artifactId && linkedEv.secondaryArtifactId) {
      var a1 = findAnyArtifactById(linkedEv.artifactId);
      var a2 = findAnyArtifactById(linkedEv.secondaryArtifactId);
      if (a1) siblingArts.push(a1.artifact);
      if (a2) siblingArts.push(a2.artifact);
    }

    var viewerHtml = '';
    if (art.kind === 'briefing') viewerHtml = renderBriefingViewer(art, th);
    else if (art.kind === 'docx') viewerHtml = renderDocxArtifactViewer(art, th);
    else if (art.kind === 'html') viewerHtml = renderHtmlArtifactViewer(art, th);
    else if (art.kind === 'screenshots') viewerHtml = renderScreenshotArtifactViewer(art, th);
    else viewerHtml = renderDocArtifactViewer(art, th);

    var siblingStrip = siblingArts.length > 1 ? (
      '<div class="artifact-strip">' +
        siblingArts.map(function (sa) {
          var isAct = sa.id === art.id;
          var tag = sa.kind === 'html' ? 'HTML' : (sa.kind === 'docx' ? 'DOCX' : 'MD');
          return (
            '<button class="artifact-strip-item' + (isAct ? ' is-active' : '') + '" data-act="open-standalone-artifact" data-artifact="' + esc(sa.id) + '">' +
              '<span class="artifact-strip-name">' + esc(sa.name) + '</span>' +
              '<span class="artifact-kind-tag">' + tag + '</span>' +
            '</button>'
          );
        }).join('') +
      '</div>'
    ) : '';

    return (
      '<div class="inspector-head">' +
        '<div style="display:flex;align-items:center;gap:8px;min-width:0;overflow:hidden;">' +
          '<span class="inspector-head-title">' + artifactGlyph(art.kind) + '<span>' + esc(art.name) + '</span></span>' +
          (th && th.id !== 'main'
            ? '<button class="text-link is-weak" data-act="jump-thread" data-thread="' + esc(th.id) + '">原线程</button>'
            : '') +
        '</div>' +
        widthPresetHtml +
      '</div>' +
      '<div class="inspector-body is-stage-flex">' +
        siblingStrip +
        viewerHtml +
      '</div>'
    );
  }

  function renderOutboxInspectorStage(outboxId, widthPresetHtml) {
    var headRight = widthPresetHtml || '<button class="icon-btn" data-act="close-inspector" title="收起活页 (⌘\\)" aria-label="收起活页">' + ico('close', 14) + '</button>';
    var ob = getOutbox(outboxId);
    return (
      '<div class="inspector-head">' +
        '<span class="section-label">待批外发</span>' +
        headRight +
      '</div>' +
      '<div class="inspector-body is-outbox-body">' +
        (ob ? renderOutboxBand(ob, { compact: false }) : '<div class="inspector-section" style="color:var(--ink-tertiary);">草稿不存在。</div>') +
      '</div>'
    );
  }

  function renderWaitingInspectorStage(waitingId, widthPresetHtml) {
    var headRight = widthPresetHtml || '<button class="icon-btn" data-act="close-inspector" title="收起活页 (⌘\\)" aria-label="收起活页">' + ico('close', 14) + '</button>';
    var w = getWaiting(waitingId);
    return (
      '<div class="inspector-head">' +
        '<span class="section-label">待你拍板</span>' +
        headRight +
      '</div>' +
      '<div class="inspector-body">' +
        (w ? renderWaitingDetail(w) : '<div class="inspector-section" style="color:var(--ink-tertiary);">无待处理项。</div>') +
      '</div>'
    );
  }

  function renderMiscSelects(ev) {
    var grouped = (state.groups || []).map(function (g) {
      return '<optgroup label="' + esc(g.name) + '">' +
        state.projects.filter(function (p) { return p.groupId === g.id; }).map(function (p) {
          return '<option value="' + esc(p.id) + '">' + esc(p.name) + '</option>';
        }).join('') +
      '</optgroup>';
    }).join('');
    var ppl = state.people || {};
    var pplOpts = Object.keys(ppl).filter(function (k) { return ppl[k].org && ppl[k].org.indexOf('合作方') === -1; }).map(function (k) {
      return '<option value="' + esc(k) + '">' + esc(ppl[k].name + ' · ' + ppl[k].role) + '</option>';
    }).join('');
    return (
      '<label class="quiet-select"><select data-act="misc-assign" data-event="' + esc(ev.id) + '"><option value="">归入项目…</option>' + grouped + '</select><span class="quiet-select-chev">' + ico('updown', 12) + '</span></label>' +
      '<label class="quiet-select"><select data-act="misc-delegate" data-event="' + esc(ev.id) + '"><option value="">派人跟进…</option>' + pplOpts + '</select><span class="quiet-select-chev">' + ico('updown', 12) + '</span></label>'
    );
  }

  function renderSparkline(p) {
    return (
      '<span class="spark" aria-label="近 7 天动态">' +
        projectActivity7(p).map(function (d) {
          var tip = formatMenthaDate(d.date) + ' ' + V7_WEEK_LABEL[d.date] + ' · ' + (d.items.length ? (d.items.length + ' 条 · ' + d.items[0].title.slice(0, 20) + (d.items[0].title.length > 20 ? '…' : '')) : '无动静');
          var cls = 'spark-day lv-' + d.level + (d.tone ? ' tone-' + d.tone : '') + (d.date === '12-10' ? ' is-today' : '');
          return d.items.length
            ? '<button class="' + cls + '" data-act="matrix-jump-proj" data-project="' + esc(p.id) + '" data-date="' + d.date + '" data-tip="' + esc(tip) + '" aria-label="' + esc(tip) + '"><span class="spark-bar"></span></button>'
            : '<span class="' + cls + '" data-tip="' + esc(tip) + '"><span class="spark-bar"></span></span>';
        }).join('') +
      '</span>'
    );
  }

  function renderBoardRow(p) {
    var g = getGroup(p.groupId);
    var hc = p.health === 'red' ? 'is-red' : (p.health === 'amber' ? 'is-amber' : '');
    var blockers = getOpenBlockers(p).filter(function (b) { return b.response || b.assignee; });
    var blk = blockers[0];
    var running = getProjectThreads(p.id).filter(function (t) { return t.status === 'running'; }).length;
    return (
      '<div class="pb-row' + (hc ? ' ' + hc : '') + '">' +
        '<div class="pb-proj">' +
          '<button class="pb-name" data-act="a-open-project" data-project="' + esc(p.id) + '" title="打开项目档案">' + esc(p.name) + (hc ? '<span class="proj-health-dot ' + hc + '"></span>' : '') + '</button>' +
          '<span class="pb-group">' + esc(g ? g.name : '') + (running ? '<span class="meta-dot">·</span><span class="pb-running"><span class="tree-state is-running"></span>运行中 ' + running + '</span>' : '') + '</span>' +
        '</div>' +
        '<div class="pb-summary" title="' + esc(p.summaryLine || '') + '">' + esc(p.summaryLine || p.healthLabel || '') + '</div>' +
        '<div class="pb-blk">' + (blk
          ? '<span class="pb-blk-inner" data-act="open-event" data-event="' + esc(blk.id) + '" role="button" tabindex="0">' + renderBlockerLine(blk, { withTitle: true, compact: true, nudge: false }) + '</span>' + (blockers.length > 1 ? '<span class="pb-more">+' + (blockers.length - 1) + '</span>' : '')
          : '<span class="pb-none">无卡点</span>') +
        '</div>' +
        '<div class="pb-spark">' + renderSparkline(p) + '</div>' +
      '</div>'
    );
  }

  function renderTodayHome() {
    var pendingItems = getPendingTodayItems();
    var summary = state.todaySummary;
    var urgentCount = pendingItems.filter(function (it) { return it.tone === 'red'; }).length;
    var attention = state.projects.filter(projectNeedsAttention);
    var todayProj = state.projects.filter(projectHasToday);
    var activeThreads = getRunningThreads();
    var runningOnlyCount = activeThreads.filter(function (t) { return t.status === 'running'; }).length;
    var reviewOnlyCount = activeThreads.filter(function (t) { return t.status === 'review'; }).length;
    var tab = state.aBoardTab || 'attention';
    var narrow = state.aInspectorOpen;

    var pendingBandHtml = pendingItems.length ? (
      '<div class="today-action-list">' +
        pendingItems.map(function (item) {
          var isAct = state.aInspectorOpen && (
            (item.kind === 'outbox' && state.aInspectorMode === 'outbox' && state.aActiveOutboxId === item.outboxId) ||
            (item.kind === 'event' && state.aInspectorMode === 'event' && state.aActiveEventId === item.eventId) ||
            (item.kind === 'rule' && state.aInspectorMode === 'waiting' && state.aActiveWaitingId === item.waitingId)
          );
          var toneCls = item.tone === 'red' ? ' tone-red' : (item.tone === 'amber' ? ' tone-amber' : ' tone-neutral');
          var rowAct = item.kind === 'outbox'
            ? 'data-act="open-outbox-inspector" data-outbox="' + esc(item.outboxId) + '"'
            : (item.kind === 'event'
                ? 'data-act="open-event" data-event="' + esc(item.eventId) + '"'
                : 'data-act="open-waiting-inspector" data-waiting="' + esc(item.waitingId) + '"');
          var ob = item.kind === 'outbox' ? getOutbox(item.outboxId) : null;
          var evFound = item.kind === 'event' ? findEventById(item.eventId) : null;
          var rightBtns = '';
          if (item.kind === 'rule') {
            rightBtns = (
              '<div class="today-action-btns">' +
                '<button class="glass-pill-btn is-sm" data-act="accept-rule" data-waiting="' + esc(item.waitingId) + '">收进规则</button>' +
                '<button class="quiet-btn" data-act="ignore-rule" data-waiting="' + esc(item.waitingId) + '">忽略</button>' +
              '</div>'
            );
          } else {
            rightBtns = '<span class="today-action-cta">' + (item.kind === 'outbox' ? (ob && ob.version > 1 ? '核对 v' + ob.version : '核对并发出') : '看原话') + ico('arrow', 14) + '</span>';
          }
          return (
            '<div class="today-action-row' + toneCls + (isAct ? ' is-active' : '') + '" ' + rowAct + '>' +
              '<span class="today-action-mark"></span>' +
              '<div class="today-action-main">' +
                '<div class="today-action-title">' + esc(item.title) + '</div>' +
                '<div class="today-action-meta"><span class="today-action-tag">' + esc(item.tag) + '</span><span class="meta-dot">·</span><span>' + esc(item.meta) + '</span></div>' +
                (evFound && evFound.event.category === 'blocker' ? '<div class="today-action-blk">' + renderBlockerLine(evFound.event, { compact: true }) + '</div>' : '') +
              '</div>' +
              rightBtns +
            '</div>'
          );
        }).join('') +
      '</div>'
    ) : '<div class="today-empty">今日待定夺与待回事项已全部清空。</div>';

    var tabs = [
      { k: 'attention', l: '需关注', n: attention.length },
      { k: 'today', l: '今日有动静', n: todayProj.length },
      { k: 'all', l: '全部项目', n: state.projects.length },
      { k: 'group', l: '按分组', n: null }
    ];
    var urgency = function (p) { return p.health === 'red' ? 0 : (p.health === 'amber' ? 1 : 2); };
    var rowsHtml = '';
    if (tab === 'group') {
      rowsHtml = (state.groups || []).map(function (g) {
        var ps = state.projects.filter(function (p) { return p.groupId === g.id; });
        return '<div class="pb-group-head"><span>' + esc(g.name) + '</span><span class="nums">' + ps.length + '</span></div>' + ps.map(renderBoardRow).join('');
      }).join('');
    } else {
      var list = tab === 'attention' ? attention : (tab === 'today' ? todayProj : state.projects.slice());
      list = list.slice().sort(function (a, b) { return urgency(a) - urgency(b); });
      rowsHtml = list.map(renderBoardRow).join('');
    }

    var misc = state.miscEvents || [];
    var miscHtml = misc.length ? (
      '<section class="today-band">' +
        '<div class="band-head"><h2 class="dossier-sec-heading">未归项事件<span class="heading-count nums">' + misc.length + '</span></h2><span class="band-hint">巡检没有强行归项，一键归入或派人跟进</span></div>' +
        '<div class="misc-list">' +
          misc.map(function (ev) {
            return (
              '<div class="misc-row">' +
                '<div class="misc-main" role="button" tabindex="0" data-act="open-event" data-event="' + esc(ev.id) + '">' +
                  '<span class="misc-title">' + esc(ev.title) + '</span>' +
                  '<span class="misc-meta">' + esc(ev.source) + '<span class="meta-dot">·</span><span class="nums">' + esc(formatMenthaDate(ev.date) + ' ' + ev.time) + '</span></span>' +
                '</div>' +
                '<div class="misc-actions">' + renderMiscSelects(ev) + '</div>' +
              '</div>'
            );
          }).join('') +
        '</div>' +
      '</section>'
    ) : '';

    return (
      '<main class="dir-a-main">' +
        '<div class="dir-a-header is-editorial">' +
          '<div class="dir-a-header-left"></div>' +
          '<div class="dir-a-header-right">' +
            (state.aInspectorOpen ? '<button class="icon-btn" data-act="close-inspector" title="收起活页" aria-label="收起活页">' + ico('panel') + '</button>' : '') +
          '</div>' +
        '</div>' +
        '<div class="dossier-stage">' +
          '<div class="dossier-scroll" id="main-stream">' +
            '<div class="dossier-folio is-today">' +
              '<header class="page-head">' +
                '<div class="page-eyebrow nums">' + esc(summary.dateLabel) + '</div>' +
                '<h1 class="dossier-h1">今日</h1>' +
                '<p class="page-lede">' + (pendingItems.length
                  ? pendingItems.length + ' 件事等你定夺' + (urgentCount ? '，其中 ' + urgentCount + ' 件现场紧急' : '')
                  : '今天没有等你定夺的事') +
                  '<span class="lede-soft">' + state.projects.length + ' 个项目中 ' + attention.length + ' 个需关注，' + runningOnlyCount + ' 条线程运行中' + (reviewOnlyCount ? '、' + reviewOnlyCount + ' 条待复核' : '') + '</span></p>' +
              '</header>' +

              '<section class="today-band">' +
                '<div class="band-head">' +
                  '<h2 class="dossier-sec-heading">待你定夺</h2>' +
                  '<span class="band-hint">点开在右侧活页核对，可让 AI 改稿，确认后亲手发出</span>' +
                '</div>' +
                pendingBandHtml +
              '</section>' +

              '<section class="today-band">' +
                '<div class="band-head"><h2 class="dossier-sec-heading">早报</h2><span class="band-hint nums">07:55 生成</span></div>' +
                '<p class="briefing-prose">' + esc(summary.verdict) + '</p>' +
                '<div class="today-hex-line">' +
                  '<span class="whisper-mark">' + ico('lens', 14) + '</span>' +
                  '<span class="today-hex-k">今日一卦</span>' +
                  '<span class="whisper-text">' + esc(summary.privateWhisper) + '</span>' +
                  '<button class="text-link is-weak" data-act="open-reading-inline" data-reading="rd-day-1210">看卦象</button>' +
                '</div>' +
              '</section>' +

              '<section class="today-band">' +
                '<div class="band-head pb-head">' +
                  '<h2 class="dossier-sec-heading">项目<span class="heading-count nums">' + state.projects.length + '</span></h2>' +
                  '<div class="pb-tabs" role="tablist">' +
                    tabs.map(function (t) {
                      return '<button class="pb-tab' + (tab === t.k ? ' is-active' : '') + '" role="tab" data-act="board-tab" data-tab="' + t.k + '">' + t.l + (t.n != null ? '<span class="pb-tab-n nums">' + t.n + '</span>' : '') + '</button>';
                    }).join('') +
                  '</div>' +
                '</div>' +
                '<div class="pboard' + (narrow ? ' is-narrow' : '') + '">' +
                  '<div class="pb-row is-head">' +
                    '<div>项目 · 分组</div><div class="pb-summary">现状</div><div>卡点 · 响应与指派</div>' +
                    '<div class="pb-spark-head nums"><span>12-04</span><span>近 7 天</span><span>12-10</span></div>' +
                  '</div>' +
                  rowsHtml +
                '</div>' +
              '</section>' +

              miscHtml +
            '</div>' +
          '</div>' +
        '</div>' +
      '</main>'
    );
  }

  function renderMainChat() {
    var th = state.threads['main'];
    var artCount = getThreadArtifacts(th).length;
    return (
      '<main class="dir-a-main">' +
        '<div class="dir-a-header">' +
          '<div class="dir-a-header-left">' +
            '<span class="dir-a-header-title">主对话</span>' +
            '<span class="crumb-weak hide-narrow">与飞书私聊同步 · 跨项目陪伴</span>' +
          '</div>' +
          '<div class="dir-a-header-right">' +
            '<button class="quiet-btn' + (state.aInspectorOpen ? ' is-on' : '') + '" data-act="toggle-inspector" title="' + (state.aInspectorOpen ? '收起' : '打开') + '右侧活页 (⌘\\\\)">' +
              ico('panel') + '<span>活页</span>' + (!state.aInspectorOpen && artCount ? '<span class="quiet-count nums">' + artCount + '</span>' : '') +
            '</button>' +
          '</div>' +
        '</div>' +
        '<div class="thread-stage">' +
          '<div class="thread-stream" id="main-stream"><div class="thread-stream-inner">' +
            '<div class="main-chat-day"><span>12月10日 · 周四</span></div>' +
            renderThreadMessages(th) +
          '</div></div>' +
          renderFloatingComposer(th) +
        '</div>' +
      '</main>'
    );
  }

  function renderDossierMetaRow(proj) {
    var groupSel = (
      '<label class="quiet-select is-inline" title="调整项目分组">' +
        '<span class="quiet-select-k">分组</span>' +
        '<select data-act="set-project-group" data-project="' + esc(proj.id) + '">' +
          (state.groups || []).map(function (g) { return '<option value="' + esc(g.id) + '"' + (proj.groupId === g.id ? ' selected' : '') + '>' + esc(g.name) + '</option>'; }).join('') +
        '</select>' +
        '<span class="quiet-select-chev">' + ico('updown', 12) + '</span>' +
      '</label>'
    );
    var people = (proj.keyPeople || []).map(function (id) { return personLink(id); }).join('<span class="meta-dot">·</span>');
    var related = (proj.related || []).map(function (rid) {
      var rp = getProject(rid);
      return rp ? '<button class="text-link is-weak" data-act="a-open-project" data-project="' + esc(rp.id) + '">' + esc(rp.name) + '</button>' : '';
    }).join('<span class="meta-dot">·</span>');
    return (
      '<div class="dossier-meta-row">' +
        groupSel +
        (people ? '<span class="dm-sep"></span><span class="dm-k">关键人</span>' + people : '') +
        (related ? '<span class="dm-sep"></span><span class="dm-k">关联项目</span>' + related : '') +
      '</div>'
    );
  }

  function renderProjectDossier(proj) {
    var def = proj.definition || { summary: proj.channelSummary || '', sources: proj.path || '', updatedAt: '刚刚' };
    var verd = proj.verdict || { tone: 'normal', text: '当前无异常摘要。', refs: [] };
    var healthCls = proj.health === 'red' ? 'is-red' : (proj.health === 'amber' ? 'is-amber' : 'is-normal');
    var projPendingOutbox = getProjectOutbox(proj.id).filter(function (o) { return o.status === 'queued_unsent'; });

    var allEvents = (proj.events || []).slice();
    getProjectReadings(proj.id).forEach(function (rd) {
      var dt = String(rd.date || '').split(' ');
      allEvents.push({
        id: 'lens-' + rd.id, virtual: true, readingId: rd.id, date: dt[0], dayLabel: '', time: dt[1] || '',
        category: 'lens', title: '六爻参看：' + (rd.topic || rd.title),
        summary: rd.mainHex + ' → ' + rd.changedHex + ' · 冻结 ' + String(rd.frozenHash).slice(0, 8) + (rd.revisits && rd.revisits.length ? ' · 已回看' : ''),
        source: '复盘与镜头'
      });
    });
    ((state.reflect && state.reflect.timeline) || []).forEach(function (t, i) {
      if (t.projectId !== proj.id) return;
      var dt = String(t.date || '').split(' ');
      allEvents.push({
        id: 'review-' + i, virtual: true, isReview: true, date: dt[0], dayLabel: '', time: dt[1] || '',
        category: 'review', title: '周复盘提及：' + t.kind, summary: t.text, source: '第 50 周复盘'
      });
    });
    allEvents.forEach(function (ev, i) { ev._ord = i; });
    allEvents.sort(function (a, b) {
      var ka = (a.date || '') + ' ' + (a.time === '刚刚' ? '99:99' : (a.time || ''));
      var kb = (b.date || '') + ' ' + (b.time === '刚刚' ? '99:99' : (b.time || ''));
      return ka < kb ? 1 : (ka > kb ? -1 : a._ord - b._ord);
    });
    allEvents.forEach(function (ev) { if (!ev.dayLabel) ev.dayLabel = V7_WEEK_LABEL[ev.date] || ''; });
    var tlFilter = state.aTimelineFilter || 'all';
    var filteredEvents = allEvents.filter(function (ev) {
      if (tlFilter === 'blockers') return ev.category === 'blocker' && ev.blockerStatus !== 'resolved';
      if (tlFilter === 'decisions') return ev.category === 'decision' || ev.category === 'progress';
      if (tlFilter === 'lens') return ev.category === 'lens' || ev.category === 'review';
      return true;
    });
    var dayGroups = groupEventsByDate(filteredEvents);

    var draftVal = state.composerDrafts['dossier:' + proj.id] || '';
    var intent = state.aDossierComposerIntent || 'thread';

    var pendingStripHtml = (
      '<div class="verdict-pending-list">' +
        (projPendingOutbox.length ? projPendingOutbox.map(function (ob) {
          var isAct = state.aInspectorOpen && state.aInspectorMode === 'outbox' && state.aActiveOutboxId === ob.id;
          return (
            '<button class="verdict-pending-strip tone-amber' + (isAct ? ' is-active' : '') + '" data-act="open-outbox-inspector" data-outbox="' + esc(ob.id) + '">' +
              '<span class="today-action-mark"></span>' +
              '<span class="verdict-pending-left">' +
                '<span class="verdict-pending-title">' + esc(ob.title) + '</span>' +
                '<span class="verdict-pending-tag">' + (ob.identity === 'owner' ? '待批草稿 · 以我名义' : '待批草稿 · 机器人') + '</span>' +
              '</span>' +
              '<span class="today-action-cta">核对并发出' + ico('arrow', 14) + '</span>' +
            '</button>'
          );
        }).join('') : (
          '<button class="verdict-pending-strip tone-neutral" data-act="dossier-quick-sync" data-project="' + esc(proj.id) + '">' +
            '<span class="today-action-mark"></span>' +
            '<span class="verdict-pending-left">' +
              '<span class="verdict-pending-title">起草「' + esc(proj.name) + '」今日进展同步</span>' +
              '<span class="verdict-pending-tag">一键动作 · 入待批</span>' +
            '</span>' +
            '<span class="today-action-cta">起草' + ico('arrow', 14) + '</span>' +
          '</button>'
        )) +
      '</div>'
    );

    return (
      '<main class="dir-a-main">' +
        '<div class="dir-a-header is-editorial">' +
          '<div class="dir-a-header-left">' +
            '<span class="crumb-weak">项目</span><span class="crumb-sep">/</span><span class="crumb-weak">' + esc(proj.domainLabel || '项目档案') + '</span>' +
          '</div>' +
          '<div class="dir-a-header-right">' +
            '<button class="quiet-btn" data-act="run-patrol" data-project="' + esc(proj.id) + '" title="重读各来源并刷新档案">' + ico('refresh', 14) + '<span>巡检</span></button>' +
            '<button class="quiet-btn" data-act="new-thread" data-project="' + esc(proj.id) + '">' + ico('plus', 14) + '<span>新线程</span></button>' +
            (state.aInspectorOpen ? '<button class="icon-btn" data-act="close-inspector" title="收起活页" aria-label="收起活页">' + ico('panel') + '</button>' : '') +
          '</div>' +
        '</div>' +
        '<div class="dossier-stage">' +
          '<div class="dossier-scroll" id="main-stream">' +
            '<div class="dossier-folio">' +

              // Section 1 · 项目定义（背景与边界）
              '<section class="dossier-head-sec">' +
                '<div class="page-eyebrow-row">' +
                  '<span class="page-eyebrow"><span class="status-text ' + healthCls + '"><span class="proj-health-dot ' + healthCls + '"></span>' + esc(proj.healthLabel || '推进中') + '</span><span class="meta-dot">·</span>归纳于 ' + esc(def.updatedAt || '刚刚') + '</span>' +
                  (!state.aEditingDef ? (
                    '<span class="page-eyebrow-actions">' +
                      '<button class="text-link is-weak" data-act="toggle-def-collapse">' + (state.aDefCollapsed ? '展开背景' : '收起背景') + '</button>' +
                      '<button class="text-link is-weak" data-act="start-edit-def" data-project="' + esc(proj.id) + '">编辑</button>' +
                    '</span>'
                  ) : '') +
                '</div>' +
                '<h1 class="dossier-h1">' + esc(proj.name) + '</h1>' +
                renderDossierMetaRow(proj) +
                (state.aEditingDef ? (
                  '<div class="def-edit-wrap">' +
                    '<textarea class="dossier-def-editor" data-def-editor="true">' + esc(state.aDefDraft) + '</textarea>' +
                    '<div class="def-edit-actions">' +
                      '<button class="quiet-btn" data-act="cancel-edit-def">取消</button>' +
                      '<button class="glass-pill-btn is-sm is-primary" data-act="save-edit-def" data-project="' + esc(proj.id) + '">保存项目定义</button>' +
                    '</div>' +
                  '</div>'
                ) : (!state.aDefCollapsed ? '<p class="dossier-def-prose">' + esc(def.summary) + '</p>' : '')) +
                (!state.aDefCollapsed ? '<div class="dossier-sources-line"><span class="sources-label">来源</span>' + esc(String(def.sources || '').replace(/^来源[:：]\s*/, '')) + '</div>' : '') +
              '</section>' +

              // Section 2 · 现状判断（Current Verdict）
              '<section class="dossier-verdict-sec">' +
                '<h2 class="dossier-sec-heading">现状判断</h2>' +
                '<p class="verdict-prose">' + esc(verd.text) + '</p>' +
                ((verd.refs && verd.refs.length) ? (
                  '<div class="verdict-refs">' +
                    verd.refs.map(function (ref) {
                      if (ref.kind === 'artifact') {
                        return '<button class="verdict-ref-btn" data-act="open-standalone-artifact" data-artifact="' + esc(ref.artifactId) + '">' + esc(ref.label) + ico('external', 12) + '</button>';
                      }
                      return '<button class="verdict-ref-btn" data-act="open-event" data-event="' + esc(ref.eventId) + '">' + esc(ref.label) + ico('arrow', 12) + '</button>';
                    }).join('') +
                  '</div>'
                ) : '') +
                pendingStripHtml +
              '</section>' +

              // Section 3 · Changelog 事件时间线（一行一天，最近的在上）
              '<section class="dossier-tl-sec">' +
                '<div class="tl-toolbar">' +
                  '<h2 class="dossier-sec-heading tl-toolbar-title">事件时间线<span class="heading-count nums">' + filteredEvents.length + '</span></h2>' +
                  '<div class="tl-filters">' +
                    '<button class="tl-filter-btn' + (tlFilter === 'all' ? ' is-active' : '') + '" data-act="set-tl-filter" data-filter="all">全部</button>' +
                    '<button class="tl-filter-btn' + (tlFilter === 'blockers' ? ' is-active' : '') + '" data-act="set-tl-filter" data-filter="blockers">卡点</button>' +
                    '<button class="tl-filter-btn' + (tlFilter === 'decisions' ? ' is-active' : '') + '" data-act="set-tl-filter" data-filter="decisions">决定与推进</button>' +
                    (allEvents.some(function (e) { return e.virtual; }) ? '<button class="tl-filter-btn' + (tlFilter === 'lens' ? ' is-active' : '') + '" data-act="set-tl-filter" data-filter="lens">参看与复盘</button>' : '') +
                  '</div>' +
                '</div>' +
                (dayGroups.length ? dayGroups.map(function (grp) {
                  var isToday = grp.dayLabel === '今天' || grp.date === '12-10';
                  var isHl = state.aHighlightDate === grp.date;
                  var dateDisp = formatMenthaDate(grp.date);

                  return (
                    '<div class="tl-day-row' + (isToday ? ' is-today' : '') + (isHl ? ' is-highlighted' : '') + '" id="tl-day-' + esc(proj.id) + '-' + esc(grp.date) + '">' +
                      '<div class="tl-date-col">' +
                        '<div class="tl-date-sticky">' +
                          '<span class="tl-date-main nums">' + esc(dateDisp) + '</span>' +
                          (grp.dayLabel ? '<span class="tl-date-sub">' + esc(grp.dayLabel) + '</span>' : '') +
                        '</div>' +
                      '</div>' +
                      '<div class="tl-events-col">' +
                        grp.items.map(function (ev) {
                          var cat = eventCategoryMeta(ev);
                          var isEvAct = state.aInspectorOpen && (state.aActiveEventId === ev.id || (ev.readingId && state.aInspectorMode === 'reading' && state.aActiveReadingId === ev.readingId));
                          var isResolvedBlocker = ev.category === 'blocker' && ev.blockerStatus === 'resolved';
                          var catLabel = cat.statusLabel ? (cat.label + ' · ' + cat.statusLabel) : cat.label;
                          var rowAct = ev.readingId
                            ? 'data-act="open-reading-inline" data-reading="' + esc(ev.readingId) + '"'
                            : (ev.isReview ? 'data-act="open-review-tab"' : 'data-act="open-event" data-event="' + esc(ev.id) + '"');
                          return (
                            '<div class="tl-event-row' + (isEvAct ? ' is-active' : '') + (isResolvedBlocker ? ' is-resolved-blocker' : '') + (ev.virtual ? ' is-virtual' : '') + '" role="button" tabindex="0" ' + rowAct + '>' +
                              '<span class="tl-event-title">' + esc(ev.title) + '</span>' +
                              (ev.summary ? '<span class="tl-event-sub">' + esc(ev.summary) + '</span>' : '') +
                              (ev.category === 'blocker' && !isResolvedBlocker && (ev.assignee || ev.response) ? renderBlockerLine(ev) : '') +
                              '<span class="tl-event-meta">' +
                                '<span class="tl-cat ' + cat.cls + '">' + esc(catLabel) + '</span>' +
                                (ev.source ? '<span class="meta-dot">·</span><span>' + esc(String(ev.source).indexOf(cat.label + ' · ') === 0 ? String(ev.source).slice(cat.label.length + 3) : ev.source) + '</span>' : '') +
                                (ev.time ? '<span class="meta-dot">·</span><span class="nums">' + esc(ev.time) + '</span>' : '') +
                              '</span>' +
                            '</div>'
                          );
                        }).join('') +
                      '</div>' +
                    '</div>'
                  );
                }).join('') : '<div class="tl-empty">当前筛选条件下没有匹配事件。</div>') +
              '</section>' +

            '</div>' +
          '</div>' +

          // Floating composer for Project Dossier
          '<div class="glass-composer">' +
            '<textarea class="composer-input" rows="1" data-composer-lane="dossier:' + esc(proj.id) + '" placeholder="' + (intent === 'note' ? '记一笔今天的决定，会写进时间线…' : '问进展，或派活开一条新线程…') + '">' + esc(draftVal) + '</textarea>' +
            '<div class="composer-bar">' +
              '<div class="composer-left">' +
                '<div class="composer-intent-toggle">' +
                  '<button class="composer-intent-btn' + (intent === 'thread' ? ' is-active' : '') + '" data-act="set-dossier-intent" data-intent="thread">派活开线程</button>' +
                  '<button class="composer-intent-btn' + (intent === 'note' ? ' is-active' : '') + '" data-act="set-dossier-intent" data-intent="note">记一笔决定</button>' +
                '</div>' +
              '</div>' +
              '<div class="composer-right">' +
                '<span class="composer-hint nums">⌘↵</span>' +
                '<button class="send-btn" data-act="send-dossier-composer" data-project="' + esc(proj.id) + '" title="' + (intent === 'note' ? '记入时间线' : '开线程跟进') + ' (⌘Enter)" aria-label="发送">' + ico('send') + '</button>' +
              '</div>' +
            '</div>' +
          '</div>' +

        '</div>' +
      '</main>'
    );
  }

  function renderThreadWorkbench(proj, activeThread) {
    var artCount = getThreadArtifacts(activeThread).length;
    var hasSteps = !!(activeThread.steps && activeThread.steps.length);

    var metaLine = '';
    if (proj.kind !== 'non-code') {
      var parts = [activeThread.branch || proj.branch || 'main'];
      if (activeThread.pr) parts.push(activeThread.pr);
      if (activeThread.ci) parts.push(activeThread.ci);
      metaLine = esc(parts.join(' · '));
    }

    return (
      '<main class="dir-a-main">' +
        '<div class="dir-a-header">' +
          '<div class="dir-a-header-left">' +
            '<button class="thread-crumb-btn" data-act="a-open-project" data-project="' + esc(proj.id) + '" title="返回项目档案">' + esc(proj.name) + '</button>' +
            '<span class="crumb-sep">/</span>' +
            '<span class="dir-a-header-title" title="' + esc(activeThread.title) + '">' + esc(activeThread.title) + '</span>' +
            (metaLine ? '<span class="thread-meta-mono hide-narrow" title="' + metaLine + '">' + metaLine + '</span>' : '') +
          '</div>' +
          '<div class="dir-a-header-right">' +
            (activeThread.parentId && activeThread.status === 'running'
              ? '<button class="quiet-btn is-danger" data-act="cancel-worker" data-thread="' + esc(activeThread.id) + '">' + ico('stop', 14) + '<span>取消</span></button>'
              : '') +
            '<button class="quiet-btn' + (state.aInspectorOpen ? ' is-on' : '') + '" data-act="toggle-inspector" title="' + (state.aInspectorOpen ? '收起' : '打开') + '右侧活页 (⌘\\)">' +
              ico('panel') + '<span>活页</span>' + (!state.aInspectorOpen && artCount > 0 ? '<span class="quiet-count nums">' + artCount + '</span>' : '') +
            '</button>' +
          '</div>' +
        '</div>' +
        '<div class="thread-stage' + (hasSteps ? ' has-step-bar' : '') + '">' +
          '<div class="thread-stream" id="main-stream"><div class="thread-stream-inner">' + renderThreadMessages(activeThread) + '</div></div>' +
          (hasSteps ? renderLiveStepBar(activeThread) : '') +
          renderFloatingComposer(activeThread) +
        '</div>' +
      '</main>'
    );
  }

  function renderSidebarStateMark(t) {
    if (t.status === 'running') return '<span class="tree-state is-running" title="运行中"></span>';
    if (t.status === 'review') return '<span class="tree-state is-review" title="待复核"></span>';
    return '';
  }

  function renderProjectThreadTree(proj, isCurProj, filterText) {
    var pThreads = getProjectThreads(proj.id);
    var pinned = pThreads.filter(function (t) { return t.pinned && !t.parentId; });
    var roots = pThreads.filter(function (t) { return !t.pinned && !t.parentId; });
    var flat = [];
    pinned.concat(roots).forEach(function (t) {
      flat.push({ t: t, child: false });
      pThreads.filter(function (c) { return c.parentId === t.id; }).forEach(function (c) { flat.push({ t: c, child: true }); });
    });
    var q = String(filterText || '').trim().toLowerCase();
    var matchedThreads = q ? flat.filter(function (f) { return String(f.t.title || '').toLowerCase().indexOf(q) !== -1; }) : [];
    var showAll = !!state.aShowAllThreads[proj.id] || matchedThreads.length > 0;
    var visible = matchedThreads.length ? matchedThreads : flat;
    var LIMIT = 4;
    if (!showAll && visible.length > LIMIT) {
      var keep = {};
      var count = 0;
      visible.forEach(function (f) {
        var t = f.t;
        var important = t.pinned || t.status === 'running' || t.status === 'review' || (isCurProj && state.aProjectMode === 'thread' && state.aThreadId === t.id);
        if (important && count < LIMIT) { keep[t.id] = true; count++; }
      });
      visible.forEach(function (f) {
        if (count < LIMIT && !keep[f.t.id]) { keep[f.t.id] = true; count++; }
      });
      visible = visible.filter(function (f) { return keep[f.t.id]; });
    }
    var html = visible.map(function (f) {
      var t = f.t;
      var tActive = isCurProj && state.aProjectMode === 'thread' && state.aThreadId === t.id;
      return (
        '<button class="tree-thread-item' + (f.child ? ' is-child' : '') + (tActive ? ' is-active' : '') + (t.pinned ? ' is-pinned' : '') + '" data-act="a-open-thread" data-project="' + proj.id + '" data-thread="' + t.id + '" title="' + esc(t.title + (t.workerBadge ? ' · ' + t.workerBadge : '')) + '">' +
          '<span class="tree-thread-title">' + esc(t.title) + '</span>' +
          (t.pinned ? '<span class="tree-pin" title="常驻线程">' + ico('pin', 12) + '</span>' : '') +
          renderSidebarStateMark(t) +
        '</button>'
      );
    }).join('');
    if (!matchedThreads.length && flat.length > LIMIT) {
      html += state.aShowAllThreads[proj.id]
        ? '<button class="tree-more-btn" data-act="show-all-threads" data-project="' + proj.id + '">收起</button>'
        : '<button class="tree-more-btn" data-act="show-all-threads" data-project="' + proj.id + '">全部 ' + flat.length + ' 条线程<span class="tree-more-chev">' + ico('chevron', 11) + '</span></button>';
    }
    return html;
  }

  function renderSidebarGroupsHtml() {
    var filterText = String(state.aSidebarFilter || '').trim().toLowerCase();
    var isFiltering = !!filterText || state.aSidebarActiveOnly;

    function projMatchesFilter(p) {
      if (!filterText) return { visible: true, threadHit: false };
      var grp = getGroup(p.groupId);
      if (String(p.name).toLowerCase().indexOf(filterText) !== -1) return { visible: true, threadHit: false };
      if (String(p.domainLabel || '').toLowerCase().indexOf(filterText) !== -1) return { visible: true, threadHit: false };
      if (grp && String(grp.name || '').toLowerCase().indexOf(filterText) !== -1) return { visible: true, threadHit: false };
      var peopleHit = (p.keyPeople || []).some(function (pid) {
        var per = getPerson(pid);
        return per && (String(per.name).toLowerCase().indexOf(filterText) !== -1 || String(per.role || '').toLowerCase().indexOf(filterText) !== -1);
      });
      if (peopleHit) return { visible: true, threadHit: false };
      var tHit = getProjectThreads(p.id).some(function (t) {
        return String(t.title || '').toLowerCase().indexOf(filterText) !== -1;
      });
      if (tHit) return { visible: true, threadHit: true };
      return { visible: false, threadHit: false };
    }

    var groupsHtml = (state.groups || []).map(function (g) {
      var ps = state.projects.filter(function (p) { return p.groupId === g.id; });
      var vis = [];
      ps.forEach(function (p) {
        if (state.aSidebarActiveOnly && !projectIsActive(p)) return;
        var m = projMatchesFilter(p);
        if (m.visible) vis.push({ proj: p, threadHit: m.threadHit });
      });
      if (isFiltering && !vis.length) return '';
      var collapsed = !filterText && !!state.aGroupCollapsed[g.id];
      var hot = ps.filter(projectNeedsAttention);
      var hotCls = hot.some(function (p) { return p.health === 'red'; }) ? 'is-red' : (hot.length ? 'is-amber' : '');
      return (
        '<div class="sb-group' + (collapsed ? ' is-collapsed' : '') + '">' +
          '<button class="sb-group-head" data-act="toggle-group" data-group="' + esc(g.id) + '" aria-expanded="' + (!collapsed) + '">' +
            '<span class="sb-group-chev">' + ico('chevron', 10) + '</span>' +
            '<span class="sb-group-name">' + esc(g.name) + '</span>' +
            '<span class="sb-group-count nums">' + (isFiltering ? vis.length + '/' : '') + ps.length + '</span>' +
            (collapsed && hotCls ? '<span class="proj-health-dot ' + hotCls + '"></span>' : '') +
          '</button>' +
          (collapsed ? '' : vis.map(function (entry) {
            var proj = entry.proj;
            var isCurProj = state.aRoute === 'project' && state.aProjectId === proj.id;
            var isDossierAct = isCurProj && state.aProjectMode === 'dossier';
            var hCls = proj.health === 'red' ? 'is-red' : (proj.health === 'amber' ? 'is-amber' : 'is-normal');
            var pThreads = getProjectThreads(proj.id);
            var isExpanded = !!(state.aExpandedProjects && state.aExpandedProjects[proj.id]) || entry.threadHit;
            return (
              '<div class="tree-proj-group' + (isCurProj ? ' is-current' : '') + (isExpanded ? ' is-expanded' : '') + '">' +
                '<div class="tree-proj-row v7' + (isDossierAct ? ' is-dossier-active' : '') + (isCurProj && !isDossierAct ? ' is-current' : '') + '">' +
                  (pThreads.length
                    ? '<button class="tree-proj-chev' + (isExpanded ? ' is-open' : '') + '" data-act="toggle-proj-threads" data-project="' + esc(proj.id) + '" aria-expanded="' + isExpanded + '" title="' + (isExpanded ? '折叠' : '展开') + '线程 (' + pThreads.length + ')">' + ico('chevron', 9) + '</button>'
                    : '<span class="tree-proj-chev-gap"></span>') +
                  '<button class="tree-proj-open-btn" data-act="a-open-project" data-project="' + proj.id + '" title="打开「' + esc(proj.name) + '」项目档案">' +
                    '<span class="tree-proj-name">' + esc(proj.name) + '</span>' +
                    (hCls !== 'is-normal' ? '<span class="proj-health-dot ' + hCls + '" title="' + esc(proj.healthLabel || '') + '"></span>' : '') +
                  '</button>' +
                  '<button class="tree-plus-btn" data-act="new-thread" data-project="' + proj.id + '" title="在 ' + esc(proj.name) + ' 中新建线程" aria-label="新建线程">' + ico('plus', 13) + '</button>' +
                '</div>' +
                (isExpanded && pThreads.length ? '<div class="tree-threads">' + renderProjectThreadTree(proj, isCurProj, filterText) + '</div>' : '') +
              '</div>'
            );
          }).join('')) +
        '</div>'
      );
    }).join('');
    return groupsHtml || '<div class="sb-empty">没有匹配的项目、线程或关键人</div>';
  }

  function updateSidebarGroupsInPlace() {
    var box = document.getElementById('sb-groups-container');
    if (box) {
      box.innerHTML = renderSidebarGroupsHtml();
    } else {
      render();
    }
  }

  function renderDirA() {
    var pendingTodayCount = getPendingTodayItems().length;
    var activeThread = getActiveDirAThread();
    var activeProj = getProject(state.aProjectId);
    var artCount = getThreadArtifacts(activeThread).length;
    var diffTotals = getDiffTotals(activeThread);

    var running = getRunningThreads();
    var runCount = running.filter(function (t) { return t.status === 'running'; }).length;
    var revCount = running.filter(function (t) { return t.status === 'review'; }).length;
    var activeCount = state.projects.filter(projectIsActive).length;

    var runningPopHtml = state.aRunningPopOpen ? (
      '<div class="run-pop glass-dialog" role="dialog" aria-label="运行中与待复核线程">' +
        '<div class="run-pop-head"><span>运行中 / 待复核</span><span class="nums">' + runCount + ' 运行 · ' + revCount + ' 复核</span></div>' +
        running.map(function (t) {
          var p = getProject(t.projectId);
          var isRev = t.status === 'review';
          var statusNote = isRev
            ? '待复核'
            : (t.workerBadge ? String(t.workerBadge).replace(/^.*?●\s*/, '').replace(/ · wt:.*$/, '') : '运行中');
          return (
            '<button class="run-pop-row" data-act="jump-thread" data-thread="' + esc(t.id) + '">' +
              '<span class="tree-state ' + (isRev ? 'is-review' : 'is-running') + '" title="' + (isRev ? '待复核' : '运行中') + '"></span>' +
              '<span class="run-pop-main"><span class="run-pop-title">' + esc(t.title) + '</span><span class="run-pop-meta">' + esc(p ? p.name : '') + '<span class="meta-dot">·</span><span class="' + (isRev ? 'run-pop-review-tag' : '') + '">' + esc(statusNote) + '</span></span></span>' +
              '<span class="run-pop-go">' + ico('arrow', 12) + '</span>' +
            '</button>'
          );
        }).join('') +
      '</div>'
    ) : '';

    var groupsHtml = renderSidebarGroupsHtml();

    var sidebarHtml = (
      '<aside class="dir-a-sidebar">' +
        '<div class="dir-a-sb-top">' +
          '<div class="dir-a-brand">' + Data.e3LogoSvg(18) + '<span>UnTread</span></div>' +
          renderThemeIconBtn() +
        '</div>' +
        '<button class="cmdk-flush-trigger" data-act="open-cmdk">' +
          '<span class="cmdk-flush-label">' + ico('search', 14) + '<span>搜索</span></span><kbd>⌘K</kbd>' +
        '</button>' +
        '<div class="dir-a-nav">' +
          '<button class="nav-row' + (state.aRoute === 'today' ? ' is-active' : '') + '" data-act="a-nav-today">' +
            '<span class="nav-row-left"><span class="nav-row-icon">' + ico('today') + '</span><span>今日</span></span>' +
            (pendingTodayCount > 0 ? '<span class="nav-count nums">' + pendingTodayCount + '</span>' : '') +
          '</button>' +
          '<button class="nav-row' + (state.aRoute === 'main' ? ' is-active' : '') + '" data-act="a-nav-main">' +
            '<span class="nav-row-left"><span class="nav-row-icon">' + ico('chat') + '</span><span>主对话</span></span>' +
            (state.threads.main && state.threads.main.status === 'running' ? '<span class="tree-state is-running"></span>' : '') +
          '</button>' +
          '<button class="nav-row' + (state.aRoute === 'reflect' ? ' is-active' : '') + '" data-act="a-nav-reflect">' +
            '<span class="nav-row-left"><span class="nav-row-icon">' + ico('moon') + '</span><span>复盘与镜头</span></span>' +
          '</button>' +

          '<div class="nav-divider sb-proj-divider">' +
            '<span class="nav-divider-label">项目<span class="sb-total nums">' + state.projects.length + '</span></span>' +
            '<span class="sb-divider-actions">' +
              '<span class="run-wrap">' +
                '<button class="sb-run-btn' + (state.aRunningPopOpen ? ' is-on' : '') + '" data-act="toggle-running-pop" title="跳到任一运行中的线程"><span class="tree-state is-running"></span><span>运行中</span><span class="nums">' + running.length + '</span></button>' +
              '</span>' +
              '<button class="icon-btn is-xs" data-act="open-local-dir" title="打开任意本地目录作为项目（无需 ut-project.yaml）" aria-label="打开目录">' + ico('plus', 14) + '</button>' +
            '</span>' +
          '</div>' +
          runningPopHtml +
          '<div class="sb-filter">' +
            '<span class="sb-filter-field">' + ico('filter', 12) + '<input type="text" data-sb-filter="true" placeholder="项目 / 线程 / 人" value="' + esc(state.aSidebarFilter || '') + '" aria-label="筛选项目、线程或关键人"></span>' +
            '<button class="sb-active-btn' + (state.aSidebarActiveOnly ? ' is-on' : '') + '" data-act="sidebar-active-only" title="只看需关注或有线程运行/待复核的项目">仅看活跃<span class="nums">' + activeCount + '</span></button>' +
          '</div>' +
          '<div id="sb-groups-container">' + groupsHtml + '</div>' +
        '</div>' +
        renderSeatFooter(false) +
      '</aside>'
    );

    // Center Main Canvas
    var mainHtml = '';
    if (state.aRoute === 'today') {
      mainHtml = renderTodayHome();
    } else if (state.aRoute === 'main') {
      mainHtml = renderMainChat();
    } else if (state.aRoute === 'reflect') {
      mainHtml = renderReflectCenter();
    } else if (state.aProjectMode === 'thread') {
      mainHtml = renderThreadWorkbench(activeProj, activeThread);
    } else {
      mainHtml = renderProjectDossier(activeProj);
    }

    // Right-Hand On-Demand 活页 Stage
    var is55 = Math.abs(state.aStageRatio - 55) <= 3;
    var is70 = Math.abs(state.aStageRatio - 70) <= 3;
    var widthPresetHtml = (
      '<div class="stage-width-presets">' +
        '<div class="stage-ratio-seg" role="group" aria-label="活页宽度">' +
          '<button class="stage-preset-btn' + (is55 ? ' is-active' : '') + '" data-act="set-stage-ratio" data-ratio="55" title="分屏 55%">½</button>' +
          '<button class="stage-preset-btn' + (is70 ? ' is-active' : '') + '" data-act="set-stage-ratio" data-ratio="70" title="宽屏 70%">⅔</button>' +
        '</div>' +
        '<button class="icon-btn" data-act="close-inspector" title="收起活页 (⌘\\)" aria-label="收起活页">' + ico('close', 14) + '</button>' +
      '</div>'
    );

    var inspectorContent = '';
    if (state.aInspectorMode === 'person') {
      inspectorContent = renderPersonStage(state.aActivePersonId, widthPresetHtml);
    } else if (state.aInspectorMode === 'reading') {
      inspectorContent = renderReadingFolio(getReadingById(state.aActiveReadingId), widthPresetHtml);
    } else if (state.aRoute === 'reflect') {
      inspectorContent = renderReflectStage(widthPresetHtml);
    } else if (state.aInspectorMode === 'event') {
      inspectorContent = renderEventEvidenceStage(state.aActiveEventId, widthPresetHtml);
    } else if (state.aInspectorMode === 'artifact') {
      inspectorContent = renderStandaloneArtifactStage(state.aActiveArtifactId, widthPresetHtml);
    } else if (state.aInspectorMode === 'outbox') {
      inspectorContent = renderOutboxInspectorStage(state.aActiveOutboxId, widthPresetHtml);
    } else if (state.aInspectorMode === 'waiting') {
      inspectorContent = renderWaitingInspectorStage(state.aActiveWaitingId, widthPresetHtml);
    } else {
      var files = activeThread.files || [];
      var fileIdx = Math.min(state.aSelectedFileIdx, Math.max(0, files.length - 1));
      var curFile = files[fileIdx] || null;
      var changesLabel = diffTotals.count > 0
        ? '变更 <span class="mentha-tab-count">(+' + diffTotals.added + ' -' + diffTotals.removed + ')</span>'
        : '变更 <span class="mentha-tab-count">(0)</span>';

      var changesBody = (
        '<div class="inspector-body">' +
          (files.length ? (
            '<div style="display:flex;align-items:center;justify-content:space-between;padding:12px 16px 8px;">' +
              '<span class="section-label">本轮改动 ' + files.length + ' 个文件</span>' +
              '<div class="mentha-segmented">' +
                '<button class="mentha-seg-btn' + (state.aDiffMode === 'unified' ? ' is-active' : '') + '" data-act="set-diff-mode" data-mode="unified">Unified</button>' +
                '<button class="mentha-seg-btn' + (state.aDiffMode === 'split' ? ' is-active' : '') + '" data-act="set-diff-mode" data-mode="split">Split</button>' +
              '</div>' +
            '</div>' +
            '<div style="padding-bottom:8px;">' +
              files.map(function (f, i) {
                return (
                  '<button class="inspector-file-row' + (i === fileIdx ? ' is-active' : '') + '" data-act="select-diff-file" data-idx="' + i + '">' +
                    '<span style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap;">' + esc(f.path) + '</span>' +
                    '<span class="nums" style="flex-shrink:0;"><span class="diff-stat-add">+' + f.added + '</span> <span class="diff-stat-del">-' + f.removed + '</span></span>' +
                  '</button>'
                );
              }).join('') +
            '</div>' +
            renderDiffView(curFile, state.aDiffMode, false)
          ) : '<div class="inspector-section" style="color:var(--text-weak);font-size:13px;">当前线程尚无代码文件改动。</div>') +
          '<div class="inspector-section">' +
            '<div class="section-label">本轮快照 · 仅本地，不推远端</div>' +
            '<div style="display:flex;align-items:center;justify-content:space-between;gap:10px;flex-wrap:wrap;">' +
              '<code class="mono" style="font-size:12px;color:var(--text-strong);word-break:break-all;">' + esc(activeThread.snapshotRef) + '</code>' +
              '<button class="glass-pill-btn is-sm" data-act="rollback-snap" data-ref="' + esc(activeThread.snapshotRef) + '">↺ 一键回退</button>' +
            '</div>' +
          '</div>' +
          '<div class="inspector-section">' +
            '<div class="section-label">目标与进度</div>' +
            '<div style="font-size:13.5px;"><strong>目标：</strong>' + esc(activeThread.progress.goal) + '</div>' +
            '<div style="font-size:13.5px;color:var(--text-base);"><strong>已完成：</strong>' + esc(activeThread.progress.done) + '</div>' +
            '<div style="font-size:13.5px;color:var(--text-strong);"><strong>下一步：</strong>' + esc(activeThread.progress.next) + '</div>' +
          '</div>' +
        '</div>'
      );

      inspectorContent = (
        '<div class="inspector-head">' +
          '<div class="mentha-tabs">' +
            '<button class="mentha-tab' + (state.aInspectorTab === 'artifacts' ? ' is-active' : '') + '" data-act="a-insp-tab" data-tab="artifacts">产物 <span class="mentha-tab-count">(' + artCount + ')</span></button>' +
            (activeThread.id !== 'main' ? '<button class="mentha-tab' + (state.aInspectorTab === 'changes' ? ' is-active' : '') + '" data-act="a-insp-tab" data-tab="changes">' + changesLabel + '</button>' : '') +
          '</div>' +
          widthPresetHtml +
        '</div>' +
        (state.aInspectorTab === 'artifacts' ? renderArtifactsStageBody(activeThread) : changesBody)
      );
    }

    return (
      '<div class="dir-a-shell' + (state.aInspectorOpen ? '' : ' is-inspector-closed') + '">' +
        sidebarHtml +
        '<div class="dir-a-workspace" id="dir-a-workspace">' +
          mainHtml +
          '<div class="dir-a-splitter" data-splitter="dir-a" role="separator" aria-orientation="vertical" aria-label="拖动调整主舞台与活页比例" title="左右拖动调整比例">' +
            '<span class="dir-a-splitter-grip"></span>' +
          '</div>' +
          '<aside class="dir-a-inspector" id="dir-a-inspector" style="flex-basis:' + state.aStageRatio + '%;">' +
            inspectorContent +
          '</aside>' +
        '</div>' +
      '</div>'
    );
  }

  // ==========================================================================
  // Frosted GlassDialog Modals: ⌘K Command Palette, Seat/Pairing
  // ==========================================================================
  function getCmdkCommands() {
    var curThread = getActiveDirAThread();
    var cmds = [];

    // Artifacts quick jump
    getThreadArtifacts(curThread).forEach(function (a) {
      cmds.push({
        group: '活页产物',
        label: a.name + ' · ' + a.title,
        hint: a.kind === 'html' ? 'HTML WebView' : (a.kind === 'screenshots' ? '过程截图' : '文档'),
        act: 'cmdk-artifact',
        val: a.id
      });
    });

    cmds.push(
      { group: '活页与外观', label: '活页宽度 · 分屏 55%', hint: '55%', act: 'set-stage-ratio', val: '55' },
      { group: '活页与外观', label: '活页宽度 · 宽屏 70%', hint: '70%', act: 'set-stage-ratio', val: '70' },
      { group: '活页与外观', label: '切换 日间 / 夜间 模式', hint: state.theme, act: 'toggle-theme', val: '' },
      { group: '活页与外观', label: '色调 · 纯净石墨（中性默认）', hint: state.palette === 'graphite' ? '当前' : 'Graphite', act: 'switch-palette', val: 'graphite' },
      { group: '活页与外观', label: '色调 · 温润宣纸（暖石护眼）', hint: state.palette === 'paper' ? '当前' : 'Paper', act: 'switch-palette', val: 'paper' },
      { group: '核心导航', label: '打开「今日」（待你定夺 · 早报 · 项目总览）', hint: 'Today', act: 'cmdk-main', val: '' },
      { group: '核心导航', label: '打开「主对话」（与飞书私聊同步 · 跨项目陪伴）', hint: 'Main Chat', act: 'cmdk-main-chat', val: '' },
      { group: '核心导航', label: '打开「复盘与镜头 · 复盘」', hint: 'Review', act: 'cmdk-reflect-review', val: '' },
      { group: '核心导航', label: '打开「复盘与镜头 · 六爻」', hint: 'Liuyao', act: 'cmdk-reflect-div', val: '' },
      { group: '核心导航', label: '打开「复盘与镜头 · 紫微」', hint: 'Ziwei', act: 'cmdk-reflect-ziwei', val: '' },
      { group: '核心导航', label: '打开「复盘与镜头 · 八字」', hint: 'Bazi', act: 'cmdk-reflect-bazi', val: '' },
      { group: '核心导航', label: '打开 席位 · 节点探针 · 配对检视器', hint: 'Seat', act: 'open-seat', val: 'seat' }
    );

    state.outbox.forEach(function (ob) {
      if (ob.status === 'queued_unsent') {
        cmds.push({
          group: '待批草稿',
          label: ob.title + ' · ' + ob.channel,
          hint: ob.identity === 'owner' ? '以我名义' : '机器人',
          act: 'cmdk-outbox',
          val: ob.id
        });
      }
    });

    var ppl = state.people || {};
    Object.keys(ppl).forEach(function (pid) {
      var per = ppl[pid];
      cmds.push({
        group: '人物拓扑',
        label: per.name + ' · ' + per.role + '（' + per.team + '）',
        hint: '人物',
        act: 'cmdk-person',
        val: per.id
      });
    });

    state.projects.forEach(function (p) {
      cmds.push({ group: '项目档案与动作', label: '打开项目档案：' + p.name + '（' + (p.healthLabel || p.domainLabel || '项目') + '）', hint: 'Dossier', act: 'cmdk-proj', val: p.id });
      p.actions.forEach(function (a) {
        cmds.push({ group: '项目档案与动作', label: p.name + ' · ▶ ' + a.label, hint: a.node, act: 'cmdk-action', val: p.id + '|' + a.id });
      });
    });

    for (var tk in state.threads) {
      if (Object.prototype.hasOwnProperty.call(state.threads, tk) && tk !== 'main') {
        var t = state.threads[tk];
        var tp = t.projectId ? getProject(t.projectId) : null;
        cmds.push({ group: '线程', label: (tp ? tp.name : (t.projectId || '')) + ' / ' + t.title, hint: t.status === 'running' ? '运行中' : (t.status === 'review' ? '待复核' : t.agent), act: 'jump-thread', val: t.id });
      }
    }


    var q = (state.cmdkQuery || '').trim().toLowerCase();
    if (!q) return cmds;
    return cmds.filter(function (c) {
      return (c.label + ' ' + c.group + ' ' + c.hint).toLowerCase().indexOf(q) !== -1;
    });
  }

  function renderCmdkModal() {
    if (!state.cmdkOpen) return '';
    var list = getCmdkCommands();
    if (state.cmdkIndex >= list.length) state.cmdkIndex = 0;
    var grouped = {};
    list.forEach(function (item, idx) {
      if (!grouped[item.group]) grouped[item.group] = [];
      grouped[item.group].push({ item: item, idx: idx });
    });

    var rowsHtml = Object.keys(grouped).map(function (g) {
      return (
        '<div class="cmdk-group-title">' + esc(g) + '</div>' +
        grouped[g].map(function (entry) {
          var sel = entry.idx === state.cmdkIndex ? ' is-selected' : '';
          return (
            '<button class="cmdk-item' + sel + '" data-act="cmdk-exec" data-idx="' + entry.idx + '">' +
              '<span>' + esc(entry.item.label) + '</span>' +
              '<span class="cmdk-hint">' + esc(entry.item.hint) + '</span>' +
            '</button>'
          );
        }).join('')
      );
    }).join('');

    return (
      '<div class="modal-backdrop" data-act="close-modals">' +
        '<div class="cmdk-dialog glass-dialog">' +
          '<div class="cmdk-input-row">' +
            '<span class="cmdk-search-ico">' + ico('search') + '</span>' +
            '<input id="cmdk-input" class="cmdk-input" type="text" placeholder="搜索项目、线程、人物、待批草稿或命令…" value="' + esc(state.cmdkQuery) + '">' +
            '<kbd>Esc</kbd>' +
          '</div>' +
          '<div class="cmdk-results">' + (rowsHtml || '<div style="padding:22px;text-align:center;color:var(--ink-tertiary);font-size:12.5px;">未找到匹配命令</div>') + '</div>' +
          '<div class="cmdk-foot">' +
            '<span>↑↓ 选择 · Enter 执行</span>' +
            '<span>UnTread v0.30</span>' +
          '</div>' +
        '</div>' +
      '</div>'
    );
  }

  function renderSeatModal() {
    if (!state.seatModalOpen) return '';
    var s = state.seat;
    var isFb = s.mode === 'fallback';
    var body = '';

    if (state.seatModalTab === 'seat') {
      body = (
        '<div class="modal-band">' +
          '<div style="display:flex;align-items:center;justify-content:space-between;gap:12px;flex-wrap:wrap;">' +
            '<div>' +
              '<div style="display:flex;align-items:center;gap:8px;">' +
                '<span class="dot ' + (isFb ? 'dot-pending dot-pulse' : 'dot-online') + '"></span>' +
                '<strong style="font-size:14px;">' + (isFb ? 'VPS 兜底席位接管中 · claude-agent-acp' : 'Mac 主席位在线 · agy 暖会话') + '</strong>' +
                '<span class="meta-inline nums" style="color:var(--ink-tertiary);">epoch ' + s.epoch + '</span>' +
              '</div>' +
              '<p style="font-size:12px;color:var(--ink-secondary);margin-top:4px;">' +
                (isFb ? 'Mac 心跳超时 60s 后由 VPS 无头节点接手；Mac 连续在线 120s 后带反向交接切回并触发 D23 复核。' : '主节点健康，所有线程优先在 Mac 本地 worktree 执行，VPS 保持热备。') +
              '</p>' +
            '</div>' +
            '<button class="glass-pill-btn is-sm is-primary" data-act="toggle-seat-mode">' +
              (isFb ? '恢复 Mac 主席位' : '模拟切 VPS 兜底') +
            '</button>' +
          '</div>' +
          (isFb ? (
            '<div class="rule-notice is-pending" style="margin-top:6px;">' +
              '<strong>仅在 Mac 本机的未入库文件（兜底期标「等 Mac」）</strong>' +
              '<ul style="margin:2px 0 0 16px;list-style:disc;font-size:12px;">' +
                s.macOnlyFiles.map(function (f) { return '<li class="mono">' + esc(f) + '</li>'; }).join('') +
              '</ul>' +
            '</div>'
          ) : '') +
        '</div>' +
        '<div class="modal-band">' +
          '<div class="section-label">§4.5 外部 CLI 实测探针（只认握手，不认配置开关）</div>' +
          '<div>' +
            s.probes.map(function (pr) {
              return (
                '<div class="modal-row">' +
                  '<div class="mono" style="font-size:12px;"><strong>' + esc(pr.name) + '</strong> <span style="color:var(--ink-tertiary);">' + esc(pr.version) + '</span></div>' +
                  '<span class="meta-inline"><span class="dot dot-online"></span>' + esc(pr.state) + '</span>' +
                '</div>'
              );
            }).join('') +
          '</div>' +
        '</div>' +
        '<div class="modal-band">' +
          '<div class="section-label">roles.yaml 角色映射（D22 轻活工具隔离透明标示）</div>' +
          '<div>' +
            s.roles.map(function (r) {
              var warn = r.isLight && !r.toolsClosed;
              return (
                '<div class="modal-row">' +
                  '<div><code class="mono" style="font-weight:600;font-size:12px;">' + esc(r.role) + '</code> <span style="font-size:12px;color:var(--ink-secondary);">' + esc(r.desc) + '</span></div>' +
                  '<div style="display:flex;align-items:center;gap:10px;flex-shrink:0;">' +
                    '<span class="mono" style="font-size:11.5px;color:var(--ink-secondary);">' + esc(r.agent) + '</span>' +
                    (warn ? '<span class="meta-owner-lock" style="font-size:11px;"><span class="dot dot-pending"></span>工具未关</span>' : (r.isLight ? '<span class="meta-inline" style="font-size:11px;"><span class="dot dot-online"></span>工具已关</span>' : '')) +
                    (r.role === 'triage' ? '<button class="quiet-btn mono" style="font-size:11px;" data-act="toggle-triage-role">切换</button>' : '') +
                  '</div>' +
                '</div>'
              );
            }).join('') +
          '</div>' +
        '</div>'
      );
    } else if (state.seatModalTab === 'pairing') {
      body = (
        '<div class="modal-band">' +
          '<div class="section-label">G5 防脑裂 · 身份与加密通道</div>' +
          '<div style="font-size:13px;">主指纹：<code class="mono">' + esc(s.hubId) + '</code> · 通道：<span style="color:var(--status-online);font-weight:600;">' + esc(s.relayStatus) + '</span></div>' +
          '<div style="font-size:12px;color:var(--ink-secondary);">私钥存放：' + esc(s.keychain) + ' · 主断连时绝不静默改连别的主</div>' +
        '</div>' +
        '<div class="modal-band">' +
          '<div class="section-label">§4.4 已配对设备与版本对齐</div>' +
          '<div>' +
            s.devices.map(function (d) {
              return (
                '<div class="modal-row">' +
                  '<div>' +
                    '<div style="font-weight:600;font-size:12.5px;">' + esc(d.name) + ' <span class="mono" style="font-size:11px;font-weight:400;color:var(--ink-tertiary);">' + esc(d.role) + '</span></div>' +
                    '<div class="mono" style="font-size:11px;color:var(--ink-tertiary);margin-top:2px;">' + esc(d.version) + ' · ' + esc(d.lastSeen) + '</div>' +
                  '</div>' +
                  (d.aligned
                    ? '<span class="meta-inline"><span class="dot dot-online"></span>已对齐</span>'
                    : '<button class="glass-pill-btn is-sm is-primary" data-act="apply-update" data-waiting="w-5">还没装上 · 立即更新</button>') +
                '</div>'
              );
            }).join('') +
          '</div>' +
        '</div>' +
        '<div class="modal-band">' +
          '<div style="display:flex;align-items:center;justify-content:space-between;gap:12px;flex-wrap:wrap;">' +
            '<div>' +
              '<div style="font-weight:600;font-size:13px;">配对新设备（桌面端 / 安卓 S2）</div>' +
              '<div style="font-size:12px;color:var(--ink-secondary);margin-top:2px;">' + (s.pairInvite ? '一次性配对码：<code class="mono" style="color:var(--ink-primary);font-weight:600;">' + esc(s.pairInvite) + '</code>（5 分钟有效）' : '生成短期一次性邀请码，经 Noise NK 交换公钥') + '</div>' +
            '</div>' +
            '<button class="glass-pill-btn is-sm" data-act="gen-pair">生成配对码</button>' +
          '</div>' +
        '</div>'
      );
    } else {
      body = (
        '<div class="modal-band">' +
          '<div class="section-label">§4.3 长期规则只写一份</div>' +
          '<p style="font-size:12.5px;color:var(--ink-secondary);">真源存于主上 <code class="mono">agent-home</code> git，自动同步至各 agent 用户级规则 UT 管理段，不触碰任何业务仓库文件。</p>' +
          '<div class="rule-notice" style="font-size:12.5px;line-height:1.7;">' +
            '1. 先全景后细节，字少，不用比喻。<br>' +
            '2. 产出 HTML 保持独立完整网页比例，直接在活页 WebView 实时浏览，不压缩成对话框小组件。<br>' +
            '3. 以我名义发给别人的消息一律经 <code class="mono">untread.send</code> 入发件箱过审批卡。' +
          '</div>' +
        '</div>'
      );
    }

    return (
      '<div class="modal-backdrop is-centered" data-act="close-modals">' +
        '<div class="seat-modal glass-dialog">' +
          '<div class="seat-modal-head">' +
            '<div style="display:flex;align-items:center;gap:14px;height:100%;">' +
              Data.e3LogoSvg(18) +
              '<strong style="font-size:14px;font-weight:600;">席位 · 配对 · 设备</strong>' +
              '<div class="mentha-tabs">' +
                '<button class="mentha-tab' + (state.seatModalTab === 'seat' ? ' is-active' : '') + '" data-act="seat-tab" data-tab="seat">席位与探针</button>' +
                '<button class="mentha-tab' + (state.seatModalTab === 'pairing' ? ' is-active' : '') + '" data-act="seat-tab" data-tab="pairing">配对与版本</button>' +
                '<button class="mentha-tab' + (state.seatModalTab === 'rules' ? ' is-active' : '') + '" data-act="seat-tab" data-tab="rules">长期规则</button>' +
              '</div>' +
            '</div>' +
            '<button class="icon-btn" data-act="close-modals" data-close-modal="true" title="关闭 (Esc)" aria-label="关闭">' + ico('close', 14) + '</button>' +
          '</div>' +
          '<div class="seat-modal-body">' + body + '</div>' +
        '</div>' +
      '</div>'
    );
  }

  // ==========================================================================
  // Responsive 1280px Desktop Viewport Scaling Helper
  // ==========================================================================
  function syncDesktop1280Scale() {
    var vp = document.getElementById('webview-viewport');
    var stage = document.getElementById('webview-desktop-stage');
    var iframe = document.getElementById('artifact-iframe');
    if (!vp || !stage || !iframe || !vp.classList.contains('is-desktop')) return;

    var availW = Math.max(240, vp.clientWidth - 32);
    var availH = Math.max(320, vp.clientHeight - 32);
    var scale = Math.min(1, availW / 1280);
    var logicalH = Math.max(820, Math.round(availH / scale));

    stage.style.width = Math.round(1280 * scale) + 'px';
    stage.style.height = Math.round(logicalH * scale) + 'px';
    iframe.style.width = '1280px';
    iframe.style.height = logicalH + 'px';
    iframe.style.transform = 'scale(' + scale.toFixed(4) + ')';

    var badge = document.getElementById('desktop-scale-badge');
    if (badge) {
      badge.textContent = '1280px · ' + Math.round(scale * 100) + '%';
    }
  }

  window.addEventListener('resize', syncDesktop1280Scale);

  // ==========================================================================
  // Root Render (Preserves Conversation Scroll Position across Stage Changes!)
  // ==========================================================================
  function autoSizeComposer(el) {
    if (!el || el.tagName !== 'TEXTAREA') return;
    el.style.height = 'auto';
    el.style.height = Math.min(el.scrollHeight, 168) + 'px';
  }

  function render() {
    document.documentElement.setAttribute('data-theme', state.theme);
    document.documentElement.setAttribute('data-palette', state.palette);
    var root = document.getElementById('app-root');
    if (!root) return;

    var curContextKey = state.aRoute + '|' + state.aProjectId + '|' + state.aProjectMode + '|' + state.aThreadId + '|' + state.aReflectTab;
    var prevStream = document.getElementById('main-stream');
    var preservedScroll = (prevStream && curContextKey === lastThreadContextKey) ? prevStream.scrollTop : null;
    lastThreadContextKey = curContextKey;

    var stageHtml = renderDirA();
    root.innerHTML =
      '<div id="app-stage">' + stageHtml + '</div>' +
      renderCmdkModal() +
      renderSeatModal() +
      '<div id="toast-rack" class="toast-rack"></div>';

    renderToasts();

    var composerInputs = root.querySelectorAll('.composer-input');
    for (var ci = 0; ci < composerInputs.length; ci++) {
      if (composerInputs[ci].value) autoSizeComposer(composerInputs[ci]);
    }
    if (preservedScroll !== null) {
      var nextStream = document.getElementById('main-stream');
      if (nextStream) nextStream.scrollTop = preservedScroll;
    }

    if (state.aHtmlLens === 'desktop1280') {
      requestAnimationFrame(syncDesktop1280Scale);
    }

    if (state.cmdkOpen) {
      var input = document.getElementById('cmdk-input');
      if (input) {
        input.focus();
        input.setSelectionRange(input.value.length, input.value.length);
      }
    }
  }

  function clearStreamTimers() {
    streamTimers.forEach(function (id) { clearTimeout(id); });
    streamTimers = [];
  }

  function simulateStreamingReply(thread, promptText, isInterject, quotedRefs) {
    clearStreamTimers();
    thread.status = 'running';
    var replyId = 'm-stream-' + Date.now();
    var refSummary = (quotedRefs && quotedRefs.length)
      ? '已定位你引用的 ' + quotedRefs.map(function (r) { return '`' + r.label + '`'; }).join('、') + '：'
      : '';
    var chunks = isInterject
      ? [
          refSummary + '收到轮中插话，已同步调整本轮约束：',
          refSummary + '收到轮中插话，已同步调整本轮约束：\n- 保留现有接口签名，仅在 `outbox.rs` 与活页 WebView 补齐细节。\n- 已生成新本地快照 `refs/ut/snap/' + thread.id + '/e' + state.seat.epoch + '/13`，测试全部通过。'
        ]
      : [
          refSummary + '已收到指令，正在读取当前 worktree 上下文与活页产物…',
          refSummary + '已收到指令，正在读取当前 worktree 上下文与活页产物：\n- 校验关联文件与产物版本完成，变更已同步到右侧活页。\n- 未越权外发；如需通知协作群可一键生成草稿进发件箱。'
        ];
    var msg = {
      id: replyId,
      kind: 'assistant',
      author: thread.agent + (state.seat.mode === 'fallback' ? ' · VPS 兜底' : ' · Mac 主席位'),
      time: '刚刚',
      streaming: true,
      text: chunks[0],
      tools: [
        {
          id: 'tc-live-' + Date.now(),
          name: isInterject ? 'session/prompt' : 'untread.workspace_check',
          summary: isInterject ? '将插话与产物引用注入当前 ACP 会话' : '核对仓库状态与右侧活页产物',
          badge: 'ok · 210ms',
          input: promptText,
          output: 'git status clean; artifact stage synced.'
        }
      ]
    };
    thread.messages.push(msg);
    render();
    scrollStreamBottom();

    streamTimers.push(setTimeout(function () {
      if (thread.status !== 'running') return;
      msg.text = chunks[1];
      msg.streaming = false;
      thread.status = 'idle';
      render();
      scrollStreamBottom();
    }, 950));
  }

  function scrollStreamBottom() {
    var el = document.getElementById('main-stream');
    if (el) el.scrollTop = el.scrollHeight;
  }

  function spawnActionThread(projectId, actionId) {
    var proj = getProject(projectId);
    var act = null;
    for (var i = 0; i < proj.actions.length; i++) {
      if (proj.actions[i].id === actionId) act = proj.actions[i];
    }
    if (!act) return;

    if (act.id.indexOf('patrol') !== -1) {
      proj.patrol.updatedAt = '刚刚';
      pushToast(proj.name + ' 巡检完成，只读状态页已刷新', 'online');
      render();
      return;
    }

    var tid = 't-act-' + Date.now().toString(36);
    var newThread = {
      id: tid,
      projectId: proj.id,
      title: '动作 · ' + act.label,
      role: 'main',
      agent: state.seat.mode === 'fallback' ? 'claude-agent-acp' : 'agy',
      status: 'running',
      branch: proj.branch,
      worktree: '.ut-work/wt-' + tid.slice(-4),
      snapshotRef: 'refs/ut/snap/' + tid + '/e' + state.seat.epoch + '/1',
      progress: {
        goal: '执行 ut-project.yaml 动作：' + act.label,
        done: '已在 ' + act.node + ' 节点拉起命令',
        next: '等待输出收尾并汇总结果'
      },
      artifacts: [],
      files: [],
      messages: [
        {
          id: 'm-' + tid + '-1',
          kind: 'user',
          time: '刚刚',
          text: '▶ 触发一键动作「' + act.label + '」（' + act.cmd + '）'
        }
      ]
    };
    state.threads[tid] = newThread;
    proj.expanded = true;
    state.aExpandedProjects[proj.id] = true;
    state.aRoute = 'project';
    state.aProjectId = proj.id;
    state.aProjectMode = 'thread';
    state.aProjectTab = 'thread';
    state.aThreadId = tid;
    state.aInspectorMode = 'thread';

    pushToast('已在 ' + act.node + ' 启动动作「' + act.label + '」→ 新线程', 'accent');
    simulateStreamingReply(newThread, act.cmd, false);
  }

  function createNewProjectThread(projectId) {
    var proj = getProject(projectId);
    var num = getProjectThreads(proj.id).length + 1;
    var tid = 't-' + proj.id + '-' + Date.now().toString(36);
    state.threads[tid] = {
      id: tid,
      projectId: proj.id,
      title: '新线程 #' + num,
      role: 'main',
      agent: state.seat.mode === 'fallback' ? 'claude-agent-acp' : 'agy',
      model: state.seat.mode === 'fallback' ? 'claude:opus-5.5' : 'agy:carbon-high',
      ctxPct: 6,
      status: 'idle',
      branch: proj.branch || null,
      worktree: proj.kind === 'non-code' ? null : '.ut-work/wt-new-' + num,
      snapshotRef: 'refs/ut/snap/' + tid + '/e' + state.seat.epoch + '/0',
      progress: { goal: '等待你的首条指令', done: proj.kind === 'non-code' ? '跨渠道上下文已就绪' : '独立 worktree 已就绪', next: '输入任务开始执行' },
      artifacts: [],
      files: [],
      messages: [
        {
          id: 'm-' + tid,
          kind: 'notice',
          time: '刚刚',
          text: '已为 ' + proj.name + ' 分配独立 lane' + (proj.kind === 'non-code' ? '（非代码跨渠道项目）' : '与本地 worktree') + '，直接发消息即可开干。'
        }
      ]
    };
    proj.expanded = true;
    state.aExpandedProjects[proj.id] = true;
    state.aRoute = 'project';
    state.aProjectId = proj.id;
    state.aProjectMode = 'thread';
    state.aProjectTab = 'thread';
    state.aThreadId = tid;
    state.aInspectorOpen = false;
    state.aInspectorMode = 'thread';
    pushToast('已在 ' + proj.name + ' 新建线程 #' + num, 'online');
    render();
  }

  function approveOutbox(outboxId, expectedHash) {
    var ob = getOutbox(outboxId);
    if (!ob || ob.status !== 'queued_unsent') return false;
    var actualHash = computeOutboxHash(ob);
    if (expectedHash != null && expectedHash !== '' && expectedHash !== actualHash) {
      pushToast('HashLockMismatch：草稿内容已变化（期望 ' + String(expectedHash).slice(0, 8) + '，当前 ' + actualHash.slice(0, 8) + '），已拒发', 'danger');
      render();
      return false;
    }
    if (!ob.preflight || ob.preflight.hash !== actualHash) {
      var pf = runOutboxPreflight(ob);
      if (!pf.ok) {
        ob.preflight = null;
        pushToast(pf.reason, 'danger');
        render();
        return false;
      }
      ob.preflight = { hash: pf.hash, time: pf.time };
    }
    ob.status = 'sent';
    ob.sealedHash = actualHash;
    state.waiting.forEach(function (w) {
      if (w.outboxId === ob.id) w.status = 'done';
    });
    if (ob.laneId && state.threads[ob.laneId]) {
      state.threads[ob.laneId].messages.push({
        id: 'm-ob-receipt-' + Date.now(),
        kind: 'notice',
        time: '刚刚',
        text: '§3.3 发件箱回执（passive）：「' + ob.title + '」已通过预检并锁定 SHA-256(' + actualHash + ') 发出至 ' + ob.channel + '，未额外触发新 run。'
      });
    }
    advanceWaitingAfterResolve();
    pushToast('预检通过 · 已锁定哈希 ' + actualHash.slice(0, 8) + '… 并发出至 ' + ob.channel, 'online');
    render();
    return true;
  }

  function rejectOutbox(outboxId) {
    var ob = getOutbox(outboxId);
    if (!ob || ob.status !== 'queued_unsent') return;
    ob.status = 'rejected';
    state.waiting.forEach(function (w) {
      if (w.outboxId === ob.id) w.status = 'done';
    });
    if (ob.laneId && state.threads[ob.laneId]) {
      state.threads[ob.laneId].messages.push({
        id: 'm-ob-rej-' + Date.now(),
        kind: 'notice',
        time: '刚刚',
        text: '§3.3 发件箱回执：已退回草稿「' + ob.title + '」，未对外发送。'
      });
    }
    advanceWaitingAfterResolve();
    pushToast('已退回草稿「' + ob.title + '」（未外发）', 'pending');
    render();
  }

  function resetOutboxDraft(outboxId) {
    var ob = getOutbox(outboxId);
    if (!ob || ob.status !== 'queued_unsent') return;
    ob.body = ob.originalBody;
    if (ob.originalCard) {
      ob.card = JSON.parse(JSON.stringify(ob.originalCard));
      ob.format = 'card';
    } else {
      ob.card = null;
      ob.format = 'text';
    }
    if (ob.baseVersion != null) ob.version = ob.baseVersion;
    ob.versions = [];
    ob.lastRevNote = null;
    ob.preflight = null;
    state.obRevDiff[ob.id] = false;
    pushToast('已重置为初始原稿，哈希锁已重新计算', 'accent');
    render();
  }

  function applyOutboxRevision(obId, instr) {
    var ob = getOutbox(obId);
    if (!ob || ob.status !== 'queued_unsent') return;
    instr = String(instr || '').trim();
    if (!instr) {
      pushToast('写一句想怎么改，或点下方的快捷选项', 'pending');
      return;
    }
    if (state.obRevPending[obId]) return;
    state.obRevPending[obId] = true;
    state.obRevDrafts[obId] = '';
    render();
    setTimeout(function () {
      if (ob.baseVersion == null) ob.baseVersion = ob.version;
      ob.versions = ob.versions || [];
      ob.versions.push({ version: ob.version, body: ob.body, format: ob.format, card: ob.card ? JSON.parse(JSON.stringify(ob.card)) : null, note: ob.lastRevNote || null });
      if (ob.format === 'card' && ob.card) {
        ob.card = reviseCard(ob.card, instr);
        ob.body = ob.card.generated ? ob.card.md : Data.cardToPlain(ob.card);
      } else if (isFeishuChannel(ob) && ob.card && !ob.card.generated && /^【[^】]+】/.test(ob.body)) {
        ob.card = reviseCard(parseCardFromPlain(ob.body, ob.card), instr);
        ob.body = Data.cardToPlain(ob.card);
      } else {
        ob.body = reviseDraftText(ob.body, instr);
        if (ob.card && ob.card.generated) {
          ob.card.md = ob.body;
          ob.card.fields = applyCardFieldRevision(ob.card.fields, instr);
        }
      }
      ob.version += 1;
      ob.lastRevNote = instr.length > 14 ? instr.slice(0, 14) + '…' : instr;
      ob.preflight = null;
      state.obRevPending[obId] = false;
      state.obRevDiff[obId] = true;
      pushToast('AI 已改稿 → v' + ob.version + '，哈希已重算 ' + computeOutboxHash(ob).slice(0, 8) + '…', 'online');
      render();
    }, 700);
  }

  function undoOutboxRevision(obId) {
    var ob = getOutbox(obId);
    if (!ob || ob.status !== 'queued_unsent' || !ob.versions || !ob.versions.length) return;
    var prev = ob.versions.pop();
    ob.body = prev.body;
    ob.format = prev.format;
    ob.card = prev.card;
    ob.version = prev.version;
    ob.lastRevNote = prev.note;
    ob.preflight = null;
    pushToast('已撤回到 v' + ob.version + '，哈希已重算', 'accent');
    render();
  }

  function setOutboxFormat(obId, fmt) {
    var ob = getOutbox(obId);
    if (!ob || ob.status !== 'queued_unsent' || ob.format === fmt) return;
    if (fmt === 'card' && !isFeishuChannel(ob)) return;
    if (fmt === 'card') {
      if (!ob.card) {
        var proj = ob.projectId ? getProject(ob.projectId) : null;
        var initFields = [['项目', proj ? proj.name : '未归项'], ['发往', String(ob.target).replace(/^收件人：/, '')]];
        if (/周五（12-12）18:00/.test(ob.body)) initFields.push(['截止', '周五 12-12 18:00']);
        ob.card = {
          tone: 'blue',
          generated: true,
          header: ob.title,
          tag: ob.identity === 'owner' ? '待确认' : '机器人',
          fields: initFields,
          md: ob.body,
          note: ob.identity === 'owner' ? '以你的名义发送 · 卡片由 UnTread 渲染' : 'UnTread 代发',
          actions: [{ label: '收到', primary: true }, { label: '回复讨论' }]
        };
      } else if (ob.card.generated) {
        ob.card.md = ob.body;
      } else {
        ob.card = parseCardFromPlain(ob.body, ob.card);
      }
      ob.format = 'card';
    } else {
      if (ob.card) ob.body = ob.card.generated ? ob.card.md : Data.cardToPlain(ob.card);
      ob.format = 'text';
    }
    ob.preflight = null;
    pushToast(fmt === 'card' ? '已切换为飞书卡片，卡片 JSON 参与哈希' : '已切换为纯文本', 'accent');
    render();
  }

  function assignMiscEvent(amEvId, amProjId) {
    var amProj = getProject(amProjId);
    var amIdx = -1;
    for (var mi = 0; mi < (state.miscEvents || []).length; mi++) {
      if (state.miscEvents[mi].id === amEvId) { amIdx = mi; break; }
    }
    if (amIdx === -1 || !amProj) return;
    var movedEv = state.miscEvents.splice(amIdx, 1)[0];
    movedEv.projectId = amProj.id;
    movedEv.attribution = '由你手动从「未归项事件」归入「' + amProj.name + '」。';
    amProj.events = amProj.events || [];
    amProj.events.unshift(movedEv);
    pushToast('已将事件归入「' + amProj.name + '」时间线', 'online');
    render();
  }

  function delegateMiscEvent(evId, personId) {
    var found = findEventById(evId);
    var p = getPerson(personId);
    if (!found || !p) return;
    var ev = found.event;
    ev.assignee = p.id;
    var res = createOutboxDraftAndNotify({
      projectId: null,
      laneId: null,
      identity: 'owner',
      channel: '飞书私聊 · ' + p.name,
      target: p.name + '（' + p.role + '）',
      title: '请' + p.name + '跟进：' + ev.title.slice(0, 14) + (ev.title.length > 14 ? '…' : ''),
      body: p.name + '，这件事麻烦你跟一下：「' + ev.title + '」。来源是' + (ev.source || '外部消息') + '，有结论了直接回我一句就行。',
      cites: [(ev.source || '外部事件') + ' · ' + ev.date + ' ' + (ev.time || '')]
    });
    openOutboxInInspector(res.outboxId);
  }

  function advanceWaitingAfterResolve() {
    var nextPending = getPendingWaiting()[0];
    if (nextPending) {
      state.aWaitingId = nextPending.id;
    }
  }

  function focusArtifactInStage(artifactId, stepIdx) {
    if (!artifactId) return;
    state.aInspectorOpen = true;
    if (state.aRoute === 'project' && state.aProjectMode === 'thread') {
      state.aInspectorMode = 'thread';
      state.aInspectorTab = 'artifacts';
    } else {
      state.aInspectorMode = 'artifact';
    }
    state.aArtifactFilter = 'all';
    state.aActiveArtifactId = artifactId;
    if (stepIdx !== undefined && stepIdx !== null && stepIdx !== '') {
      state.aShotIndex = Number(stepIdx) || 0;
      if (state.aShotMode === 'compare') state.aShotMode = 'single';
    }
    render();
  }

  function executeCommandPaletteItem(idx) {
    var list = getCmdkCommands();
    var cmd = list[idx];
    if (!cmd) return;
    state.cmdkOpen = false;
    state.cmdkQuery = '';
    if (cmd.act === 'cmdk-artifact') {
      focusArtifactInStage(cmd.val);
      return;
    } else if (cmd.act === 'set-stage-ratio') {
      state.aInspectorOpen = true;
      state.aStageRatio = Number(cmd.val) || 55;
    } else if (cmd.act === 'switch-palette') {
      state.palette = cmd.val;
      savePersistedPalette(state.palette);
    } else if (cmd.act === 'toggle-theme') {
      state.theme = state.theme === 'light' ? 'dark' : 'light';
      savePersistedTheme(state.theme);
    } else if (cmd.act === 'cmdk-main') {
      state.aRoute = 'today';
      state.aInspectorOpen = false;
      state.aInspectorMode = null;
    } else if (cmd.act === 'cmdk-main-chat') {
      var mth = state.threads['main'];
      var mArts = getThreadArtifacts(mth);
      state.aRoute = 'main';
      state.aInspectorMode = 'thread';
      state.aInspectorTab = 'artifacts';
      state.aArtifactFilter = 'all';
      if (mArts.length) state.aActiveArtifactId = mArts[0].id;
      state.aInspectorOpen = mArts.length > 0;
      render();
      scrollStreamBottom();
      return;
    } else if (cmd.act === 'cmdk-outbox') {
      openOutboxInInspector(cmd.val);
      return;
    } else if (cmd.act === 'cmdk-person') {
      state.aActivePersonId = cmd.val;
      state.aInspectorMode = 'person';
      state.aInspectorOpen = true;
    } else if (cmd.act === 'cmdk-reflect-review') {
      state.aRoute = 'reflect';
      state.aReflectTab = 'review';
      state.aInspectorMode = null;
      state.aInspectorOpen = true;
    } else if (cmd.act === 'cmdk-reflect-div') {
      state.aRoute = 'reflect';
      state.aReflectTab = 'liuyao';
      state.aInspectorMode = null;
      state.aInspectorOpen = true;
    } else if (cmd.act === 'cmdk-reflect-ziwei') {
      state.aRoute = 'reflect';
      state.aReflectTab = 'ziwei';
      state.aInspectorMode = null;
      state.aInspectorOpen = true;
    } else if (cmd.act === 'cmdk-reflect-bazi') {
      state.aRoute = 'reflect';
      state.aReflectTab = 'bazi';
      state.aInspectorMode = null;
      state.aInspectorOpen = true;
    } else if (cmd.act === 'open-seat') {
      state.seatModalOpen = true;
      state.seatModalTab = 'seat';
    } else if (cmd.act === 'cmdk-proj') {
      state.aRoute = 'project';
      state.aProjectId = cmd.val;
      state.aProjectMode = 'dossier';
      state.aExpandedProjects[cmd.val] = true;
      state.aInspectorOpen = false;
      state.aInspectorMode = null;
      state.aEditingDef = false;
      state.aTimelineFilter = 'all';
      var pts = getProjectThreads(cmd.val);
      if (pts[0]) state.aThreadId = pts[0].id;
    } else if (cmd.act === 'cmdk-action') {
      var parts = cmd.val.split('|');
      spawnActionThread(parts[0], parts[1]);
      return;
    } else if (cmd.act === 'jump-thread') {
      jumpToThread(cmd.val);
      return;
    }
    render();
  }

  function jumpToThread(tid) {
    var t = state.threads[tid];
    if (!t) return;
    if (t.projectId) {
      var pj = getProject(t.projectId);
      if (pj) pj.expanded = true;
      state.aExpandedProjects[t.projectId] = true;
      state.aRoute = 'project';
      state.aProjectId = t.projectId;
      state.aProjectMode = 'thread';
      state.aProjectTab = 'thread';
      state.aThreadId = tid;
      state.aInspectorMode = 'thread';
      var arts = getThreadArtifacts(t);
      state.aInspectorOpen = !!(arts.length || (t.files && t.files.length));
      if (arts.length) {
        state.aActiveArtifactId = arts[0].id;
        state.aInspectorTab = 'artifacts';
      } else if (t.files && t.files.length) {
        state.aInspectorTab = 'changes';
      }
    } else {
      state.aRoute = 'main';
      state.aInspectorMode = 'thread';
    }
    state.aRunningPopOpen = false;
    state.aArtifactFilter = 'all';
    render();
  }

  // ==========================================================================
  // Pointer Physics:
  // 1. Draggable 1px --rail Splitter (Conversation <-> 活页 Stage)
  // 2. Draggable Before/After Split Curtain
  // ==========================================================================
  var activeSplitter = null;
  var activeCurtain = null;

  document.addEventListener('pointerdown', function (e) {
    if (e.button !== undefined && e.button !== 0) return;

    pointerDownInOutboxActions = !!(e.target && e.target.closest && e.target.closest('.ob-actions'));

    // 1. Vertical Resize Splitter
    var splitter = e.target.closest('[data-splitter="dir-a"]');
    if (splitter) {
      var ws = document.getElementById('dir-a-workspace');
      var insp = document.getElementById('dir-a-inspector');
      if (!ws || !insp) return;
      var wsRect = ws.getBoundingClientRect();
      activeSplitter = {
        splitter: splitter,
        wsRect: wsRect,
        insp: insp,
        pointerId: e.pointerId
      };
      splitter.classList.add('is-dragging');
      document.body.classList.add('is-resizing');
      try { splitter.setPointerCapture(e.pointerId); } catch (_) {}
      e.preventDefault();
      return;
    }

    // 2. Before/After Split Curtain
    var curtain = e.target.closest('[data-compare-curtain]');
    if (curtain) {
      var cRect = curtain.getBoundingClientRect();
      activeCurtain = {
        el: curtain,
        rect: cRect,
        afterLayer: curtain.querySelector('[data-compare-after]'),
        divider: curtain.querySelector('[data-compare-divider]'),
        readout: document.querySelector('[data-compare-readout]'),
        pointerId: e.pointerId
      };
      try { curtain.setPointerCapture(e.pointerId); } catch (_) {}
      updateCurtainPosition(e.clientX);
      e.preventDefault();
      return;
    }
  });

  function updateSplitterPosition(clientX) {
    if (!activeSplitter) return;
    var r = activeSplitter.wsRect;
    if (r.width <= 0) return;
    var stagePx = r.right - clientX;
    var pct = (stagePx / r.width) * 100;
    var clamped = Math.max(34, Math.min(74, pct));
    state.aStageRatio = Math.round(clamped * 10) / 10;
    activeSplitter.insp.style.flexBasis = state.aStageRatio + '%';
    syncDesktop1280Scale();
  }

  function updateCurtainPosition(clientX) {
    if (!activeCurtain) return;
    var r = activeCurtain.rect;
    if (r.width <= 0) return;
    var pct = ((clientX - r.left) / r.width) * 100;
    var clamped = Math.max(4, Math.min(96, pct));
    state.aCompareSplit = clamped;
    if (activeCurtain.afterLayer) {
      activeCurtain.afterLayer.style.clipPath = 'inset(0 0 0 ' + clamped.toFixed(1) + '%)';
    }
    if (activeCurtain.divider) {
      activeCurtain.divider.style.left = clamped.toFixed(1) + '%';
    }
    if (activeCurtain.readout) {
      activeCurtain.readout.textContent = Math.round(clamped) + '% / ' + Math.round(100 - clamped) + '%';
    }
    activeCurtain.el.setAttribute('aria-valuenow', String(Math.round(clamped)));
  }

  document.addEventListener('pointermove', function (e) {
    if (activeSplitter && e.pointerId === activeSplitter.pointerId) {
      updateSplitterPosition(e.clientX);
      return;
    }
    if (activeCurtain && e.pointerId === activeCurtain.pointerId) {
      updateCurtainPosition(e.clientX);
      return;
    }
  });

  function finishPointerInteractions(e) {
    pointerDownInOutboxActions = false;
    if (activeSplitter && (!e || e.pointerId === undefined || e.pointerId === activeSplitter.pointerId)) {
      activeSplitter.splitter.classList.remove('is-dragging');
      document.body.classList.remove('is-resizing');
      activeSplitter = null;
      // Sync active highlight on width preset buttons without re-mounting iframe
      var btns = document.querySelectorAll('[data-act="set-stage-ratio"]');
      for (var i = 0; i < btns.length; i++) {
        var rVal = Number(btns[i].getAttribute('data-ratio'));
        btns[i].classList.toggle('is-active', Math.abs(state.aStageRatio - rVal) <= 2);
      }
      syncDesktop1280Scale();
    }
    if (activeCurtain && (!e || e.pointerId === undefined || e.pointerId === activeCurtain.pointerId)) {
      activeCurtain = null;
    }
  }

  document.addEventListener('pointerup', finishPointerInteractions);
  document.addEventListener('pointercancel', finishPointerInteractions);

  // ==========================================================================
  // Event Delegation (Click, Input, Change, Keyboard)
  // ==========================================================================
  document.addEventListener('click', function (e) {
    var btn = e.target.closest('[data-act]');
    if (state.aRunningPopOpen && !e.target.closest('.run-wrap, .run-pop')) {
      state.aRunningPopOpen = false;
      if (!btn) { render(); return; }
    }
    if (!btn) return;
    if (btn.tagName === 'SELECT') return;
    var act = btn.getAttribute('data-act');

    switch (act) {
      case 'switch-dir':
        state.dir = 'a';
        render();
        break;
      case 'switch-palette': {
        var nextPal = btn.getAttribute('data-palette');
        if (nextPal === 'graphite' || nextPal === 'paper') {
          state.palette = nextPal;
          savePersistedPalette(state.palette);
          render();
        }
        break;
      }
      case 'toggle-theme':
        state.theme = state.theme === 'light' ? 'dark' : 'light';
        savePersistedTheme(state.theme);
        render();
        break;
      case 'open-cmdk':
        state.cmdkOpen = true;
        state.cmdkQuery = '';
        state.cmdkIndex = 0;
        render();
        break;
      case 'open-seat':
        state.seatModalOpen = true;
        state.seatModalTab = btn.getAttribute('data-tab') || 'seat';
        render();
        break;
      case 'seat-tab':
        state.seatModalTab = btn.getAttribute('data-tab');
        render();
        break;
      case 'close-modals':
        if (e.target !== btn && !e.target.closest('.modal-close, [data-close-modal]')) break;
        state.cmdkOpen = false;
        state.seatModalOpen = false;
        render();
        break;
      case 'cmdk-exec':
        executeCommandPaletteItem(Number(btn.getAttribute('data-idx')));
        break;
      case 'toggle-inspector':
        if (state.aRoute === 'main' && state.aInspectorOpen && state.aInspectorMode !== 'thread') {
          state.aInspectorMode = 'thread';
          state.aInspectorTab = 'artifacts';
          var mThArts = getThreadArtifacts(state.threads['main']);
          if (mThArts.length && !mThArts.some(function (a) { return a.id === state.aActiveArtifactId; })) {
            state.aActiveArtifactId = mThArts[0].id;
          }
        } else {
          state.aInspectorOpen = !state.aInspectorOpen;
          if (state.aInspectorOpen && (state.aRoute === 'main' || (state.aRoute === 'project' && state.aProjectMode === 'thread'))) {
            state.aInspectorMode = 'thread';
            if (state.aRoute === 'main') state.aInspectorTab = 'artifacts';
          }
        }
        render();
        break;
      case 'close-inspector':
        state.aInspectorOpen = false;
        render();
        break;
      case 'set-stage-ratio': {
        var nextRatio = Number(btn.getAttribute('data-ratio')) || 55;
        state.aStageRatio = nextRatio;
        state.aInspectorOpen = true;
        var inspEl = document.getElementById('dir-a-inspector');
        if (inspEl) {
          inspEl.style.flexBasis = nextRatio + '%';
          var pBtns = document.querySelectorAll('[data-act="set-stage-ratio"]');
          for (var pi = 0; pi < pBtns.length; pi++) {
            pBtns[pi].classList.toggle('is-active', Number(pBtns[pi].getAttribute('data-ratio')) === nextRatio);
          }
          requestAnimationFrame(syncDesktop1280Scale);
        } else {
          render();
        }
        break;
      }
      case 'a-nav-today':
        state.aRoute = 'today';
        state.aInspectorOpen = false;
        state.aInspectorMode = null;
        state.aHighlightDate = null;
        state.aCtxMenuOpen = false;
        render();
        break;
      case 'a-nav-main':
      case 'toggle-today-chat': {
        var mth = state.threads['main'];
        var mArts = getThreadArtifacts(mth);
        state.aRoute = 'main';
        state.aInspectorMode = 'thread';
        state.aInspectorTab = 'artifacts';
        state.aArtifactFilter = 'all';
        if (mArts.length) state.aActiveArtifactId = mArts[0].id;
        state.aInspectorOpen = mArts.length > 0;
        state.aCtxMenuOpen = false;
        render();
        scrollStreamBottom();
        break;
      }
      case 'open-person':
        state.aActivePersonId = btn.getAttribute('data-person');
        state.aInspectorMode = 'person';
        state.aInspectorOpen = true;
        render();
        break;
      case 'person-draft-dm': {
        var dmP = getPerson(btn.getAttribute('data-person'));
        if (dmP) {
          var dmOpen = state.projects.filter(function (pp) { return getOpenBlockers(pp).some(function (ev) { return ev.assignee === dmP.id || ev.watcher === dmP.id; }); })[0];
          var dmRes = createOutboxDraftAndNotify({
            projectId: dmOpen ? dmOpen.id : (dmP.projects[0] || null),
            laneId: null,
            identity: 'owner',
            channel: '飞书私聊 · ' + dmP.name,
            target: dmP.name + '（' + dmP.role + '）',
            title: '私聊 ' + dmP.name + '：同步一下进展',
            body: dmP.name + '，忙完手上这波方便同步一下' + (dmOpen ? '「' + dmOpen.name + '」' : '') + '的最新进展吗？有需要我出面协调的直接说。',
            cites: ['人物拓扑 · ' + dmP.name]
          });
          openOutboxInInspector(dmRes.outboxId);
        }
        break;
      }
      case 'nudge-watcher':
        nudgeWatcher(btn.getAttribute('data-event'));
        break;
      case 'toggle-group': {
        var gid = btn.getAttribute('data-group');
        state.aGroupCollapsed[gid] = !state.aGroupCollapsed[gid];
        render();
        break;
      }
      case 'toggle-proj-threads': {
        var tpPid = btn.getAttribute('data-project');
        state.aExpandedProjects = state.aExpandedProjects || {};
        state.aExpandedProjects[tpPid] = !state.aExpandedProjects[tpPid];
        render();
        break;
      }
      case 'sidebar-active-only':
        state.aSidebarActiveOnly = !state.aSidebarActiveOnly;
        render();
        break;
      case 'toggle-running-pop':
        state.aRunningPopOpen = !state.aRunningPopOpen;
        render();
        break;
      case 'show-all-threads': {
        var sapid = btn.getAttribute('data-project');
        state.aShowAllThreads[sapid] = !state.aShowAllThreads[sapid];
        render();
        break;
      }
      case 'board-tab':
        state.aBoardTab = btn.getAttribute('data-tab') || 'attention';
        render();
        break;
      case 'ob-set-format':
        setOutboxFormat(btn.getAttribute('data-outbox'), btn.getAttribute('data-format'));
        break;
      case 'ob-revise': {
        var rvId = btn.getAttribute('data-outbox');
        var rvInstr = btn.getAttribute('data-instr');
        if (!rvInstr) {
          var rvInput = document.querySelector('[data-ob-rev="' + rvId + '"]');
          rvInstr = rvInput ? rvInput.value : (state.obRevDrafts[rvId] || '');
        }
        applyOutboxRevision(rvId, rvInstr);
        break;
      }
      case 'ob-undo-rev':
        undoOutboxRevision(btn.getAttribute('data-outbox'));
        break;
      case 'ob-card-edit': {
        var ceId = btn.getAttribute('data-outbox');
        state.obCardEdit[ceId] = !state.obCardEdit[ceId];
        render();
        break;
      }
      case 'open-reading-inline':
        state.aActiveReadingId = btn.getAttribute('data-reading');
        state.aInspectorMode = 'reading';
        state.aInspectorOpen = true;
        render();
        break;
      case 'open-review-tab':
        state.aRoute = 'reflect';
        state.aReflectTab = 'review';
        state.aInspectorMode = null;
        state.aInspectorOpen = true;
        render();
        break;
      case 'open-ziwei-board':
        state.aInspectorMode = null;
        state.aInspectorOpen = true;
        render();
        break;
      case 'select-ziwei-palace': {
        var br = btn.getAttribute('data-branch');
        state.aZiweiPalace = (state.aZiweiPalace === br) ? null : br;
        state.aInspectorMode = null;
        state.aInspectorOpen = true;
        render();
        if (state.aZiweiPalace) {
          var fEl = document.getElementById('zw-focus-' + state.aZiweiPalace);
          if (fEl && fEl.scrollIntoView) {
            setTimeout(function () { fEl.scrollIntoView({ behavior: 'smooth', block: 'nearest' }); }, 20);
          }
        }
        break;
      }
      case 'select-bazi-luck': {
        var li = Number(btn.getAttribute('data-idx'));
        if (!isNaN(li) && state.bazi && state.bazi.luck && state.bazi.luck[li]) {
          state.aBaziLuckIdx = li;
          render();
        }
        break;
      }
      case 'a-open-project': {
        var openPid = btn.getAttribute('data-project');
        state.aRoute = 'project';
        state.aProjectId = openPid;
        state.aProjectMode = 'dossier';
        state.aExpandedProjects = state.aExpandedProjects || {};
        state.aExpandedProjects[openPid] = true;
        state.aInspectorOpen = false;
        state.aInspectorMode = null;
        state.aActiveEventId = null;
        state.aHighlightDate = null;
        state.aEditingDef = false;
        state.aDefCollapsed = false;
        state.aTimelineFilter = 'all';
        state.aCtxMenuOpen = false;
        state.aRunningPopOpen = false;
        render();
        break;
      }
      case 'matrix-jump-proj': {
        var mjPid = btn.getAttribute('data-project');
        var mjDate = btn.getAttribute('data-date');
        state.aRoute = 'project';
        state.aProjectId = mjPid;
        state.aProjectMode = 'dossier';
        state.aExpandedProjects = state.aExpandedProjects || {};
        state.aExpandedProjects[mjPid] = true;
        state.aInspectorOpen = false;
        state.aInspectorMode = null;
        state.aActiveEventId = null;
        state.aEditingDef = false;
        state.aTimelineFilter = 'all';
        state.aHighlightDate = mjDate;
        render();
        setTimeout(function () {
          var dayEl = document.getElementById('tl-day-' + mjPid + '-' + mjDate);
          if (dayEl && dayEl.scrollIntoView) {
            dayEl.scrollIntoView({ behavior: 'smooth', block: 'center' });
          }
        }, 30);
        break;
      }
      case 'open-event':
        openEventInInspector(btn.getAttribute('data-event'));
        break;
      case 'open-standalone-artifact':
        openArtifactInInspector(btn.getAttribute('data-artifact'));
        break;
      case 'open-outbox-inspector':
        openOutboxInInspector(btn.getAttribute('data-outbox'));
        break;
      case 'open-waiting-inspector':
        openWaitingInInspector(btn.getAttribute('data-waiting'));
        break;
      case 'event-draft-reply':
        draftReplyFromEvent(btn.getAttribute('data-event'));
        break;
      case 'event-spawn-thread':
        spawnThreadFromEvent(btn.getAttribute('data-event'));
        break;
      case 'set-event-blocker': {
        var ebFound = findEventById(btn.getAttribute('data-event'));
        var nextBs = btn.getAttribute('data-status');
        if (ebFound && ebFound.event) {
          ebFound.event.blockerStatus = nextBs;
          var bsLabels = { unresolved: '未解决', waiting: '等对方', resolved: '已消解' };
          pushToast('卡点状态已更新为「' + (bsLabels[nextBs] || nextBs) + '」', nextBs === 'resolved' ? 'online' : 'accent');
          render();
        }
        break;
      }
      case 'assign-misc-event': {
        assignMiscEvent(btn.getAttribute('data-event'), btn.getAttribute('data-project'));
        break;
      }
      case 'dismiss-today-item': {
        var dtId = btn.getAttribute('data-item');
        (state.todayItems || []).forEach(function (ti) {
          if (ti.id === dtId) ti.status = 'done';
        });
        state.aInspectorOpen = false;
        pushToast('已标记处理完成，今日待办数已更新', 'online');
        render();
        break;
      }
      case 'set-tl-filter':
        state.aTimelineFilter = btn.getAttribute('data-filter') || 'all';
        render();
        break;
      case 'toggle-def-collapse':
        state.aDefCollapsed = !state.aDefCollapsed;
        render();
        break;
      case 'start-edit-def': {
        var edProj = getProject(btn.getAttribute('data-project'));
        if (edProj && edProj.definition) {
          state.aEditingDef = true;
          state.aDefCollapsed = false;
          state.aDefDraft = edProj.definition.summary || '';
          render();
        }
        break;
      }
      case 'cancel-edit-def':
        state.aEditingDef = false;
        render();
        break;
      case 'save-edit-def': {
        var svProj = getProject(btn.getAttribute('data-project'));
        if (svProj && svProj.definition && state.aDefDraft.trim()) {
          svProj.definition.summary = state.aDefDraft.trim();
          svProj.definition.updatedAt = '刚刚更新';
          state.aEditingDef = false;
          pushToast('已更新「' + svProj.name + '」项目定义与边界', 'online');
          render();
        }
        break;
      }
      case 'dossier-quick-sync': {
        var qsProj = getProject(btn.getAttribute('data-project'));
        if (qsProj) {
          var resSync = createOutboxDraftAndNotify({
            projectId: qsProj.id,
            laneId: null,
            identity: 'owner',
            channel: qsProj.channelSummary ? qsProj.channelSummary.split(' · ')[0] : '项目协作群',
            target: qsProj.name + ' 关键干系人',
            title: qsProj.name + ' · 今日进展同步',
            body: '同步一下「' + qsProj.name + '」今日进展：' + (qsProj.verdict ? qsProj.verdict.text.slice(0, 120) : '目前按节奏推进中。'),
            cites: [qsProj.name + ' · 今日现状判断']
          });
          openOutboxInInspector(resSync.outboxId);
        }
        break;
      }
      case 'set-dossier-intent':
        state.aDossierComposerIntent = btn.getAttribute('data-intent') || 'thread';
        render();
        break;
      case 'send-dossier-composer': {
        var dcPid = btn.getAttribute('data-project');
        var dcProj = getProject(dcPid);
        var laneKey = 'dossier:' + dcPid;
        var dcText = (state.composerDrafts[laneKey] || '').trim();
        if (!dcProj || !dcText) {
          pushToast('请先输入想记录的决定或要派活的任务内容', 'pending');
          return;
        }
        state.composerDrafts[laneKey] = '';
        if (state.aDossierComposerIntent === 'note') {
          var newEvId = 'ev-note-' + Date.now().toString(36);
          dcProj.events = dcProj.events || [];
          dcProj.events.unshift({
            id: newEvId,
            date: '12-10',
            dayLabel: '今天',
            time: '刚刚',
            category: 'decision',
            title: dcText,
            summary: '本人手动记入项目时间线（无代理对话）。',
            source: '本人记入',
            channel: dcProj.name + ' · 项目档案',
            hasChat: false,
            attribution: '由你在项目档案页直接记入决定。',
            evidence: [{ speaker: '我', time: '12-10 刚刚', text: dcText }]
          });
          pushToast('已将决定记入「' + dcProj.name + '」今天的时间线', 'online');
          render();
        } else {
          var ntId = 't-dos-' + Date.now().toString(36);
          var ntObj = {
            id: ntId,
            projectId: dcProj.id,
            title: dcText.length > 18 ? dcText.slice(0, 18) + '…' : dcText,
            role: 'main',
            agent: state.seat.mode === 'fallback' ? 'claude-agent-acp' : 'agy',
            model: state.seat.mode === 'fallback' ? 'claude:opus-5.5' : 'agy:carbon-high',
            ctxPct: 10,
            status: 'idle',
            branch: dcProj.branch || null,
            worktree: dcProj.kind === 'code' ? '.ut-work/wt-' + ntId.slice(-4) : null,
            snapshotRef: 'refs/ut/snap/' + ntId + '/e' + state.seat.epoch + '/1',
            progress: { goal: dcText, done: '已带入项目定义与近期事件上下文', next: '执行中' },
            artifacts: [],
            files: [],
            messages: [{ id: 'm-du-' + Date.now(), kind: 'user', time: '刚刚', text: dcText }]
          };
          state.threads[ntId] = ntObj;
          dcProj.expanded = true;
          state.aExpandedProjects = state.aExpandedProjects || {};
          state.aExpandedProjects[dcProj.id] = true;
          state.aRoute = 'project';
          state.aProjectId = dcProj.id;
          state.aProjectMode = 'thread';
          state.aProjectTab = 'thread';
          state.aThreadId = ntId;
          state.aInspectorOpen = false;
          state.aInspectorMode = 'thread';
          pushToast('已在「' + dcProj.name + '」新开线程跟进', 'online');
          simulateStreamingReply(ntObj, dcText, false, []);
        }
        break;
      }
      case 'a-nav-reflect':
        state.aRoute = 'reflect';
        state.aInspectorMode = null;
        state.aInspectorOpen = true;
        state.aCtxMenuOpen = false;
        render();
        break;
      case 'a-reflect-tab':
        state.aReflectTab = btn.getAttribute('data-tab') || 'review';
        state.aInspectorMode = null;
        state.aInspectorOpen = true;
        render();
        break;
      case 'open-local-dir':
        openLocalFolderProject();
        break;
      case 'a-open-proj-status': {
        var spid = btn.getAttribute('data-project');
        var sp = spid ? getProject(spid) : null;
        if (sp) {
          sp.expanded = true;
          state.aExpandedProjects = state.aExpandedProjects || {};
          state.aExpandedProjects[sp.id] = true;
          state.aRoute = 'project';
          state.aProjectId = sp.id;
          state.aProjectMode = 'dossier';
          state.aInspectorOpen = false;
          state.aInspectorMode = null;
          state.aActiveEventId = null;
          state.aHighlightDate = null;
          state.aEditingDef = false;
          state.aDefCollapsed = false;
          state.aTimelineFilter = 'all';
          state.aCtxMenuOpen = false;
          state.aRunningPopOpen = false;
          render();
        }
        break;
      }
      case 'a-open-reading': {
        var rdid = btn.getAttribute('data-reading');
        state.aRoute = 'reflect';
        state.aReflectTab = 'liuyao';
        state.aInspectorMode = null;
        if (rdid) state.divination.activeReadingId = rdid;
        state.aInspectorOpen = true;
        render();
        break;
      }
      case 'a-open-outbox-draft': {
        var obTarget = btn.getAttribute('data-outbox');
        var wTarget = btn.getAttribute('data-waiting');
        if (!obTarget && wTarget) {
          var wObj = getWaiting(wTarget);
          if (wObj && wObj.outboxId) obTarget = wObj.outboxId;
          else if (wTarget.indexOf('w-') === 0) obTarget = wTarget.slice(2);
        }
        if (obTarget && getOutbox(obTarget)) {
          openOutboxInInspector(obTarget);
        } else {
          var pTarget = btn.getAttribute('data-project');
          var pObs = pTarget ? getProjectOutbox(pTarget).filter(function (o) { return o.status === 'queued_unsent'; }) : [];
          if (pObs.length) {
            openOutboxInInspector(pObs[0].id);
          } else {
            pushToast('未找到对应的待批草稿', 'pending');
          }
        }
        break;
      }
      case 'toggle-step-bar':
        state.aStepBarExpanded = !state.aStepBarExpanded;
        render();
        break;
      case 'toggle-ctx-menu':
        state.aCtxMenuOpen = !state.aCtxMenuOpen;
        render();
        break;
      case 'compact-thread': {
        var cTid = btn.getAttribute('data-thread');
        var cTh = state.threads[cTid];
        if (cTh) {
          cTh.ctxPct = 22;
          cTh.messages.push({ id: 'm-cmp-' + Date.now(), kind: 'notice', time: '刚刚', text: '✓ 已执行 /compact：历史工具输出已折叠压缩，当前上下文占用降至 22%。' });
          state.aCtxMenuOpen = false;
          pushToast('已完成 /compact 压缩，上下文占用降至 22%', 'online');
          render();
        }
        break;
      }
      case 'handoff-thread': {
        var hTid = btn.getAttribute('data-thread');
        spawnHandoffThread(state.threads[hTid] || getActiveDirAThread());
        break;
      }
      case 'attach-mock': {
        var aTid = btn.getAttribute('data-thread');
        state.aAttachCounter = (state.aAttachCounter || 0) + 1;
        var sampleFiles = [
          { kind: 'image', label: '截屏 2026-12-10 19.42.png' },
          { kind: 'file', label: '合作备忘录-v2.docx' },
          { kind: 'image', label: '白板草图-方案A.png' }
        ];
        var picked = sampleFiles[(state.aAttachCounter - 1) % sampleFiles.length];
        addComposerRef(aTid, { id: 'att-' + Date.now(), kind: picked.kind, label: picked.label });
        pushToast('已附加 ' + picked.label + ' 到输入框', 'online');
        render();
        focusComposerTextarea(aTid);
        break;
      }
      case 'noop-attach':
        pushToast('本地附件已就绪，随下一条消息一并送达本机节点', 'accent');
        break;
      case 'clean-worktree': {
        var wtTid = btn.getAttribute('data-thread');
        var wtTh = state.threads[wtTid];
        if (wtTh && wtTh.worktree) {
          var oldWt = wtTh.worktree;
          wtTh.worktree = null;
          pushToast('已清理本地 worktree ' + oldWt + '（未触碰主目录）', 'online');
          render();
        }
        break;
      }
      case 'cancel-worker': {
        var cwTid = btn.getAttribute('data-thread');
        var cwTh = state.threads[cwTid];
        if (cwTh) {
          clearStreamTimers();
          cwTh.status = 'paused';
          cwTh.workerBadge = 'Neon High · ■ 已取消';
          cwTh.messages.push({ id: 'm-cw-' + Date.now(), kind: 'notice', time: '刚刚', text: '■ 已由主会话取消子任务执行，保留独立 worktree 现场快照。' });
          pushToast('已取消子任务「' + cwTh.title + '」', 'pending');
          render();
        }
        break;
      }
      case 'accept-rule': {
        var wr = getWaiting(btn.getAttribute('data-waiting'));
        if (wr) {
          wr.status = 'done';
          advanceWaitingAfterResolve();
          pushToast('已收进长期规则并同步用户级 UT 管理段（未碰任何仓库）', 'online');
          render();
        }
        break;
      }
      case 'ignore-rule': {
        var wi = getWaiting(btn.getAttribute('data-waiting'));
        if (wi) {
          wi.status = 'ignored';
          advanceWaitingAfterResolve();
          pushToast('已忽略此条规则候选', 'accent');
          render();
        }
        break;
      }
      case 'briefing-draft-reply': {
        var brId = btn.getAttribute('data-id');
        var brItem = (state.briefing.mustReply || []).filter(function (x) { return x.id === brId; })[0];
        if (brItem) {
          var resBr = createOutboxDraftAndNotify({
            projectId: brItem.projectId,
            laneId: brItem.threadId,
            identity: brItem.identity,
            channel: brItem.channel,
            target: brItem.target,
            title: brItem.draftTitle,
            body: brItem.draftBody,
            cites: [brItem.source]
          });
          brItem.draftedOutboxId = resBr.outboxId;
          render();
        }
        break;
      }
      case 'briefing-draft-chase': {
        var chId = btn.getAttribute('data-id');
        var chItem = (state.briefing.overdueChasing || []).filter(function (x) { return x.id === chId; })[0];
        if (chItem) {
          var resCh = createOutboxDraftAndNotify({
            projectId: chItem.projectId,
            laneId: 'main',
            identity: chItem.identity,
            channel: chItem.channel,
            target: chItem.target,
            title: chItem.draftTitle,
            body: chItem.draftBody,
            cites: [chItem.source]
          });
          chItem.draftedOutboxId = resCh.outboxId;
          render();
        }
        break;
      }
      case 'draft-chasing': {
        var dcProj = getProject(btn.getAttribute('data-project'));
        var woId = btn.getAttribute('data-wo');
        var woList = (dcProj && dcProj.patrol && dcProj.patrol.waitingOn) || [];
        var wo = woList.filter(function (x) { return x.id === woId; })[0];
        if (wo) {
          var resWo = createOutboxDraftAndNotify({
            projectId: dcProj.id,
            laneId: 'main',
            identity: wo.identity || 'owner',
            channel: wo.channel,
            target: wo.target,
            title: wo.draftTitle,
            body: wo.draftBody,
            cites: [wo.cite]
          });
          wo.draftedOutboxId = resWo.outboxId;
          render();
        }
        break;
      }
      case 'open-finder':
        pushToast('已在 Finder 显示：' + btn.getAttribute('data-path'), 'accent');
        break;
      case 'open-default-app':
        pushToast('已调用系统默认应用打开：' + btn.getAttribute('data-path'), 'online');
        break;
      case 'quote-clause': {
        var qcTid = btn.getAttribute('data-thread');
        var qcArt = btn.getAttribute('data-artifact');
        var qcClause = btn.getAttribute('data-clause');
        addComposerRef(qcTid, { id: 'ref-cl-' + Date.now(), kind: 'docx', label: '@' + qcClause, artifactId: qcArt });
        pushToast('已引用 ' + qcClause + ' 到对话框', 'online');
        render();
        focusComposerTextarea(qcTid);
        break;
      }
      case 'review-archive-facts':
        state.reflect.unchattedArchived = true;
        state.reflect.messages.push({
          id: 'rev-arch-' + Date.now(),
          kind: 'notice',
          time: '刚刚',
          text: '已仅归档本周事实时间线（status=unchatted · 心的部分留空，不追问）。随时想补一句都可以回来写。'
        });
        pushToast('已仅归档本周事实（unchatted）', 'online');
        render();
        break;
      case 'send-review-reply': {
        var revTxt = (state.composerDrafts['review-week'] || '').trim();
        if (!revTxt) {
          pushToast('随手写一句感受再记下，或点「今天不想聊，仅归档事实」', 'pending');
          return;
        }
        state.composerDrafts['review-week'] = '';
        state.reflect.unchattedArchived = false;
        state.reflect.messages.push({ id: 'rev-u-' + Date.now(), kind: 'user', time: '刚刚', text: revTxt });
        state.reflect.messages.push({
          id: 'rev-a-' + Date.now(),
          kind: 'assistant',
          author: 'UnTread · 复盘记档（src=owner）',
          time: '刚刚',
          text: '已原样记进 `self/reviews/2026-W50.md`（`src=owner` · 谁先看见：你先说出）。\n\n把你这句感受和右侧《地山谦》与时间线并在一起看，分歧处清楚了不少——不替你下结论，这段留作下周日回看的锚点。如果今天聊到这里就够了，直接合上即可。'
        });
        pushToast('已将你的原话落档至 self/reviews/', 'online');
        render();
        scrollStreamBottom();
        break;
      }
      case 'review-set-feeling':
        state.reflect.outlookReview.feeling = btn.getAttribute('data-feeling');
        pushToast('已记录回看感受：「' + state.reflect.outlookReview.feeling + '」（不打分）', 'online');
        render();
        break;
      case 'set-habit-stage': {
        var hId = btn.getAttribute('data-habit');
        var nextSt = btn.getAttribute('data-stage');
        var labels = { seen: '看见（仅照见不打扰）', accepted: '认可想改', guiding: '送一程（已开场景轻提醒）', released: '放下（平滑淡出归档）' };
        (state.reflect.habits || []).forEach(function (h) {
          if (h.id === hId) h.stage = nextSt;
        });
        pushToast('惯性小环已切至：' + (labels[nextSt] || nextSt), 'online');
        render();
        break;
      }
      case 'div-set-mode':
        state.divination.mode = btn.getAttribute('data-mode') || 'liuyao';
        render();
        break;
      case 'div-select-reading':
        state.divination.activeReadingId = btn.getAttribute('data-reading');
        state.aInspectorOpen = true;
        render();
        break;
      case 'div-cast': {
        var q = (state.divination.questionDraft || '').trim();
        if (!q) {
          pushToast('请先写下此刻真正在意的一件事', 'pending');
          return;
        }
        var dup = (state.divination.readings || []).filter(function (r) {
          return r.question === q && r.lens === 'liuyao';
        })[0];
        if (dup) {
          state.divination.activeReadingId = dup.id;
          state.aInspectorOpen = true;
          pushToast('渎则不告：同一件事在情势未变前不重占，已定位原冻结卦象', 'pending');
          render();
          return;
        }
        var newRd = Data.castLocalHexagram(q, 'liuyao');
        if (state.divination.linkProjectId) {
          newRd.projectId = state.divination.linkProjectId;
          newRd.topic = q.length > 14 ? q.slice(0, 14) + '…' : q;
        }
        state.divination.readings.unshift(newRd);
        state.divination.activeReadingId = newRd.id;
        state.divination.questionDraft = '';
        state.aInspectorOpen = true;
        pushToast('本机断网排盘完成：' + newRd.mainHex + '（hash ' + newRd.frozenHash.slice(0, 8) + ' 已冻结）', 'online');
        render();
        break;
      }
      case 'div-set-revisit-feeling': {
        var rfId = btn.getAttribute('data-reading');
        state.divination.revisitFeelings[rfId] = btn.getAttribute('data-feeling');
        render();
        break;
      }
      case 'div-add-revisit': {
        var arId = btn.getAttribute('data-reading');
        var arRd = getReadingById(arId);
        var arNote = ((state.divination.revisitDrafts && state.divination.revisitDrafts[arId]) || '').trim();
        if (!arRd || !arNote) {
          pushToast('请先输入结合生活的一句回看感受', 'pending');
          return;
        }
        var arFeeling = (state.divination.revisitFeelings && state.divination.revisitFeelings[arId]) || '有感应';
        arRd.revisits = arRd.revisits || [];
        arRd.revisits.push({ time: '12-10 刚刚', feeling: arFeeling, note: arNote });
        state.divination.revisitDrafts[arId] = '';
        pushToast('已追加回看感受（原卦文保持冻结不可改）', 'online');
        render();
        break;
      }
      case 'a-open-thread': {
        var nextTid = btn.getAttribute('data-thread');
        var nextPid = btn.getAttribute('data-project');
        state.aRoute = 'project';
        state.aProjectId = nextPid;
        state.aProjectMode = 'thread';
        state.aProjectTab = 'thread';
        state.aThreadId = nextTid;
        state.aExpandedProjects = state.aExpandedProjects || {};
        if (nextPid) state.aExpandedProjects[nextPid] = true;
        state.aInspectorMode = 'thread';
        state.aSelectedFileIdx = 0;
        state.aArtifactFilter = 'all';
        var nt = state.threads[nextTid];
        var ntArts = getThreadArtifacts(nt);
        state.aInspectorOpen = !!(ntArts.length || (nt && nt.files && nt.files.length));
        if (ntArts.length) {
          state.aActiveArtifactId = ntArts[0].id;
          state.aInspectorTab = 'artifacts';
        } else if (nt && nt.files && nt.files.length) {
          state.aInspectorTab = 'changes';
        }
        render();
        break;
      }
      case 'a-insp-tab':
        state.aInspectorTab = btn.getAttribute('data-tab');
        render();
        break;
      case 'set-art-filter': {
        var fk = btn.getAttribute('data-filter');
        state.aArtifactFilter = fk;
        var curT = getActiveDirAThread();
        var filtered = filterArtifacts(getThreadArtifacts(curT), fk);
        if (filtered.length && !filtered.some(function (a) { return a.id === state.aActiveArtifactId; })) {
          state.aActiveArtifactId = filtered[0].id;
        }
        render();
        break;
      }
      case 'select-artifact':
        state.aActiveArtifactId = btn.getAttribute('data-artifact');
        render();
        break;
      case 'focus-artifact':
        focusArtifactInStage(btn.getAttribute('data-artifact'), btn.getAttribute('data-step'));
        break;
      case 'set-html-lens':
        state.aHtmlLens = btn.getAttribute('data-lens') || 'fluid';
        render();
        break;
      case 'refresh-html':
        state.aIframeNonce += 1;
        pushToast('已重新载入活页 HTML WebView', 'accent');
        render();
        break;
      case 'open-html-blob': {
        var blobArtId = btn.getAttribute('data-artifact');
        var foundBlob = findAnyArtifactById(blobArtId);
        openHtmlInNewTab(foundBlob ? foundBlob.artifact : findArtifactById(getActiveDirAThread(), blobArtId));
        break;
      }
      case 'quote-artifact': {
        var qTid = btn.getAttribute('data-thread');
        var qArtId = btn.getAttribute('data-artifact');
        var foundQ = findAnyArtifactById(qArtId);
        var qTh = state.threads[qTid] || (foundQ && foundQ.thread) || getActiveDirAThread();
        var qArt = (foundQ && foundQ.artifact) || findArtifactById(qTh, qArtId);
        if (qTh && qArt) {
          var chipLabel = '@产物:' + qArt.name;
          addComposerRef(qTh.id, {
            id: 'ref-' + Date.now(),
            kind: qArt.kind,
            label: chipLabel,
            artifactId: qArt.id
          });
          pushToast('已引用 ' + chipLabel + ' 到输入框', 'online');
          render();
          focusComposerTextarea(qTh.id);
        }
        break;
      }
      case 'quote-shot': {
        var qsTid = btn.getAttribute('data-thread');
        var qsArtId = btn.getAttribute('data-artifact');
        var foundQs = findAnyArtifactById(qsArtId);
        var qsTh = state.threads[qsTid] || (foundQs && foundQs.thread) || getActiveDirAThread();
        var qsArt = (foundQs && foundQs.artifact) || findArtifactById(qsTh, qsArtId);
        var qsIdx = Number(btn.getAttribute('data-idx')) || 0;
        if (qsTh && qsArt && qsArt.shots && qsArt.shots[qsIdx]) {
          var sh = qsArt.shots[qsIdx];
          var sLabel = '@截图#' + sh.step + ' (' + sh.title + ')';
          addComposerRef(qsTh.id, {
            id: 'ref-' + Date.now(),
            kind: 'screenshot',
            label: sLabel,
            artifactId: qsArt.id,
            stepIdx: qsIdx
          });
          pushToast('已附加 ' + sLabel + ' 到输入框', 'online');
          render();
          focusComposerTextarea(qsTh.id);
        }
        break;
      }
      case 'remove-ref': {
        var rmTid = btn.getAttribute('data-thread');
        var rmIdx = Number(btn.getAttribute('data-idx'));
        if (state.composerRefs[rmTid]) {
          state.composerRefs[rmTid].splice(rmIdx, 1);
          render();
        }
        break;
      }
      case 'set-shot-mode':
        state.aShotMode = btn.getAttribute('data-mode') || 'single';
        render();
        break;
      case 'select-shot':
        state.aShotIndex = Number(btn.getAttribute('data-idx')) || 0;
        if (state.aShotMode === 'compare') state.aShotMode = 'single';
        render();
        break;
      case 'step-shot': {
        var delta = Number(btn.getAttribute('data-delta')) || 0;
        var foundSt = state.aInspectorMode === 'artifact' ? findAnyArtifactById(state.aActiveArtifactId) : null;
        var activeArt = (foundSt && foundSt.artifact) || getResolvedActiveArtifact(getActiveDirAThread());
        var total = (activeArt && activeArt.shots) ? activeArt.shots.length : 4;
        state.aShotIndex = (state.aShotIndex + delta + total) % total;
        render();
        break;
      }
      case 'copy-doc': {
        var dArtId = btn.getAttribute('data-artifact');
        var foundD = findAnyArtifactById(dArtId);
        var dArt = (foundD && foundD.artifact) || findArtifactById(getActiveDirAThread(), dArtId);
        if (dArt) copyTextToClipboard(dArt.rawMarkdown || dArt.title, dArt.name);
        break;
      }
      case 'jump-doc-sec': {
        var secEl = document.getElementById(btn.getAttribute('data-sec'));
        if (secEl) secEl.scrollIntoView({ behavior: 'smooth', block: 'start' });
        break;
      }
      case 'set-diff-mode':
        state.aDiffMode = btn.getAttribute('data-mode') || 'unified';
        render();
        break;
      case 'select-diff-file':
        state.aSelectedFileIdx = Number(btn.getAttribute('data-idx')) || 0;
        render();
        break;
      case 'inspect-file': {
        var targetFile = btn.getAttribute('data-file');
        var curThread = getActiveDirAThread();
        if (curThread && curThread.files) {
          for (var i = 0; i < curThread.files.length; i++) {
            if (curThread.files[i].path === targetFile) state.aSelectedFileIdx = i;
          }
        }
        state.aInspectorOpen = true;
        state.aInspectorTab = 'changes';
        render();
        break;
      }
      case 'toggle-tool': {
        var tcid = btn.getAttribute('data-tool');
        state.expandedTools[tcid] = !state.expandedTools[tcid];
        render();
        break;
      }
      case 'open-cite':
        pushToast('出处定位：' + btn.getAttribute('data-cite'), 'accent');
        break;
      case 'rollback-snap':
        pushToast('已回退本地 worktree 至快照 ' + btn.getAttribute('data-ref') + '（未推送远端）', 'online');
        break;
      case 'new-thread':
        createNewProjectThread(btn.getAttribute('data-project'));
        break;
      case 'run-action':
        spawnActionThread(btn.getAttribute('data-project'), btn.getAttribute('data-action'));
        break;
      case 'run-patrol': {
        var prj = getProject(btn.getAttribute('data-project'));
        if (prj) {
          if (prj.patrol) prj.patrol.updatedAt = '刚刚';
          if (prj.definition) prj.definition.updatedAt = '刚刚';
          pushToast('已完成「' + prj.name + '」跨源巡检并刷新档案', 'online');
          render();
        }
        break;
      }
      case 'toast-add-proj':
        pushToast('桌面端将通过 rfd 原生文件夹选择器添加本地项目目录', 'accent');
        break;
      case 'toggle-ob-diff': {
        var obid = btn.getAttribute('data-outbox');
        var obOn = !!state.obRevDiff[obid] || !!state.editingOutboxDiff[obid];
        state.obRevDiff[obid] = !obOn;
        state.editingOutboxDiff[obid] = false;
        render();
        break;
      }
      case 'preflight-outbox': {
        var ob = getOutbox(btn.getAttribute('data-outbox'));
        if (ob) {
          var pfRes = runOutboxPreflight(ob);
          if (!pfRes.ok) {
            ob.preflight = null;
            pushToast(pfRes.reason, 'danger');
          } else {
            ob.preflight = { hash: pfRes.hash, time: pfRes.time };
            pushToast('Dry-run 预检通过 · 已锁定 SHA-256 ' + pfRes.hash.slice(0, 8) + '…', 'online');
          }
          render();
        }
        break;
      }
      case 'reset-outbox':
        resetOutboxDraft(btn.getAttribute('data-outbox'));
        break;
      case 'approve-outbox':
        approveOutbox(btn.getAttribute('data-outbox'), btn.getAttribute('data-hash'));
        break;
      case 'reject-outbox':
        rejectOutbox(btn.getAttribute('data-outbox'));
        break;
      case 'answer-ask': {
        var w = getWaiting(btn.getAttribute('data-waiting'));
        var ans = btn.getAttribute('data-answer');
        if (w) {
          w.status = 'done';
          if (w.laneId && state.threads[w.laneId]) {
            state.threads[w.laneId].messages.push({ id: 'm-ask-' + Date.now(), kind: 'user', time: '刚刚', text: '答复询问卡：' + ans });
            simulateStreamingReply(state.threads[w.laneId], ans, false);
          }
          advanceWaitingAfterResolve();
          pushToast('已回传选择至线程 ' + w.projectId + ' 继续执行', 'online');
          render();
        }
        break;
      }
      case 'answer-ask-custom': {
        var wk = getWaiting(btn.getAttribute('data-waiting'));
        if (wk && (wk.replyText || '').trim()) {
          wk.status = 'done';
          var txt = wk.replyText.trim();
          if (wk.laneId && state.threads[wk.laneId]) {
            state.threads[wk.laneId].messages.push({ id: 'm-ask-' + Date.now(), kind: 'user', time: '刚刚', text: '答复询问卡：' + txt });
          }
          advanceWaitingAfterResolve();
          pushToast('已回传自定义答复并唤醒线程', 'online');
          render();
        } else {
          pushToast('请先输入自定义答复内容或点击上方快捷选项', 'pending');
        }
        break;
      }
      case 'ack-waiting': {
        var wa = getWaiting(btn.getAttribute('data-waiting'));
        if (wa) {
          wa.status = 'done';
          advanceWaitingAfterResolve();
          pushToast('已收下 D23 复核结论（保留工作区审计记录）', 'online');
          render();
        }
        break;
      }
      case 'apply-update': {
        var wu = getWaiting(btn.getAttribute('data-waiting'));
        if (wu) wu.status = 'done';
        state.seat.devices.forEach(function (d) {
          if (d.aligned === false) {
            d.version = state.seat.hubVersion;
            d.aligned = true;
          }
        });
        advanceWaitingAfterResolve();
        pushToast('nsh-updater 更新完成：MacBook-Studio 已对齐 ' + state.seat.hubVersion, 'online');
        render();
        break;
      }
      case 'jump-thread':
        jumpToThread(btn.getAttribute('data-thread'));
        break;
      case 'send-composer': {
        var tid = btn.getAttribute('data-thread');
        var th = state.threads[tid];
        var content = (state.composerDrafts[tid] || '').trim();
        var attachedRefs = (state.composerRefs[tid] || []).slice();
        if (!th || (!content && !attachedRefs.length)) {
          pushToast('请输入消息内容或引用产物后再发送', 'pending');
          return;
        }
        var finalContent = content || '请结合我引用的产物给出进一步建议。';
        var isInterject = th.status === 'running';
        state.composerDrafts[tid] = '';
        state.composerRefs[tid] = [];
        th.messages.push({
          id: 'm-u-' + Date.now(),
          kind: 'user',
          time: '刚刚',
          text: finalContent,
          refs: attachedRefs,
          interject: isInterject
        });
        if (tid === 'main' && state.aRoute === 'today') {
          state.aRoute = 'main';
        }
        pushToast(isInterject ? '已将插话送达当前运行中的会话' : '已发送至 ' + th.agent, 'accent');
        simulateStreamingReply(th, finalContent, isInterject, attachedRefs);
        break;
      }
      case 'stop-thread': {
        var ts = state.threads[btn.getAttribute('data-thread')];
        if (ts) {
          clearStreamTimers();
          ts.status = 'paused';
          pushToast('已停止当前轮次，可随时点击「继续本轮」', 'pending');
          render();
        }
        break;
      }
      case 'resume-thread': {
        var tr = state.threads[btn.getAttribute('data-thread')];
        if (tr) {
          pushToast('已续跑本轮（§4.7 自动续注目标与进度）', 'online');
          simulateStreamingReply(tr, '继续本轮', false);
        }
        break;
      }
      case 'sim-stream': {
        var tsim = state.threads[btn.getAttribute('data-thread')];
        if (tsim) {
          simulateStreamingReply(tsim, '模拟流式更新', false);
        }
        break;
      }
      case 'switch-thread-agent': {
        var tsa = state.threads[btn.getAttribute('data-thread')];
        var nextAg = btn.getAttribute('data-agent');
        if (tsa && nextAg) {
          tsa.agent = nextAg;
          pushToast('当前线程已切换至 ' + nextAg, 'online');
          render();
        }
        break;
      }
      case 'toggle-seat-mode':
        state.seat.mode = state.seat.mode === 'primary' ? 'fallback' : 'primary';
        state.seat.epoch += 1;
        pushToast(state.seat.mode === 'fallback' ? '已模拟切至 VPS 兜底席位 (epoch ' + state.seat.epoch + ')' : '已恢复 Mac 主席位并触发反向交接 (epoch ' + state.seat.epoch + ')', state.seat.mode === 'fallback' ? 'pending' : 'online');
        render();
        break;
      case 'toggle-triage-role':
        state.seat.roles.forEach(function (r) {
          if (r.role === 'triage') {
            if (r.agent === 'agy') {
              r.agent = 'claude-agent-acp (haiku)';
              r.toolsClosed = true;
              if (state.threads['t-web-2']) state.threads['t-web-2'].agent = 'claude-agent-acp';
            } else {
              r.agent = 'agy';
              r.toolsClosed = false;
              if (state.threads['t-web-2']) state.threads['t-web-2'].agent = 'agy';
            }
          }
        });
        pushToast('已更新 triage 角色配置，D22 工具隔离标记实时同步', 'accent');
        render();
        break;
      case 'gen-pair':
        state.seat.pairInvite = 'UT-' + Math.random().toString(36).slice(2, 6).toUpperCase() + '-' + Math.random().toString(36).slice(2, 6).toUpperCase();
        pushToast('已生成一次性 Noise NK 配对邀请码', 'online');
        render();
        break;

    }
  });

  function syncOutboxDomLive(obId, ob) {
    var nextHash = computeOutboxHash(ob);
    var hashNodes = document.querySelectorAll('[data-outbox-hash="' + obId + '"]');
    for (var i = 0; i < hashNodes.length; i++) hashNodes[i].textContent = nextHash;
    var shortNodes = document.querySelectorAll('[data-outbox-hash-short="' + obId + '"]');
    for (var si = 0; si < shortNodes.length; si++) shortNodes[si].textContent = nextHash.slice(0, 8);
    var sendBtns = document.querySelectorAll('.ob-send-btn[data-outbox="' + obId + '"]');
    for (var bi = 0; bi < sendBtns.length; bi++) sendBtns[bi].setAttribute('data-hash', nextHash);
    var verNodes = document.querySelectorAll('[data-outbox-ver="' + obId + '"]');
    for (var vi = 0; vi < verNodes.length; vi++) verNodes[vi].textContent = 'v' + ob.version;
    var dotNodes = document.querySelectorAll('[data-outbox-dot="' + obId + '"]');
    for (var di = 0; di < dotNodes.length; di++) {
      dotNodes[di].className = 'dot ' + (ob.preflight ? 'dot-online' : 'dot-muted');
    }
    var pfNodes = document.querySelectorAll('[data-outbox-preflight="' + obId + '"]');
    for (var j = 0; j < pfNodes.length; j++) pfNodes[j].hidden = !ob.preflight;
    var isCard = isFeishuChannel(ob) && ob.format === 'card' && !!ob.card;
    var isDirtyNow = (ob.versions && ob.versions.length > 0) || ob.body !== ob.originalBody || (isCard && ob.originalCard && JSON.stringify(ob.card) !== JSON.stringify(ob.originalCard));
    var resetNodes = document.querySelectorAll('[data-outbox-reset="' + obId + '"]');
    for (var k = 0; k < resetNodes.length; k++) resetNodes[k].hidden = !isDirtyNow;
    return nextHash;
  }

  function captureOutboxEditStart(ob) {
    if (!ob._dirtyEditSession) {
      ob._preEditSnapshot = {
        version: ob.version,
        body: ob.body,
        format: ob.format,
        card: ob.card ? JSON.parse(JSON.stringify(ob.card)) : null,
        note: ob.lastRevNote || null
      };
      ob._dirtyEditSession = true;
    }
  }

  function commitOutboxManualEdit(ob, changed) {
    var snap = ob._preEditSnapshot;
    ob._dirtyEditSession = false;
    ob._preEditSnapshot = null;
    if (!changed) return;
    if (ob.baseVersion == null) ob.baseVersion = snap ? snap.version : ob.version;
    ob.versions = ob.versions || [];
    if (snap) ob.versions.push(snap);
    ob.version += 1;
    ob.lastRevNote = '手工改稿';
    ob.preflight = null;
    syncOutboxDomLive(ob.id, ob);
    if (!pointerDownInOutboxActions) {
      render();
    }
  }

  // IME composition handling for Chinese input in sidebar filter & ⌘K
  document.addEventListener('compositionstart', function (e) {
    var target = e.target;
    if (!target || !target.getAttribute) return;
    if (target.getAttribute('data-sb-filter') === 'true') sbComposing = true;
    if (target.id === 'cmdk-input') cmdkComposing = true;
  });

  document.addEventListener('compositionend', function (e) {
    var target = e.target;
    if (!target || !target.getAttribute) return;
    if (target.getAttribute('data-sb-filter') === 'true') {
      sbComposing = false;
      state.aSidebarFilter = target.value;
      updateSidebarGroupsInPlace();
      return;
    }
    if (target.id === 'cmdk-input') {
      cmdkComposing = false;
      state.cmdkQuery = target.value;
      state.cmdkIndex = 0;
      render();
    }
  });

  // Live typing without losing focus
  document.addEventListener('input', function (e) {
    var target = e.target;
    if (target.id === 'cmdk-input') {
      state.cmdkQuery = target.value;
      state.cmdkIndex = 0;
      if (!cmdkComposing && !e.isComposing) render();
      return;
    }
    if (target.getAttribute('data-def-editor') === 'true') {
      state.aDefDraft = target.value;
      return;
    }
    if (target.getAttribute('data-sb-filter') === 'true') {
      state.aSidebarFilter = target.value;
      if (sbComposing || e.isComposing) return;
      updateSidebarGroupsInPlace();
      return;
    }
    var revId = target.getAttribute('data-ob-rev');
    if (revId) {
      state.obRevDrafts[revId] = target.value;
      return;
    }
    var cmId = target.getAttribute('data-ob-card-md');
    if (cmId) {
      var cob = getOutbox(cmId);
      if (cob && cob.card) {
        captureOutboxEditStart(cob);
        cob.card.md = target.value;
        cob.body = cob.card.generated ? cob.card.md : Data.cardToPlain(cob.card);
        cob.preflight = null;
        syncOutboxDomLive(cmId, cob);
        var mdNodes = document.querySelectorAll('[data-fs-md="' + cmId + '"]');
        for (var mj = 0; mj < mdNodes.length; mj++) mdNodes[mj].innerHTML = formatMd(cob.card.md);
      }
      return;
    }
    var lane = target.getAttribute('data-composer-lane');
    if (lane) {
      state.composerDrafts[lane] = target.value;
      autoSizeComposer(target);
      return;
    }
    var obId = target.getAttribute('data-outbox-input');
    if (obId) {
      var ob = getOutbox(obId);
      if (ob) {
        captureOutboxEditStart(ob);
        ob.body = target.value;
        if (ob.card && ob.card.generated) ob.card.md = ob.body;
        ob.preflight = null;
        syncOutboxDomLive(obId, ob);
      }
      return;
    }
    var askId = target.getAttribute('data-ask-input');
    if (askId) {
      var w = getWaiting(askId);
      if (w) w.replyText = target.value;
      return;
    }
    if (target.getAttribute('data-div-question') === 'true') {
      state.divination.questionDraft = target.value;
      return;
    }
    var revRdId = target.getAttribute('data-revisit-input');
    if (revRdId) {
      state.divination.revisitDrafts[revRdId] = target.value;
    }
  });

  document.addEventListener('change', function (e) {
    var sel = e.target;
    var obEditId = sel.getAttribute && sel.getAttribute('data-outbox-input');
    if (obEditId) {
      var eob = getOutbox(obEditId);
      if (eob && eob.status === 'queued_unsent') {
        var prevBody = eob._preEditSnapshot ? eob._preEditSnapshot.body : eob.body;
        if (!eob._dirtyEditSession && sel.value !== eob.body) {
          captureOutboxEditStart(eob);
          eob.body = sel.value;
          if (eob.card && eob.card.generated) eob.card.md = eob.body;
        }
        commitOutboxManualEdit(eob, eob.body !== prevBody);
      }
      return;
    }
    var cmEditId = sel.getAttribute && sel.getAttribute('data-ob-card-md');
    if (cmEditId) {
      var ecob = getOutbox(cmEditId);
      if (ecob && ecob.card && ecob.status === 'queued_unsent') {
        var prevMd = (ecob._preEditSnapshot && ecob._preEditSnapshot.card) ? ecob._preEditSnapshot.card.md : ecob.card.md;
        if (!ecob._dirtyEditSession && sel.value !== ecob.card.md) {
          captureOutboxEditStart(ecob);
          ecob.card.md = sel.value;
          ecob.body = ecob.card.generated ? ecob.card.md : Data.cardToPlain(ecob.card);
        }
        commitOutboxManualEdit(ecob, ecob.card.md !== prevMd);
      }
      return;
    }
    var act = sel.getAttribute('data-act');
    if (act === 'div-link-project') {
      state.divination.linkProjectId = sel.value || null;
      return;
    }
    if (act === 'set-project-group') {
      var gp = getProject(sel.getAttribute('data-project'));
      var gg = getGroup(sel.value);
      if (gp && gg) {
        gp.groupId = gg.id;
        state.aGroupCollapsed[gg.id] = false;
        pushToast('已将「' + gp.name + '」移入分组「' + gg.name + '」', 'online');
        render();
      }
      return;
    }
    if (act === 'misc-assign') {
      if (sel.value) assignMiscEvent(sel.getAttribute('data-event'), sel.value);
      return;
    }
    if (act === 'misc-delegate') {
      if (sel.value) delegateMiscEvent(sel.getAttribute('data-event'), sel.value);
      return;
    }
    if (act === 'select-model') {
      var mTid = sel.getAttribute('data-thread');
      var mTh = state.threads[mTid];
      if (mTh) {
        var preset = Data.getModelPreset(sel.value);
        mTh.model = preset.id;
        mTh.agent = preset.agent;
        pushToast('当前线程已切至 ' + preset.label, 'online');
        render();
      }
      return;
    }
    if (act === 'select-agent') {
      var tid = sel.getAttribute('data-thread');
      var t = state.threads[tid];
      if (t) {
        t.agent = sel.value;
        pushToast('当前线程 agent 已切至 ' + t.agent + (threadHasD22Warning(t) ? '（⚠ D22 原生工具未关）' : ''), threadHasD22Warning(t) ? 'pending' : 'online');
        render();
      }
    }
  });

  // ⌘V Paste image/file support in composer
  document.addEventListener('paste', function (e) {
    var ta = e.target;
    if (!ta || !ta.getAttribute || !ta.getAttribute('data-composer-lane')) return;
    var lane = ta.getAttribute('data-composer-lane');
    if (lane === 'review-week') return;
    var cd = e.clipboardData;
    if (cd && cd.items) {
      for (var i = 0; i < cd.items.length; i++) {
        if (cd.items[i].type && cd.items[i].type.indexOf('image/') === 0) {
          e.preventDefault();
          addComposerRef(lane, { id: 'paste-' + Date.now(), kind: 'image', label: '粘贴截图 ' + new Date().toTimeString().slice(0, 5) + '.png' });
          pushToast('已通过 ⌘V 粘贴截图到输入框', 'online');
          render();
          focusComposerTextarea(lane);
          return;
        }
      }
    }
  });

  // Global keyboard shortcuts + Filmstrip ← / → + Outbox approval hotkeys (A / E / R)
  document.addEventListener('keydown', function (e) {
    var key = e.key;
    var lower = key.toLowerCase();
    var isInput = e.target && (e.target.tagName === 'INPUT' || e.target.tagName === 'TEXTAREA' || e.target.tagName === 'SELECT');

    if (key === 'Enter' && e.target && e.target.getAttribute && e.target.getAttribute('data-ob-rev') && !e.isComposing) {
      e.preventDefault();
      applyOutboxRevision(e.target.getAttribute('data-ob-rev'), e.target.value);
      return;
    }
    if ((key === 'Enter' || key === ' ') && e.target && e.target.getAttribute && e.target.getAttribute('role') === 'button' && e.target.tagName !== 'BUTTON' && e.target.getAttribute('data-act')) {
      e.preventDefault();
      e.target.click();
      return;
    }

    // ⌘K / Ctrl+K -> Command Palette
    if ((e.metaKey || e.ctrlKey) && lower === 'k') {
      e.preventDefault();
      state.cmdkOpen = !state.cmdkOpen;
      state.cmdkQuery = '';
      state.cmdkIndex = 0;
      render();
      return;
    }

    // ⌘\ / Ctrl+\ -> Toggle Right 活页 Stage
    if ((e.metaKey || e.ctrlKey) && key === '\\') {
      e.preventDefault();
      state.aInspectorOpen = !state.aInspectorOpen;
      render();
      return;
    }

    // ⌘Enter inside composer -> Send / Interject / Review Reply
    if ((e.metaKey || e.ctrlKey) && key === 'Enter' && e.target && e.target.getAttribute('data-composer-lane')) {
      e.preventDefault();
      var laneId = e.target.getAttribute('data-composer-lane');
      if (laneId === 'review-week') {
        var revBtn = document.querySelector('[data-act="send-review-reply"]');
        if (revBtn) revBtn.click();
        return;
      }
      if (laneId.indexOf('dossier:') === 0) {
        var dosBtn = document.querySelector('[data-act="send-dossier-composer"][data-project="' + laneId.slice(8) + '"]');
        if (dosBtn) dosBtn.click();
        return;
      }
      var sendBtn = document.querySelector('[data-act="send-composer"][data-thread="' + laneId + '"]');
      if (sendBtn) sendBtn.click();
      return;
    }

    // Command Palette navigation
    if (state.cmdkOpen) {
      var list = getCmdkCommands();
      if (key === 'ArrowDown') {
        e.preventDefault();
        state.cmdkIndex = list.length ? (state.cmdkIndex + 1) % list.length : 0;
        render();
      } else if (key === 'ArrowUp') {
        e.preventDefault();
        state.cmdkIndex = list.length ? (state.cmdkIndex - 1 + list.length) % list.length : 0;
        render();
      } else if (key === 'Enter' && !e.isComposing && !cmdkComposing) {
        e.preventDefault();
        executeCommandPaletteItem(state.cmdkIndex);
      } else if (key === 'Escape') {
        state.cmdkOpen = false;
        render();
      }
      return;
    }

    if (key === 'Escape') {
      if (state.seatModalOpen) {
        state.seatModalOpen = false;
        render();
      } else if (state.aInspectorOpen && (state.aRoute === 'today' || (state.aRoute === 'project' && state.aProjectMode === 'dossier'))) {
        state.aInspectorOpen = false;
        render();
      }
      return;
    }

    // Process Screenshots Filmstrip ← / → keyboard scrubbing
    if (!isInput && !e.metaKey && !e.ctrlKey && !e.altKey && (key === 'ArrowLeft' || key === 'ArrowRight')) {
      if (state.aInspectorOpen && (state.aInspectorMode === 'artifact' || state.aInspectorTab === 'artifacts')) {
        var foundKbArt = state.aInspectorMode === 'artifact' ? findAnyArtifactById(state.aActiveArtifactId) : null;
        var activeArt = (foundKbArt && foundKbArt.artifact) || getResolvedActiveArtifact(getActiveDirAThread());
        if (activeArt && activeArt.kind === 'screenshots' && activeArt.shots && activeArt.shots.length) {
          if (state.aShotMode === 'compare') {
            e.preventDefault();
            var step = key === 'ArrowLeft' ? -6 : 6;
            state.aCompareSplit = Math.max(4, Math.min(96, state.aCompareSplit + step));
            render();
            return;
          }
          e.preventDefault();
          var delta = key === 'ArrowLeft' ? -1 : 1;
          var total = activeArt.shots.length;
          state.aShotIndex = (state.aShotIndex + delta + total) % total;
          render();
          return;
        }
      }
    }

    // Outbox / Waiting approval hotkeys (A / E / R) when not typing inside an input
    if (!isInput && !e.metaKey && !e.ctrlKey && !e.altKey && !state.seatModalOpen && state.aInspectorOpen && (state.aInspectorMode === 'outbox' || state.aInspectorMode === 'waiting')) {
      var targetOb = null;
      var targetW = null;
      if (state.aInspectorMode === 'outbox' && state.aActiveOutboxId) {
        targetOb = getOutbox(state.aActiveOutboxId);
      } else if (state.aInspectorMode === 'waiting' && state.aActiveWaitingId) {
        targetW = getWaiting(state.aActiveWaitingId);
        if (targetW && targetW.outboxId) targetOb = getOutbox(targetW.outboxId);
      }

      if (targetOb && targetOb.status === 'queued_unsent') {
        if (lower === 'a') {
          e.preventDefault();
          var btnEl = document.querySelector('.ob-send-btn[data-outbox="' + targetOb.id + '"]');
          var expHash = btnEl ? btnEl.getAttribute('data-hash') : computeOutboxHash(targetOb);
          approveOutbox(targetOb.id, expHash);
        } else if (lower === 'e') {
          e.preventDefault();
          var isCardOb = isFeishuChannel(targetOb) && targetOb.format === 'card' && !!targetOb.card;
          if (isCardOb) {
            state.obCardEdit[targetOb.id] = !state.obCardEdit[targetOb.id];
            render();
            var cardTa = state.obCardEdit[targetOb.id]
              ? document.querySelector('[data-ob-card-md="' + targetOb.id + '"]')
              : document.querySelector('[data-ob-rev="' + targetOb.id + '"]');
            if (cardTa) { cardTa.focus(); try { cardTa.setSelectionRange(cardTa.value.length, cardTa.value.length); } catch (_) {} }
          } else {
            var plainTa = document.querySelector('[data-outbox-input="' + targetOb.id + '"]') || document.querySelector('[data-ob-rev="' + targetOb.id + '"]');
            if (plainTa) { plainTa.focus(); try { plainTa.setSelectionRange(plainTa.value.length, plainTa.value.length); } catch (_) {} }
          }
        } else if (lower === 'r') {
          e.preventDefault();
          rejectOutbox(targetOb.id);
        }
      } else if (targetW && targetW.status === 'pending') {
        if (lower === 'a') {
          e.preventDefault();
          if (targetW.kind === 'rule_candidate') { targetW.status = 'done'; advanceWaitingAfterResolve(); pushToast('已收进长期规则并同步用户级 UT 管理段', 'online'); render(); }
          else if (targetW.kind === 'd23_review') { targetW.status = 'done'; advanceWaitingAfterResolve(); pushToast('已收下 D23 复核结论', 'online'); render(); }
          else if (targetW.kind === 'version_stale') {
            var updBtn = document.querySelector('[data-act="apply-update"][data-waiting="' + targetW.id + '"]');
            if (updBtn) updBtn.click();
          }
        } else if (lower === 'r' && targetW.kind === 'rule_candidate') {
          e.preventDefault();
          targetW.status = 'ignored';
          advanceWaitingAfterResolve();
          pushToast('已忽略此条规则候选', 'accent');
          render();
        }
      }
    }
  });

  // Cleanup Blob URLs on unload
  window.addEventListener('beforeunload', function () {
    activeBlobUrls.forEach(function (u) {
      try { URL.revokeObjectURL(u); } catch (_) {}
    });
  });

  // Boot
  state.dir = detectInitialDir();
  state.theme = loadPersistedTheme();
  state.palette = loadPersistedPalette();
  document.addEventListener('DOMContentLoaded', render);
  if (document.readyState !== 'loading') render();
})(window);
