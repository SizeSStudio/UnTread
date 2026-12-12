/* ==========================================================================
   UnTread v0.30 · Android S2 · Direction A Mobile v1 — 交互原型
   复用 data.js 的虚构世界（UTData.createInitialState），不改桌面端任何文件。
   单手 3 秒定夺 · 随口派活 · 系统分享接单；离线 file:// 直接打开。
   ========================================================================== */
(function () {
  'use strict';

  var D = window.UTData;
  var W = D.createInitialState();
  var T0 = Date.now();

  // ------------------------------------------------------------------ 状态
  var S = {
    tab: 'today',
    theme: 'light',
    bare: false,
    narrow: false,
    stack: [],
    sheet: null,
    animPage: -1,
    todayFilter: 'attn',
    briefOpen: false,
    doneOpen: false,
    projFilter: 'all',
    projQuery: '',
    searchQ: '',
    tools: {},
    drafts: {},
    voice: null,
    typing: {},
    model: 'agy:carbon-high',
    obView: {},
    obEdit: {},
    keyboard: {},
    pf: {},
    blocked: {},
    sending: null,
    aiBusy: null,
    demoFault: 'normal',
    unknownConfirm: {},
    conflictConfirm: {},
    revOpen: {},
    patrolBusy: {},
    share: null,
    shareIdx: 0,
    pair: null,
    notif: null,
    stick: {},
    seq: 0,
    toastSeq: 0,
    toastFn: null,
    sheetNotice: null
  };

  // 手机端精简标题与元信息：桌面端标题偏长，手机上一眼要能读完
  var ITEM_MOBILE = {
    'ti-2': { title: '许航报障：B2 线断连 3 次', meta: '华东自动化交付 · 飞书现场交付群 17:12 · 今晚定是否回退 v2.4.1' },
    'ti-hd-card': { title: 'B2 线回退进度回执', meta: '华东自动化交付 · 发往华东现场交付群（12 人）' },
    'ti-1': { title: '回复陈默：坚守 6 个月排他底线', tag: '待批外发 · 以我名义 · 邮件', meta: '星海战略合作 · 收件人 陈默 · 抄送 林岚' },
    'ti-hn-card': { title: '催办宋明：出库接口字段映射确认', meta: '华南仓储改造 · 无人响应 5h · 盯办 周牧' },
    'ti-3': { title: '收进长期规则：「先给结论、字少、别用比喻」', meta: '提炼自近两日 2 次改稿 · 写入用户级规则' }
  };
  W.todayItems.forEach(function (it) {
    var m = ITEM_MOBILE[it.id];
    if (m) { it.mTitle = m.title; it.mMeta = m.meta; if (m.tag) it.tag = m.tag; }
  });
  function initOutboxState(o) {
    o.revisions = o.revisions || [];
    o.base_version = o.base_version == null ? o.version : o.base_version;
    o.base_hash = o.base_hash || null;
    o.draft_text = o.draft_text == null ? String(o.body || '') : o.draft_text;
    o.dirty = !!o.dirty;
    o.syncing = !!o.syncing;
    o.conflict = o.conflict || null;
    o.delivery_state = o.delivery_state || (o.status === 'sent' ? 'Sent' : 'QueuedUnsent');
    return o;
  }
  W.outbox.forEach(initOutboxState);

  var GROUP_NAME = {};
  W.groups.forEach(function (g) { GROUP_NAME[g.id] = g.name; });

  // ------------------------------------------------------------------ 工具
  function $(s, r) { return (r || document).querySelector(s); }
  function esc(s) {
    return String(s == null ? '' : s).replace(/[&<>"']/g, function (c) {
      return { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c];
    });
  }
  function clock() {
    var mins = 15 * 60 + 32 + Math.floor((Date.now() - T0) / 60000);
    var h = Math.floor(mins / 60) % 24, m = mins % 60;
    return h + ':' + (m < 10 ? '0' : '') + m;
  }
  // 按视觉宽度截断：中文记 1，拉丁字符记 0.55
  function clipW(s, max) {
    s = String(s || ''); var w = 0;
    for (var i = 0; i < s.length; i++) { w += /[\u0000-\u00ff]/.test(s[i]) ? 0.55 : 1; if (w > max) return s.slice(0, i) + '…'; }
    return s;
  }
  function clip(s, n) { s = String(s || '').replace(/\s+/g, ' ').trim(); return s.length > n ? s.slice(0, n) + '…' : s; }
  function P(id) { return W.projects.find(function (p) { return p.id === id; }); }
  function TH(id) { return W.threads[id]; }
  function OB(id) {
    var ob = W.outbox.find(function (o) { return o.id === id; });
    if (!ob) return null;
    if (ob.delivery_state == null) ob.delivery_state = ob.status === 'sent' ? 'Sent' : 'QueuedUnsent';
    if (ob.base_version == null) ob.base_version = ob.version || 1;
    if (ob.draft_text == null) ob.draft_text = String(ob.body || '');
    if (ob.dirty == null) ob.dirty = false;
    if (ob.syncing == null) ob.syncing = false;
    if (ob.conflict == null) ob.conflict = null;
    if (ob.base_hash == null && typeof obHash === 'function') ob.base_hash = obHash(ob);
    return ob;
  }
  function PE(id) { return W.people[id]; }
  function threadsOf(pid) { return Object.keys(W.threads).map(TH).filter(function (t) { return t.projectId === pid; }); }
  function runningThreads() { return Object.keys(W.threads).map(TH).filter(function (t) { return t.status === 'running'; }); }
  function reviewThreads() { return Object.keys(W.threads).map(TH).filter(function (t) { return t.status === 'review'; }); }
  function pendingItems() { return W.todayItems.filter(function (i) { return i.status === 'pending'; }); }
  function findEvent(pid, eid) {
    var p = P(pid); if (p) { var e = (p.events || []).find(function (x) { return x.id === eid; }); if (e) return e; }
    for (var i = 0; i < W.projects.length; i++) {
      var f = (W.projects[i].events || []).find(function (x) { return x.id === eid; });
      if (f) return f;
    }
    return (W.miscEvents || []).find(function (x) { return x.id === eid; });
  }
  function findArtifact(tid, aid) {
    var t = TH(tid);
    var a = t && (t.artifacts || []).find(function (x) { return x.id === aid; });
    if (a) return { a: a, tid: tid };
    var ids = Object.keys(W.threads);
    for (var i = 0; i < ids.length; i++) {
      var f = (W.threads[ids[i]].artifacts || []).find(function (x) { return x.id === aid; });
      if (f) return { a: f, tid: ids[i] };
    }
    return null;
  }
  function modelShort(id) { return D.getModelPreset(id).short; }
  function healthTone(h) { return h === 'red' ? 'red' : (h === 'amber' ? 'amber' : ''); }
  function personByName(name) {
    var ks = Object.keys(W.people);
    for (var i = 0; i < ks.length; i++) if (W.people[ks[i]].name === name) return W.people[ks[i]];
    return null;
  }
  function personLink(id) {
    var p = PE(id); if (!p) return '';
    return '<button class="person" data-act="person" data-id="' + id + '">' + esc(p.name) + '</button>';
  }

  // ------------------------------------------------------------------ 图标（1.6 线宽）
  var IC = {
    search: '<circle cx="11" cy="11" r="6.5"/><path d="m20 20-4.2-4.2"/>',
    chevR: '<path d="m9 6 6 6-6 6"/>',
    chevL: '<path d="m15 6-6 6 6 6"/>',
    chevD: '<path d="m6 9 6 6 6-6"/>',
    today: '<path d="M4 18h16"/><path d="M7 14a5 5 0 0 1 10 0"/><path d="M12 4v3M4.9 7.9l1.6 1.6M19.1 7.9l-1.6 1.6"/>',
    todayOn: '<path d="M4 18h16"/><path d="M7 14a5 5 0 0 1 10 0Z" fill="currentColor"/><path d="M12 4v3M4.9 7.9l1.6 1.6M19.1 7.9l-1.6 1.6"/>',
    chat: '<path d="M5 18.5V7a2 2 0 0 1 2-2h10a2 2 0 0 1 2 2v7a2 2 0 0 1-2 2H8.5Z"/><path d="M9 10h6M9 13h3.5"/>',
    chatOn: '<path d="M5 18.5V7a2 2 0 0 1 2-2h10a2 2 0 0 1 2 2v7a2 2 0 0 1-2 2H8.5Z" fill="currentColor"/><path d="M9 10h6M9 13h3.5" stroke="var(--bg)"/>',
    proj: '<rect x="4" y="4" width="7" height="7" rx="1.6"/><rect x="13" y="4" width="7" height="7" rx="1.6"/><rect x="4" y="13" width="7" height="7" rx="1.6"/><rect x="13" y="13" width="7" height="7" rx="1.6"/>',
    projOn: '<rect x="4" y="4" width="7" height="7" rx="1.6" fill="currentColor"/><rect x="13" y="4" width="7" height="7" rx="1.6"/><rect x="4" y="13" width="7" height="7" rx="1.6"/><rect x="13" y="13" width="7" height="7" rx="1.6" fill="currentColor"/>',
    mic: '<rect x="9" y="3.5" width="6" height="11" rx="3"/><path d="M5.5 11.5a6.5 6.5 0 0 0 13 0M12 18v2.5"/>',
    clip: '<path d="m19 11.5-7.1 7.1a4.5 4.5 0 0 1-6.4-6.4l7.8-7.8a3 3 0 0 1 4.2 4.2l-7.6 7.6a1.5 1.5 0 0 1-2.1-2.1l6.9-6.9"/>',
    up: '<path d="M12 19V5M6 11l6-6 6 6"/>',
    x: '<path d="M6 6l12 12M18 6 6 18"/>',
    lock: '<rect x="5" y="10.5" width="14" height="9.5" rx="2"/><path d="M8 10.5V8a4 4 0 0 1 8 0v2.5"/>',
    check: '<path d="m5 12.5 4.5 4.5L19 7.5"/>',
    alert: '<path d="M12 4 2.8 19.5h18.4Z"/><path d="M12 10v4.5M12 17.2v.1"/>',
    bot: '<rect x="5" y="8" width="14" height="10" rx="2.5"/><path d="M12 4.5V8M9.5 12.5v1M14.5 12.5v1"/>',
    me: '<circle cx="12" cy="8.5" r="3.5"/><path d="M5 19.5a7 7 0 0 1 14 0"/>',
    share: '<path d="M12 15V4M8 8l4-4 4 4"/><path d="M5 12v6a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2v-6"/>',
    link: '<path d="M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1"/><path d="M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1"/>',
    qr: '<rect x="4" y="4" width="6" height="6" rx="1"/><rect x="14" y="4" width="6" height="6" rx="1"/><rect x="4" y="14" width="6" height="6" rx="1"/><path d="M14 14h2v2h-2zM18 18h2v2h-2zM14 18h2M18 14h2"/>',
    moon: '<path d="M19.5 14.5A7.5 7.5 0 1 1 9.5 4.5a6 6 0 0 0 10 10Z"/>',
    sun: '<circle cx="12" cy="12" r="4"/><path d="M12 2.8v2M12 19.2v2M2.8 12h2M19.2 12h2M5.5 5.5l1.4 1.4M17.1 17.1l1.4 1.4M5.5 18.5l1.4-1.4M17.1 6.9l1.4-1.4"/>',
    frame: '<rect x="7" y="3" width="10" height="18" rx="2.5"/><path d="M3 8V5a2 2 0 0 1 2-2M21 8V5a2 2 0 0 0-2-2M3 16v3a2 2 0 0 0 2 2M21 16v3a2 2 0 0 1-2 2"/>',
    bell: '<path d="M6 16.5V11a6 6 0 0 1 12 0v5.5l1.5 2H4.5Z"/><path d="M10 20.5a2 2 0 0 0 4 0"/>',
    ext: '<path d="M14 4h6v6M20 4l-8.5 8.5"/><path d="M18 14v4a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h4"/>',
    refresh: '<path d="M19.5 12a7.5 7.5 0 1 1-2.2-5.3"/><path d="M19.5 4.5v4h-4"/>',
    doc: '<path d="M7 3.5h7l4.5 4.5v12.5H7Z"/><path d="M14 3.5V8h4.5M9.5 12.5h6M9.5 16h6"/>',
    reset: '<path d="M4.5 12a7.5 7.5 0 1 0 2.2-5.3"/><path d="M4.5 4.5v4h4"/>',
    wechat: '<path d="M9.5 5C5.9 5 3 7.4 3 10.4c0 1.7 1 3.2 2.5 4.2L5 17l2.6-1.4c.6.2 1.2.3 1.9.3"/><path d="M14.8 9.5c3.4 0 6.2 2.2 6.2 5 0 1.5-.8 2.8-2.1 3.7l.4 2-2.2-1.2c-.7.2-1.5.4-2.3.4-3.4 0-6.2-2.2-6.2-4.9s2.8-5 6.2-5Z"/>',
    image: '<rect x="4" y="5" width="16" height="14" rx="2"/><circle cx="9" cy="10" r="1.6"/><path d="m4.5 17 4.5-4.5 3.5 3.5 2.5-2.5 4.5 4.5"/>',
    globe: '<circle cx="12" cy="12" r="8.5"/><path d="M3.5 12h17M12 3.5c2.5 2.6 3.5 5.4 3.5 8.5s-1 5.9-3.5 8.5c-2.5-2.6-3.5-5.4-3.5-8.5s1-5.9 3.5-8.5Z"/>'
  };
  function ic(n) {
    return '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">' + (IC[n] || '') + '</svg>';
  }

  // ------------------------------------------------------------------ 迷你 Markdown
  function inl(s) {
    return esc(s).replace(/`([^`]+)`/g, '<code>$1</code>').replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>');
  }
  function md(t) {
    var out = '', list = false, para = [];
    function fp() { if (para.length) { out += '<p>' + para.map(inl).join('<br>') + '</p>'; para = []; } }
    String(t || '').split('\n').forEach(function (l) {
      var m = l.match(/^\s*[-•]\s+(.*)$/);
      if (m) {
        fp();
        if (!list) { out += '<ul>'; list = true; }
        out += '<li>' + inl(m[1]) + '</li>';
      } else {
        if (list) { out += '</ul>'; list = false; }
        if (!l.trim()) fp(); else para.push(l);
      }
    });
    fp();
    if (list) out += '</ul>';
    return out;
  }

  // ------------------------------------------------------------------ 字符级对比（改稿删增）
  function diffHtml(a, b) {
    a = String(a || ''); b = String(b || '');
    if (a === b) return esc(a);
    var p = 0;
    while (p < a.length && p < b.length && a[p] === b[p]) p++;
    var s = 0;
    while (s < a.length - p && s < b.length - p && a[a.length - 1 - s] === b[b.length - 1 - s]) s++;
    var A = a.slice(p, a.length - s), B = b.slice(p, b.length - s);
    var segs = [];
    if (A.length * B.length > 300000) {
      if (A) segs.push(['d', A]);
      if (B) segs.push(['i', B]);
    } else {
      var n = A.length, m = B.length, w = m + 1;
      var dp = new Uint16Array((n + 1) * (m + 1));
      for (var i = n - 1; i >= 0; i--) {
        for (var j = m - 1; j >= 0; j--) {
          dp[i * w + j] = A[i] === B[j] ? dp[(i + 1) * w + j + 1] + 1 : Math.max(dp[(i + 1) * w + j], dp[i * w + j + 1]);
        }
      }
      var x = 0, y = 0;
      function push(k, ch) { var l = segs[segs.length - 1]; if (l && l[0] === k) l[1] += ch; else segs.push([k, ch]); }
      while (x < n && y < m) {
        if (A[x] === B[y]) { push('e', A[x]); x++; y++; }
        else if (dp[(x + 1) * w + y] >= dp[x * w + y + 1]) { push('d', A[x]); x++; }
        else { push('i', B[y]); y++; }
      }
      while (x < n) push('d', A[x++]);
      while (y < m) push('i', B[y++]);
      // 碎片清理：夹在改动之间的 1–2 字相同片段并入删增，读起来不跳字
      var merged = [];
      segs.forEach(function (sg, k) {
        if (sg[0] === 'e' && sg[1].length <= 2 && k > 0 && k < segs.length - 1) {
          merged.push(['d', sg[1]]); merged.push(['i', sg[1]]);
        } else merged.push(sg);
      });
      var dels = '', ins = '';
      segs = [];
      merged.forEach(function (sg) {
        if (sg[0] === 'd') dels += sg[1];
        else if (sg[0] === 'i') ins += sg[1];
        else {
          if (dels) segs.push(['d', dels]);
          if (ins) segs.push(['i', ins]);
          dels = ''; ins = '';
          segs.push(sg);
        }
      });
      if (dels) segs.push(['d', dels]);
      if (ins) segs.push(['i', ins]);
    }
    var mid = segs.map(function (sg) {
      if (sg[0] === 'd') return '<del>' + esc(sg[1]) + '</del>';
      if (sg[0] === 'i') return '<ins>' + esc(sg[1]) + '</ins>';
      return esc(sg[1]);
    }).join('');
    return esc(a.slice(0, p)) + mid + esc(a.slice(a.length - s));
  }

  // ------------------------------------------------------------------ 发件箱：哈希锁 / 预检 / 改稿
  function isFeishu(ob) { return /^飞书/.test(ob.channel || ''); }
  function isMail(ob) { return /^邮件/.test(ob.channel || ''); }
  function preimage(ob) {
    // 与桌面端 app.js computeOutboxHash 同一 outbox_preimage_v2 口径：卡片元数据一并锁入
    var payload = ob.format === 'card' && ob.card ? 'card:' + JSON.stringify(ob.card) : String(ob.body || '');
    return ['outbox_preimage_v2', String(ob.channel || ''), String(ob.target || ''), String(ob.title || ''),
      String(ob.identity || ''), 'v' + ob.version, payload].join('|');
  }
  function obHash(ob) { return D.sha256Hex(preimage(ob)); }
  W.outbox.forEach(function (o) { o.base_hash = obHash(o); });
  function deliveryLabel(ob) {
    return { QueuedUnsent: '排队未发', Preflight: '预检中', Sending: '发送中', Sent: '已发出', Unknown: '结果不明', Conflict: '版本冲突' }[ob.delivery_state] || '排队未发';
  }
  function deliveryTone(ob) {
    return ob.delivery_state === 'Sent' ? 'green' : (ob.delivery_state === 'Conflict' || ob.delivery_state === 'Unknown' ? 'red' : 'amber');
  }
  function payloadText(snap) {
    if (snap.format === 'card' && snap.card) {
      var f = (snap.card.fields || []).map(function (x) { return x[0] + '：' + x[1]; }).join('\n');
      return (f ? f + '\n\n' : '') + String(snap.card.md || '');
    }
    return String(snap.body || '');
  }
  // 删增对比只给人看：去掉 ** 与列表记号，读起来像正文
  function readable(t) { return String(t || '').replace(/\*\*/g, '').replace(/^\s*-\s+/gm, '· '); }
  function snapshot(ob) {
    return { body: ob.body, format: ob.format, card: ob.card ? JSON.parse(JSON.stringify(ob.card)) : null };
  }
  // 内部 ID 形如 ou_ / oc_ / om_ 加长串，出现即阻断（规则与仓库 leak-guard 一致）
  var INTERNAL_ID = /\b(?:o[ucmn])_[0-9a-zA-Z]{6,}/;
  var SECRET = /\b(?:sk-[A-Za-z0-9_-]{12,}|gh[pousr]_[A-Za-z0-9]{12,})/;
  function runPreflight(ob) {
    var txt = payloadText(ob) + '\n' + (ob.target || '') + '\n' + (ob.title || '');
    var h = obHash(ob);
    var checks = [];
    checks.push({ ok: true, t: '哈希锁一致 · outbox_preimage_v2 重算 = ' + h.slice(0, 12) });
    checks.push({ ok: !!String(ob.target || '').trim() && !!ob.channel, t: '渠道与收件人 · ' + clip(ob.channel, 20) });
    checks.push({ ok: !!payloadText(ob).trim(), t: '正文非空 · ' + payloadText(ob).trim().length + ' 字' });
    var idm = txt.match(INTERNAL_ID);
    checks.push({ ok: !idm, t: idm ? '检出内部 ID「' + idm[0].slice(0, 6) + '…」· 已阻断' : '无内部 ID（ou_ / oc_ / om_）' });
    var sm = txt.match(SECRET);
    checks.push({ ok: !sm, t: sm ? '检出疑似密钥 · 已阻断' : '无密钥与令牌' });
    var allOk = checks.every(function (c) { return c.ok; });
    checks.push({ ok: allOk, t: allOk ? '干跑投递通过 · ' + (ob.format === 'card' ? '卡片渲染 1 张' : (isMail(ob) ? '邮件 MIME 校验' : '纯文本 1 条')) : '干跑投递未执行' });
    return { ok: allOk, checks: checks, hash: h, v: ob.version };
  }

  var PRESET = {
    'ob-xinghai-1': {
      short: { body: '陈默好，v2 批注版已看完，附件标了 5 处修改。两处底线：排他期上限 6 个月；违约金按实付金额 100% 双方对等封顶，不先签后补。这两处定下本周即可签；暂难调整的话，可先签 4 周无排他小试点。' },
      soft: { body: '陈默好，感谢贵司这么快回传 v2，批注版附件里标了 5 处具体修改供参考。我们这边主要有两处想再商量：排他期希望控制在 6 个月以内（可附同等条件优先续约权），违约上限希望按实付金额 100% 双方对等封顶，也更希望一次签定、不走先签后补。若这两处能对齐，其余条款本周就能落定；如贵司内部暂不便调整，也可以先从 4 周无排他小试点开始。' },
      due: { append: '烦请 12 月 12 日（周六）前回复意见。' }
    },
    'ob-hd-card': {
      short: { md: '**结论**：B2 线今晚回退 v2.4.1，保明早 08:00 联合拷机。\n- 许航回退后回传 30 分钟心跳曲线' },
      soft: { md: '**结论**：为确保明早 72 小时联合拷机准时启动，B2 线今晚先稳妥回退至 v2.4.1，辛苦现场同学。\n- 回退完成后麻烦许航回传 30 分钟心跳曲线截图\n- 心跳阈值可配置补丁明天白天离线回归，不在现场热更' },
      due: { field: ['完成时限', '今晚 22:00（截图 22:30 前回传）'], mdAppend: '\n- **截止**：22:30 前在群内回传心跳曲线截图' }
    },
    'ob-hn-card': {
      short: { md: '宋明你好，**2 号库区出库接口**库位编码映射等你确认（旧四段 → 新三段），确认后顾远今晚重跑回放压测。' },
      soft: { md: '宋明你好，辛苦抽空看一下：**华南 2 号库区出库接口**的库位编码映射还差你这边确认。\n- 旧 WMS 用「区-排-层-位」四段，新调度端按三段识别\n- 你确认后顾远今晚就能重跑回放压测，有疑问直接在群里说' },
      due: { field: ['期望答复', '今天 21:00 前（逾期转周牧）'], mdAppend: '\n- **请于今天 21:00 前**在本卡片点「我来处理」' }
    },
    'ob-hd-1': {
      short: { body: 'B2 线今晚回退 v2.4.1，保明早 8 点拷机；周牧明天白天做心跳阈值可配置并离线回归，不现场热更。' },
      soft: { body: '辛苦大家。稳妥起见，B2 线今晚先回退到 v2.4.1，确保明早 8 点联合拷机准时启动；心跳阈值可配置的补丁麻烦周牧明天白天按 2s 网闸周期离线回归，不连夜在现场热更。' },
      due: { append: '许航 22:00 前在群里回告回退结果。' }
    }
  };
  function genericText(mode, text) {
    text = String(text || '');
    if (mode === 'short') {
      var parts = text.split(/(?<=[。！？；])/), out = '';
      for (var i = 0; i < parts.length; i++) { if ((out + parts[i]).length > 64 && out) break; out += parts[i]; }
      out = out.replace(/麻烦|辛苦了，|辛苦，|方便的话/g, '');
      return out === text ? text.replace(/[，,][^，,。]*。$/, '。') : out;
    }
    if (mode === 'soft') {
      var t = /^辛苦/.test(text) ? text : '辛苦了，' + text;
      return /随时跟我说/.test(t) ? t : t + (/[。！？]$/.test(t) ? '' : '。') + '有困难随时跟我说。';
    }
    if (mode === 'due') {
      return /前回|截止/.test(text) ? text : text + (/[。！？]$/.test(text) ? '' : '。') + '麻烦今晚 22:00 前回个进度。';
    }
    return text;
  }
  var MODE_LABEL = { short: '更简短', soft: '更委婉', due: '补截止日' };
  function modeFromText(t) {
    if (/短|精简|简洁|压缩|少/.test(t)) return 'short';
    if (/委婉|客气|软|礼貌|温和|语气/.test(t)) return 'soft';
    if (/截止|时间|几点|前回|deadline|日期/.test(t)) return 'due';
    return 'short';
  }
  function applyRewrite(ob, mode) {
    var pr = (PRESET[ob.id] || {})[mode];
    if (ob.format === 'card' && ob.card) {
      if (pr && pr.md) ob.card.md = pr.md;
      else if (pr && pr.field) {
        var hit = false;
        ob.card.fields = (ob.card.fields || []).map(function (f) { if (f[0] === pr.field[0]) { hit = true; return [f[0], pr.field[1]]; } return f; });
        if (!hit) ob.card.fields.push(pr.field.slice());
        if (pr.mdAppend && String(ob.card.md).indexOf(pr.mdAppend.trim()) < 0) ob.card.md = String(ob.card.md) + pr.mdAppend;
      } else ob.card.md = genericText(mode, ob.card.md);
      ob.body = D.cardToPlain(ob.card);
    } else {
      if (pr && pr.body) ob.body = pr.body;
      else if (pr && pr.append) ob.body = String(ob.body).indexOf(pr.append) >= 0 ? ob.body : String(ob.body).replace(/\s*$/, '') + pr.append;
      else ob.body = genericText(mode, ob.body);
    }
  }
  function saveOutboxVersion(ob, reason) {
    if (!ob || ob.status === 'sent' || (!ob.dirty && ob.version === ob.base_version)) return false;
    var prev = snapshot(ob);
    var fromV = ob.version;
    ob.syncing = true;
    ob.version = fromV + 1;
    ob.draft_text = String(ob.body || '');
    ob.base_version = ob.version;
    ob.base_hash = obHash(ob);
    ob.dirty = false;
    ob.syncing = false;
    ob.conflict = null;
    ob.delivery_state = 'QueuedUnsent';
    ob.revisions.push({ from: fromV, to: ob.version, mode: 'manual', label: reason || '手工编辑', time: clock(), prev: prev, prevV: fromV });
    S.pf[ob.id] = null; S.blocked[ob.id] = null;
    S.bumpV = ob.id;
    return true;
  }
  function reviseOutbox(id, mode, instr, quiet) {
    var ob = OB(id); if (!ob || ob.status === 'sent') return;
    var prev = snapshot(ob);
    var fromV = ob.version;
    applyRewrite(ob, mode);
    if (payloadText(ob) === payloadText(prev)) { // 同一指令已生效：换另一种改法，保证 v+1 有实际变化
      applyRewrite(ob, mode === 'short' ? 'soft' : 'short');
    }
    ob.version = fromV + 1;
    ob.draft_text = String(ob.body || '');
    ob.base_version = ob.version;
    ob.base_hash = obHash(ob);
    ob.dirty = false;
    ob.edit_base = null;
    ob.syncing = false;
    ob.conflict = null;
    ob.delivery_state = 'QueuedUnsent';
    ob.revisions.push({ from: fromV, to: ob.version, mode: mode, label: instr ? '「' + clip(instr, 16) + '」' : MODE_LABEL[mode], time: clock(), prev: prev, prevV: fromV });
    S.pf[id] = null; S.blocked[id] = null;
    S.revOpen[id + ':' + (ob.revisions.length - 1)] = true;
    S.bumpV = id;
    if (!quiet) S.revealRev = id;
    if (!quiet) toast('改稿 v' + fromV + ' → v' + ob.version + ' · 哈希已重算', 'amber');
  }

  // ------------------------------------------------------------------ 早报 / 今日
  function tbActions(extra) {
    return '<div class="tb-actions">' + (extra || '') +
      '<button class="icon-btn" data-act="search" aria-label="搜索">' + ic('search') + '</button>' +
      '<button class="seat-pill" data-act="seat" aria-label="席位与连接"><span class="dot green sm"></span>mac-live</button></div>';
  }

  function rowItem(it) {
    var tone = it.tone === 'red' ? 'red' : (it.tone === 'amber' ? 'amber' : 'ink');
    var tag = '<div class="row-tag"><span class="dot sm ' + tone + '"></span><span class="' + (tone === 'red' ? 'tone-red' : (tone === 'amber' ? 'tone-amber' : '')) + '">' + esc(it.tag) + '</span>' +
      (it.kind === 'outbox' ? '<span class="row-badge vchip">' + esc((OB(it.outboxId) || {}).identity === 'bot' ? '机器人' : '我') + ' v' + ((OB(it.outboxId) || {}).version || 1) + '</span>' : '') + '</div>';
    var title = esc(it.mTitle || it.title);
    if (it.kind === 'event') {
      var ev = findEvent(it.projectId, it.eventId) || {};
      var resp = ev.response ? '<div class="row-resp"><span class="dot sm red"></span><span class="t-red">' + esc(ev.response.label.replace(' · ', ' ')) + '</span><span class="sep">·</span>指派 ' + personLink(ev.assignee) + '<span class="sep">·</span>盯办 ' + personLink(ev.watcher) + '</div>' : '';
      var w = PE(ev.watcher);
      return '<div class="row pressable">' + tag +
        '<button class="row-hit" data-act="event" data-pid="' + it.projectId + '" data-eid="' + it.eventId + '" data-item="' + it.id + '"><div class="row-main"><div class="row-title">' + title + '</div><span class="row-chev">' + ic('chevR') + '</span></div>' +
        '<div class="row-meta">' + esc(it.mMeta || it.meta) + '</div>' + resp + '</button>' +
        '<div class="row-acts"><button class="btn sm" data-act="remind" data-who="' + (ev.watcher || 'zhoumu') + '" data-pid="' + it.projectId + '" data-eid="' + it.eventId + '">' + ic('bell') + '提醒' + esc(w ? w.name : '盯办人') + '盯进</button>' +
        '<button class="btn sm pri" data-act="decide" data-pid="' + it.projectId + '" data-eid="' + it.eventId + '">拍板 · 今晚回退</button></div></div>';
    }
    if (it.kind === 'outbox') {
      return '<div class="row pressable">' + tag + '<button class="row-hit" data-act="ob" data-id="' + it.outboxId + '" data-item="' + it.id + '"><div class="row-main"><div class="row-title">' + title + '</div><span class="row-chev">' + ic('chevR') + '</span></div>' +
        '<div class="row-meta">' + esc(it.mMeta || it.meta) + '</div></button></div>';
    }
    if (it.kind === 'rule') {
      return '<div class="row pressable">' + tag + '<button class="row-hit" data-act="rule" data-id="' + it.waitingId + '" data-item="' + it.id + '"><div class="row-main"><div class="row-title">' + title + '</div><span class="row-chev">' + ic('chevR') + '</span></div>' +
        '<div class="row-meta">' + esc(it.mMeta || it.meta) + '</div></button>' +
        '<div class="row-acts"><button class="btn sm pri" data-act="rule-yes" data-item="' + it.id + '">收进</button><button class="btn sm quiet" data-act="rule-no" data-item="' + it.id + '">忽略</button></div></div>';
    }
    return '';
  }
  function rowDone(it) {
    var act = it.kind === 'outbox' ? 'ob' : (it.kind === 'event' ? 'event' : 'rule');
    var attrs = it.kind === 'outbox' ? 'data-id="' + it.outboxId + '"' : (it.kind === 'event' ? 'data-pid="' + it.projectId + '" data-eid="' + it.eventId + '"' : 'data-id="' + it.waitingId + '"');
    return '<button class="row pressable is-done" data-act="' + act + '" ' + attrs + '><div class="row-tag"><span class="dot sm ' + (it.doneTone || 'green') + '"></span>' + esc(it.doneLabel || '已处理') + '</div>' +
      '<div class="row-main"><div class="row-title">' + esc(it.mTitle || it.title) + '</div></div></button>';
  }

  function prowCompact(p) {
    var tone = healthTone(p.health);
    return '<button class="prow" data-act="project" data-pid="' + p.id + '"><span class="dot ' + (tone || 'hollow') + '"></span>' +
      '<span class="prow-name">' + esc(p.name) + '</span><span class="prow-lbl ' + tone + '">' + esc(p.healthLabel) + '</span>' +
      '<span class="prow-sum">' + esc(p.summaryLine) + '</span></button>';
  }
  function prowFull(p) {
    var tone = healthTone(p.health);
    var ts = threadsOf(p.id);
    var run = ts.filter(function (t) { return t.status === 'running'; }).length;
    var rev = ts.filter(function (t) { return t.status === 'review'; }).length;
    var obN = W.outbox.filter(function (o) { return o.projectId === p.id && o.status !== 'sent' && o.status !== 'returned'; }).length;
    return '<button class="prow" data-act="project" data-pid="' + p.id + '"><span class="dot ' + (tone || 'hollow') + '"></span>' +
      '<span class="prow-name">' + esc(p.name) + '<span class="code">' + esc(p.short) + '</span></span><span class="prow-lbl ' + tone + '">' + esc(p.healthLabel) + '</span>' +
      '<span class="prow-sum">' + esc(p.summaryLine) + '</span>' +
      '<span class="prow-meta"><span>线程 ' + ts.length + '</span>' + (run ? '<span class="run"><span class="dot sm green"></span>' + run + ' 运行中</span>' : '') +
      (rev ? '<span class="t-amber">' + rev + ' 待复核</span>' : '') + (obN ? '<span class="t-amber">' + obN + ' 待批外发</span>' : '') +
      '<span>巡检 ' + esc(p.patrol.updatedAt) + '</span></span></button>';
  }

  function viewToday() {
    var pend = pendingItems();
    var done = W.todayItems.filter(function (i) { return i.status !== 'pending'; });
    var nRun = runningThreads().length;
    var attn = W.projects.filter(function (p) { return p.health !== 'normal'; });
    var b = W.briefing, lens = b.privateLens;

    var list;
    if (!pend.length) list = '<div class="empty">都定夺完了。新的待定夺会出现在这里，也会推到飞书私聊。</div>';
    else list = pend.map(rowItem).join('');
    if (done.length) {
      list += '<button class="done-fold ' + (S.doneOpen ? 'open' : '') + '" data-act="done-fold">' + ic('chevR') + '已处理 ' + done.length + '</button>';
      if (S.doneOpen) list += done.map(rowDone).join('');
    }

    var brief = '<div class="brief ' + (S.briefOpen ? 'open' : '') + '">' +
      '<button class="brief-head" data-act="brief"><span class="brief-ico">' + ic('sun') + '</span><span class="brief-txt"><div class="brief-t1">早报与今日一卦</div>' +
      '<div class="brief-t2">' + esc(b.generatedAt) + ' 早报 · ' + esc(lens.hexTitle) + '</div></span><span class="chev">' + ic('chevR') + '</span></button>' +
      '<div class="brief-body"><div class="brief-verdict">' + esc(W.todaySummary.verdict) + '</div>' +
      '<div class="deltas">' + b.projectDeltas.map(function (d) {
        var t = d.tone === 'danger' ? 'red' : (d.tone === 'pending' ? 'amber' : 'green');
        return '<div class="delta"><span class="dot ' + t + '"></span><div><b>' + esc(d.name) + '</b> · ' + esc(d.line) + '</div></div>';
      }).join('') + '</div>' +
      '<div class="quiet">' + esc(b.quietNote) + '</div>' +
      '<div class="hex"><div class="hex-t">' + esc(lens.hexTitle) + '</div><div class="hex-b">' + esc(lens.hexBrief) + '</div><div class="hex-p">' + esc(lens.practice) + '</div></div>' +
      '<div class="brief-acts"><button class="btn sm" data-act="brief-page">' + ic('doc') + '完整早报</button><button class="btn sm" data-act="go-main">' + ic('chat') + '去主对话聊</button></div></div></div>';

    var projs;
    if (S.todayFilter === 'attn') projs = attn.map(prowCompact).join('');
    else if (S.todayFilter === 'all') projs = W.projects.map(prowCompact).join('');
    else projs = W.groups.map(function (g) {
      var ps = W.projects.filter(function (p) { return p.groupId === g.id; });
      if (!ps.length) return '';
      return '<div class="ghead"><b>' + esc(g.name) + '</b><span class="mono">' + ps.length + '</span></div>' + ps.map(prowCompact).join('');
    }).join('');

    return '<header class="tb tb-fade" data-tb="today"><div class="tb-titles"><div class="tb-title">今日</div></div>' + tbActions() + '</header>' +
      '<div class="scroll" data-sk="today">' +
      '<div class="hero"><div class="eyebrow">' + esc(W.todaySummary.dateLabel) + '</div><h1>今日</h1>' +
      '<div class="hero-meta"><span><b>' + pend.length + '</b> 件事等你定夺</span><i>·</i><span>' + W.projects.length + ' 个项目</span><i>·</i><span>' + nRun + ' 运行中</span></div></div>' +
      '<div class="sec-head"><span class="sec-title">待你定夺</span><span class="sec-n">' + pend.length + '</span></div>' +
      '<div class="list">' + list + '</div>' + brief +
      '<div class="sec-head"><span class="sec-title">项目总览</span><button class="sec-link" data-act="tab" data-tab="projects">全部项目' + ic('chevR') + '</button></div>' +
      '<div class="chips">' +
      '<button class="chip ' + (S.todayFilter === 'attn' ? 'on' : '') + '" data-act="today-filter" data-f="attn">需关注 <span class="n">' + attn.length + '</span></button>' +
      '<button class="chip ' + (S.todayFilter === 'all' ? 'on' : '') + '" data-act="today-filter" data-f="all">全部 <span class="n">' + W.projects.length + '</span></button>' +
      '<button class="chip ' + (S.todayFilter === 'group' ? 'on' : '') + '" data-act="today-filter" data-f="group">按分组</button></div>' +
      '<div class="list" style="margin-top:12px">' + projs + '</div><div class="pad-b"></div></div>';
  }

  // ------------------------------------------------------------------ 对话（主对话 / 线程共用）
  function renderMsg(m, ctx) {
    if (m.kind === 'user') {
      var sc = m.share ? '<div class="share-card"><div class="sc-src">系统分享 · ' + esc(m.share.src) + '</div><div class="sc-t">' + esc(m.share.title) + '</div></div>' : '';
      return '<div class="msg me">' + sc + (m.text ? '<div class="bubble">' + esc(m.text) + '</div>' : '') + '<div class="msg-time">' + esc(m.time || '') + '</div></div>';
    }
    var t = TH(ctx);
    var tools = (m.tools || []).map(function (tc) {
      var key = ctx + ':' + tc.id;
      var open = !!S.tools[key];
      var hasDiff = t && (t.files || []).length && (tc.name === 'edit_file' || tc.file);
      return '<div class="tool ' + (open ? 'open' : '') + '"><button class="tool-head" data-act="tool" data-key="' + esc(key) + '">' +
        '<svg class="caret" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="m9 6 6 6-6 6"/></svg>' +
        '<span class="tool-name">' + esc(tc.name) + '</span><span class="tool-sum">' + esc(tc.summary) + '</span><span class="tool-badge">' + esc(tc.badge || '') + '</span></button>' +
        '<div class="tool-body">' + (tc.input ? '<div class="kv">input</div><div class="pre">' + esc(tc.input) + '</div>' : '') +
        (tc.output ? '<div class="kv">output</div><div class="pre">' + esc(tc.output) + '</div>' : '') +
        (hasDiff ? '<div class="tool-acts"><button class="btn sm" data-act="diff" data-tid="' + ctx + '" data-fi="0">看 Diff · ' + t.files.length + ' 个文件</button></div>' : '') +
        '</div></div>';
    }).join('');
    // 带 Diff 的工具行在折叠时也给出入口：一眼可点，不必先展开
    var diffLink = '';
    if (t && (t.files || []).length && (m.tools || []).some(function (tc) { return tc.name === 'edit_file' || tc.file; }) &&
      !(m.tools || []).some(function (tc) { return S.tools[ctx + ':' + tc.id]; })) {
      var add = 0, rem = 0; t.files.forEach(function (f) { add += f.added; rem += f.removed; });
      diffLink = '<div class="tool-acts"><button class="btn sm" data-act="diff" data-tid="' + ctx + '" data-fi="0">看 Diff · ' + t.files.length + ' 个文件 <span class="mono t-green">+' + add + '</span><span class="mono t-red">−' + rem + '</span></button></div>';
    }
    var anchors = (m.artifactAnchors || []).map(function (an) {
      var f = findArtifact(ctx, an.artifactId); if (!f) return '';
      var k = f.a.kind, ico = k === 'html' ? 'HTML' : (k === 'doc' ? 'MD' : (k === 'docx' ? 'DOCX' : (k === 'screenshots' ? 'IMG' : '早报')));
      return '<button class="anchor" data-act="art" data-tid="' + f.tid + '" data-aid="' + f.a.id + '"><span class="anchor-ico">' + ico + '</span><span class="anchor-txt"><div class="anchor-name ' + (k === 'briefing' ? '' : 'mono') + '">' + esc(an.label.replace(/[《》]/g, '')) + '</div><div class="anchor-meta">' + esc(an.meta || f.a.summary || '') + '</div></span><span class="chev">' + ic('chevR') + '</span></button>';
    }).join('');
    var obs = (m.obAnchors || []).map(function (id) {
      var ob = OB(id); if (!ob) return '';
      var sent = ob.status === 'sent';
      return '<button class="anchor" data-act="ob" data-id="' + id + '"><span class="anchor-ico ' + (sent ? '' : 'amber') + '">' + (sent ? '已发' : '待批') + '</span><span class="anchor-txt"><div class="anchor-name">' + esc(ob.title) + '</div><div class="anchor-meta">' + esc((ob.identity === 'bot' ? '机器人 · ' : '以我名义 · ') + ob.channel + ' · v' + ob.version) + '</div></span><span class="chev">' + ic('chevR') + '</span></button>';
    }).join('');
    var ev = m.evAnchor ? '<button class="anchor" data-act="event" data-pid="' + m.evAnchor.pid + '" data-eid="' + m.evAnchor.eid + '"><span class="anchor-ico">事件</span><span class="anchor-txt"><div class="anchor-name">' + esc(m.evAnchor.label) + '</div><div class="anchor-meta">' + esc(m.evAnchor.meta) + '</div></span><span class="chev">' + ic('chevR') + '</span></button>' : '';
    return '<div class="msg"><div class="msg-author"><span>' + esc(m.author || 'UnTread') + '</span><span>' + esc(m.time || '') + '</span></div>' +
      '<div class="md">' + md(m.text) + '</div>' + tools + diffLink + anchors + obs + ev + '</div>';
  }

  function composer(key, ph, opts) {
    opts = opts || {};
    var v = S.voice && S.voice.k === key ? S.voice : null;
    var draft = S.drafts[key] || '';
    var top = '';
    if (opts.model) {
      top = '<div class="dock-top"><button class="model-chip" data-act="model" data-k="' + key + '">' + esc(D.getModelPreset(S.model).agent === 'agy' ? 'agy' : 'claude') + ' · ' + esc(modelShort(S.model)) + ic('chevD') + '</button>' +
        '<span class="dock-hint">' + (opts.hint || '') + '</span></div>';
    } else if (opts.hint) {
      top = '<div class="dock-top"><span class="dock-hint" style="margin-left:0">' + opts.hint + '</span></div>';
    }
    var mid = v && v.phase === 'rec'
      ? '<div class="rec-row"><span class="rec-dot"></span><span>正在听写…</span><span class="wave">' + Array.apply(null, Array(18)).map(function (_, i) { return '<i style="animation-delay:' + (i * 53 % 400) + 'ms"></i>'; }).join('') + '</span></div>'
      : '<textarea id="in-' + esc(key) + '" data-bind="draft" data-k="' + esc(key) + '" rows="1" placeholder="' + esc(ph) + '">' + esc(draft) + '</textarea>';
    return '<div class="dock">' + top + '<div class="cbox ' + (v && v.phase === 'rec' ? 'rec' : '') + '">' +
      (opts.noAttach ? '' : '<button class="icon-btn" data-act="attach" aria-label="附件">' + ic('clip') + '</button>') + mid +
      '<button class="icon-btn ' + (v && v.phase === 'rec' ? 'mic-on' : '') + '" data-act="voice" data-k="' + esc(key) + '" aria-label="语音听写">' + ic('mic') + '</button>' +
      '<button class="send-btn" data-act="send" data-k="' + esc(key) + '" aria-label="发送" ' + (draft.trim() ? '' : 'disabled') + '>' + ic('up') + '</button></div></div>';
  }

  function viewMain() {
    var t = TH('main');
    var arts = t.artifacts.length;
    return '<header class="tb lined"><div class="tb-titles"><div class="tb-title">主对话</div><div class="tb-sub"><span class="dot sm green"></span>与飞书私聊同步</div></div>' +
      tbActions('<button class="tb-text-btn" data-act="artifacts" data-tid="main">产物 ' + arts + '</button>') + '</header>' +
      '<div class="scroll" data-sk="main"><div class="msgs"><div class="day-sep">今天 · 12月10日</div>' +
      t.messages.map(function (m) { return renderMsg(m, 'main'); }).join('') +
      (S.typing.main ? '<div class="msg"><div class="msg-author"><span>agy · ' + esc(modelShort(S.model)) + '</span></div><div class="typing"><i></i><i></i><i></i></div></div>' : '') +
      '</div></div>' + composer('main', '跟 UnTread 说，或按住说话…', { model: true, hint: '<span class="dot sm green"></span>Mac 主席位' });
  }

  // ------------------------------------------------------------------ 项目
  function viewProjects() {
    var q = S.projQuery.trim().toLowerCase();
    var f = S.projFilter;
    var list = W.projects.filter(function (p) {
      if (f === 'attn' && p.health === 'normal') return false;
      if (f !== 'all' && f !== 'attn' && p.groupId !== f) return false;
      if (!q) return true;
      var hay = [p.name, p.summaryLine, p.healthLabel, p.short].concat((p.keyPeople || []).map(function (k) { return PE(k) ? PE(k).name : ''; }))
        .concat(threadsOf(p.id).map(function (t) { return t.title; })).join(' ').toLowerCase();
      return hay.indexOf(q) >= 0;
    });
    var body;
    if (!list.length) body = '<div class="empty">没有匹配「' + esc(S.projQuery) + '」的项目。<br>试试人名、线程名或项目代号。</div>';
    else if (f === 'all' && !q) {
      body = W.groups.map(function (g) {
        var ps = list.filter(function (p) { return p.groupId === g.id; });
        if (!ps.length) return '';
        return '<div class="ghead"><b>' + esc(g.name) + '</b><span class="mono">' + ps.length + '</span></div>' + ps.map(prowFull).join('');
      }).join('');
    } else body = '<div class="list">' + list.map(prowFull).join('') + '</div>';

    var chipDefs = [['all', '全部', W.projects.length], ['attn', '需关注', W.projects.filter(function (p) { return p.health !== 'normal'; }).length]]
      .concat(W.groups.map(function (g) { return [g.id, g.name, W.projects.filter(function (p) { return p.groupId === g.id; }).length]; }));
    var nRun = runningThreads().length, nRev = reviewThreads().length;
    return '<header class="tb" data-tb="projects"><div class="tb-titles"><div class="tb-title">项目</div></div>' + tbActions() + '</header>' +
      '<div class="scroll" data-sk="projects">' +
      '<label class="search-field">' + ic('search') + '<input id="proj-q" data-bind="projq" placeholder="搜项目、线程、人" value="' + esc(S.projQuery) + '" autocomplete="off"></label>' +
      '<div class="chips">' + chipDefs.map(function (c) {
        return '<button class="chip ' + (f === c[0] ? 'on' : '') + '" data-act="proj-filter" data-f="' + c[0] + '">' + esc(c[1]) + ' <span class="n">' + c[2] + '</span></button>';
      }).join('') + '</div>' +
      '<button class="jump" data-act="running"><span class="dot green pulse"></span>运行中 <b>' + nRun + '</b><span class="sep">·</span><span class="dot amber"></span>待复核 <b>' + nRev + '</b><span class="chev">' + ic('chevR') + '</span></button>' +
      '<div style="margin-top:8px">' + body + '</div><div class="pad-b"></div></div>';
  }

  function dayLabel(d) { return d === '12-10' ? '今天' : d; }
  var CAT_RANK = { blocker: 0, decision: 1, artifact: 2, progress: 3, dynamic: 4 };
  function catDot(e) {
    if (e.category === 'blocker') return 'red';
    if (e.category === 'decision') return 'ink';
    if (e.category === 'progress') return 'green';
    return 'hollow';
  }
  function threadStatus(t) {
    if (t.status === 'running') return '<span class="st running">● 运行中</span>';
    if (t.status === 'review') return '<span class="st review">待复核</span>';
    if (t.status === 'done') return '<span class="st">已完成</span>';
    return '<span class="st">空闲</span>';
  }
  function threadDot(t) {
    if (t.status === 'running') return '<span class="dot green pulse"></span>';
    if (t.status === 'review') return '<span class="dot amber"></span>';
    if (t.status === 'done') return '<span class="dot"></span>';
    return '<span class="dot hollow"></span>';
  }
  function trow(t) {
    return '<button class="trow" data-act="thread" data-tid="' + t.id + '">' + threadDot(t) + '<span class="trow-t">' + esc(t.title) + '</span><span class="chev">' + ic('chevR') + '</span>' +
      '<span class="trow-m">' + threadStatus(t) + ' · ' + esc(t.agent) + (t.model ? ' · ' + esc(modelShort(t.model)) : '') + (t.ctxPct ? ' · 上下文 ' + t.ctxPct + '%' : '') + '</span></button>';
  }

  function viewDossier(pid) {
    var p = P(pid);
    var tone = healthTone(p.health);
    var busy = S.patrolBusy[pid];
    var obs = W.outbox.filter(function (o) { return o.projectId === pid && o.status !== 'sent' && o.status !== 'returned'; });
    var byDate = {};
    (p.events || []).forEach(function (e) { (byDate[e.date] = byDate[e.date] || []).push(e); });
    var dates = Object.keys(byDate).sort().reverse();
    var tl = dates.map(function (d) {
      var es = byDate[d].slice().sort(function (a, b) { return (CAT_RANK[a.category] || 9) - (CAT_RANK[b.category] || 9); });
      var e = es[0];
      return '<button class="tl-row" data-act="event" data-pid="' + pid + '" data-eid="' + e.id + '"><span class="tl-date">' + dayLabel(d) + '</span><span class="dot sm ' + catDot(e) + '"></span>' +
        '<span class="tl-t ' + (e.category === 'blocker' ? 'strong' : '') + '">' + esc(e.title) + (es.length > 1 ? ' <span class="mono t-3">+' + (es.length - 1) + '</span>' : '') + '</span></button>';
    }).join('');
    var order = { running: 0, review: 1, idle: 2, done: 3 };
    var ts = threadsOf(pid).sort(function (a, b) { return (order[a.status] || 5) - (order[b.status] || 5); });
    var refs = (p.verdict.refs || []).map(function (r) {
      if (r.kind === 'event') return '<button class="ref" data-act="event" data-pid="' + pid + '" data-eid="' + r.eventId + '">' + esc(r.label) + '</button>';
      return '<button class="ref" data-act="art" data-tid="' + r.threadId + '" data-aid="' + r.artifactId + '">' + esc(r.label) + '</button>';
    }).join('');
    var people = (p.keyPeople || []).map(function (k) {
      var pe = PE(k); if (!pe) return '';
      return '<button class="pchip" data-act="person" data-id="' + k + '"><span class="ava">' + esc(pe.name.slice(0, 1)) + '</span>' + esc(pe.name) + '<span class="role">' + esc(pe.role) + '</span></button>';
    }).join('');
    var acts = (p.actions || []).map(function (a) {
      return '<button class="btn sm" data-act="proj-action" data-pid="' + pid + '" data-aid="' + a.id + '">' + (/patrol/.test(a.cmd) ? ic('refresh') : '') + esc(a.label) + '</button>';
    }).join('') + '<button class="btn sm" data-act="draft-sync" data-pid="' + pid + '">起草今日同步</button><button class="btn sm" data-act="go-main">在主对话里聊</button>';

    return '<section class="scr"><header class="tb has-back"><button class="back-btn" data-act="back">' + ic('chevL') + '返回</button>' +
      '<div class="tb-titles"><div class="tb-title sm">' + esc(p.short) + ' · 档案</div></div>' +
      '<div class="tb-actions"><button class="tb-text-btn ' + (busy ? 'busy' : '') + '" data-act="patrol" data-pid="' + pid + '">' + (busy ? '<span class="dot sm amber"></span>巡检中…' : ic('refresh').replace('<svg', '<svg style="width:15px;height:15px"') + '巡检') + '</button></div></header>' +
      '<div class="scroll" data-sk="dz-' + pid + '">' +
      '<div class="dz-head"><div class="dz-eyebrow"><span>' + esc(p.domainLabel) + '</span><button class="group-chip" data-act="group" data-pid="' + pid + '">' + esc(GROUP_NAME[p.groupId] || '未分组') + ic('chevD') + '</button></div>' +
      '<h1>' + esc(p.name) + '</h1>' +
      '<div class="dz-health"><span class="dot ' + (tone || 'hollow') + '"></span><span class="' + (tone ? 't-' + tone : '') + '">' + esc(p.healthLabel) + '</span><span class="sep">·</span><span class="t-3">巡检 ' + esc(p.patrol.updatedAt) + ' · ' + esc(p.patrol.agent.split('（')[0]) + '</span></div></div>' +
      '<div class="block"><div class="block-label">现状判断</div><div class="verdict ' + tone + '">' + esc(p.verdict.text.replace(/…$/, '。')) + '</div>' + (refs ? '<div class="refs">' + refs + '</div>' : '') + '</div>' +
      (people ? '<div class="block"><div class="block-label">关键人</div><div class="pchips">' + people + '</div></div>' : '') +
      (obs.length ? '<div class="block"><div class="block-label">待批外发 <span class="n">' + obs.length + '</span></div>' + obs.map(function (o) {
        return '<button class="ostrip" data-act="ob" data-id="' + o.id + '"><span class="ostrip-txt"><div class="ostrip-tag">' + (o.identity === 'bot' ? '机器人' : '以我名义') + ' · ' + esc(o.channel) + ' · v' + o.version + '</div><div class="ostrip-t">' + esc(o.title) + '</div></span><span class="chev">' + ic('chevR') + '</span></button>';
      }).join('') + '</div>' : '') +
      '<div class="block"><div class="block-label">一键动作</div><div class="hscroll">' + acts + '</div></div>' +
      '<div class="block"><div class="block-label">时间线 <span class="n">近 7 天 · 一天一行</span></div>' + (tl || '<div class="t-3" style="font-size:13px">暂无事件</div>') + '</div>' +
      '<div class="block"><div class="block-label">线程 <span class="n">' + ts.length + '</span></div>' + (ts.map(trow).join('') || '<div class="t-3" style="font-size:13px">还没有线程，用下面的输入条派活。</div>') + '</div>' +
      '<div class="pad-b"></div></div>' +
      composer('dispatch:' + pid, '派活开线程…', { noAttach: false, hint: '新线程开在 Mac 主席位 · agy · ' + esc(modelShort(S.model)) }) + '</section>';
  }

  function viewThread(tid) {
    var t = TH(tid);
    var p = P(t.projectId);
    var arts = (t.artifacts || []).length;
    var meta = '<div class="thread-meta"><div class="goal">' + esc(t.progress && t.progress.goal || '') + '</div>' +
      (p ? '<span>' + esc(p.name) + '</span>' : '') + (t.branch ? '<span>⎇ ' + esc(t.branch) + '</span>' : '') + (t.pr ? '<span>' + esc(t.pr) + '</span>' : '') +
      (t.ci ? '<span class="t-green">' + esc(t.ci) + '</span>' : '') + (t.ctxPct ? '<span>上下文 ' + t.ctxPct + '%</span>' : '') + '</div>';
    return '<section class="scr"><header class="tb has-back lined"><button class="back-btn" data-act="back">' + ic('chevL') + '</button>' +
      '<div class="tb-titles"><div class="tb-title sm">' + esc(t.title) + '</div><div class="tb-sub">' + threadStatus(t) + '<span>· ' + esc(t.agent) + (t.model ? ' · ' + esc(modelShort(t.model)) : '') + '</span></div></div>' +
      '<div class="tb-actions">' + (arts ? '<button class="tb-text-btn" data-act="artifacts" data-tid="' + tid + '">产物 ' + arts + '</button>' : '') + '</div></header>' +
      '<div class="scroll" data-sk="th-' + tid + '">' + meta + '<div class="msgs">' + t.messages.map(function (m) { return renderMsg(m, tid); }).join('') +
      (S.typing[tid] ? '<div class="msg"><div class="msg-author"><span>' + esc(t.agent) + '</span></div><div class="typing"><i></i><i></i><i></i></div></div>' : '') +
      '</div></div>' + composer('thread:' + tid, '跟这条线程说…') + '</section>';
  }

  function viewDiff(tid, fi) {
    var t = TH(tid);
    var files = t.files || [];
    var f = files[fi] || files[0];
    var add = 0, rem = 0; files.forEach(function (x) { add += x.added; rem += x.removed; });
    var lines = (f.hunks || []).map(function (h) {
      if (h.type === 'hunk') return '<div class="dl hunk">' + esc(h.text) + '</div>';
      var cls = h.type === 'add' ? 'add' : (h.type === 'del' ? 'del' : 'ctx');
      var sg = h.type === 'add' ? '+' : (h.type === 'del' ? '−' : '');
      var code = h.type === 'ctx' ? h.text : String(h.text).replace(/^[+-]/, '');
      return '<div class="dl ' + cls + '"><span class="ln">' + (h.ln || '') + '</span><span class="sg">' + sg + '</span><span class="code">' + esc(code) + '</span></div>';
    }).join('');
    return '<section class="scr"><header class="tb has-back"><button class="back-btn" data-act="back">' + ic('chevL') + '</button>' +
      '<div class="tb-titles"><div class="tb-title sm">Diff · ' + files.length + ' 个文件</div><div class="tb-sub"><span class="mono t-green">+' + add + '</span><span class="mono t-red">−' + rem + '</span><span>· ' + esc(t.branch || t.title) + '</span></div></div></header>' +
      '<div class="file-tabs">' + files.map(function (x, i) {
        return '<button class="ftab ' + (x === f ? 'on' : '') + '" data-act="diff-file" data-fi="' + i + '">' + esc(x.path.split('/').pop()) + '<span class="a">+' + x.added + '</span><span class="r">−' + x.removed + '</span></button>';
      }).join('') + '</div>' +
      '<div class="scroll" data-sk="diff-' + tid + '-' + fi + '"><div class="diff-path"><span>' + esc(f.path) + '</span><span class="stat"><span class="t-green">+' + f.added + '</span> <span class="t-red">−' + f.removed + '</span></span></div>' +
      '<div class="diff">' + lines + '</div><div class="pad-b"></div></div>' +
      '<div class="diff-nav"><button class="btn" data-act="diff-file" data-fi="' + Math.max(0, fi - 1) + '" ' + (fi <= 0 ? 'disabled' : '') + '>' + ic('chevL') + '上一个文件</button>' +
      '<button class="btn" data-act="diff-file" data-fi="' + Math.min(files.length - 1, fi + 1) + '" ' + (fi >= files.length - 1 ? 'disabled' : '') + '>下一个文件' + ic('chevR') + '</button></div></section>';
  }

  function viewHtml(tid, aid) {
    var f = findArtifact(tid, aid); if (!f) return '';
    var a = f.a;
    return '<section class="scr"><header class="tb has-back lined"><button class="back-btn" data-act="back">' + ic('chevL') + '</button>' +
      '<div class="tb-titles"><div class="tb-title sm mono" style="font-size:14px">' + esc(a.name) + '</div><div class="tb-sub">' + esc(a.title || '') + '</div></div></header>' +
      '<div class="wv-meta">' + ic('globe') + 'S2 制品摘要 · 不在应用内渲染 HTML</div>' +
      '<div class="scroll"><div class="artifact-summary"><h2>' + esc(a.title || a.name) + '</h2><p>' + esc(a.summary || '这是一个 HTML 制品。使用系统浏览器打开以查看完整内容。') + '</p>' +
      '<button class="btn pri" data-act="open-browser" data-tid="' + f.tid + '" data-aid="' + aid + '">' + ic('ext') + '使用系统浏览器打开（ACTION_VIEW）</button></div></div></section>';
  }

  function viewDoc(tid, aid) {
    var f = findArtifact(tid, aid); var a = f.a;
    var body = '';
    if (a.kind === 'doc') {
      body = (a.sections || []).map(function (s) {
        return '<h2>' + esc(s.heading) + '</h2>' + (s.blocks || []).map(function (b) {
          if (b.type === 'p') return '<p>' + inl(b.text) + '</p>';
          if (b.type === 'list') return '<ul>' + b.items.map(function (x) { return '<li>' + inl(x) + '</li>'; }).join('') + '</ul>';
          if (b.type === 'code') return '<div class="pre" style="margin-top:10px">' + esc(b.text) + '</div>';
          if (b.type === 'callout') return '<div class="callout ' + esc(b.tone || '') + '">' + inl(b.text) + '</div>';
          if (b.type === 'table') return '<table><tr>' + b.headers.map(function (h) { return '<th>' + esc(h) + '</th>'; }).join('') + '</tr>' + b.rows.map(function (r) { return '<tr>' + r.map(function (c) { return '<td>' + esc(c) + '</td>'; }).join('') + '</tr>'; }).join('') + '</table>';
          return '';
        }).join('');
      }).join('');
    } else if (a.kind === 'docx') {
      body = '<p class="mono" style="font-size:11.5px">' + esc(a.sourceFile) + ' → ' + esc(a.outputFile) + '<br>原件 sha256 ' + esc(a.originalHash) + (a.hashVerified ? ' · 未改动 ✓' : '') + '</p>' +
        (a.annotations || []).map(function (n) {
          return '<div class="ann"><div class="ann-h"><span class="dot ' + (n.severity === 'high' ? 'red' : 'amber') + '"></span>' + esc(n.clause) + '<span class="mono t-3" style="font-weight:400;font-size:11px;margin-left:auto">' + esc(n.severityLabel) + '</span></div>' +
            '<div class="ann-q">' + esc(n.quote) + '</div><div class="ann-r"><b>风险</b> ' + esc(n.risk) + '</div><div class="ann-s"><b>改法</b> ' + esc(n.suggestion) + '</div></div>';
        }).join('');
    } else if (a.kind === 'screenshots') {
      body = (a.shots || []).map(function (s) {
        return '<div class="shot"><div class="shot-img">' + s.svg + '</div><div class="shot-cap"><b>' + s.step + ' · ' + esc(s.title) + '</b> · ' + esc(s.time) + '<br>' + esc(s.note) + '</div></div>';
      }).join('');
    }
    return '<section class="scr"><header class="tb has-back lined"><button class="back-btn" data-act="back">' + ic('chevL') + '</button>' +
      '<div class="tb-titles"><div class="tb-title sm">' + esc(a.name) + '</div><div class="tb-sub">' + esc(a.title || '') + '</div></div></header>' +
      '<div class="scroll" data-sk="doc-' + aid + '"><div class="doc">' + body + '</div></div></section>';
  }

  function viewBrief() {
    var b = W.briefing;
    var must = b.mustReply.map(function (r) {
      var ob = r.draftedOutboxId && OB(r.draftedOutboxId);
      return '<button class="row pressable" data-act="' + (ob ? 'ob' : 'brief-draft') + '" data-id="' + (ob ? ob.id : r.id) + '"><div class="row-tag"><span class="dot sm amber"></span>' + esc(r.person) + ' · ' + esc(r.source) + '</div><div class="row-main"><div class="row-title" style="font-size:14.5px">' + esc(r.summary) + '</div><span class="row-chev">' + ic('chevR') + '</span></div>' +
        '<div class="row-meta">' + (ob ? '草稿已备好 · ' + esc(ob.status === 'sent' ? '已发出' : '待你发出') : '点开起草回复') + '</div></button>';
    }).join('');
    var chase = b.overdueChasing.map(function (c) {
      return '<div class="delta"><span class="dot red"></span><div>' + esc(c.summary) + '</div></div>';
    }).join('');
    return '<section class="scr"><header class="tb has-back lined"><button class="back-btn" data-act="back">' + ic('chevL') + '返回</button><div class="tb-titles"><div class="tb-title sm">今日早报</div><div class="tb-sub">' + esc(b.dateLabel) + ' · ' + esc(b.generatedAt) + ' 生成</div></div></header>' +
      '<div class="scroll" data-sk="brief"><div class="block" style="border-top:0"><div class="verdict">' + esc(W.todaySummary.verdict) + '</div></div>' +
      '<div class="sec-head"><span class="sec-title">必回</span><span class="sec-n">' + b.mustReply.length + '</span></div><div class="list">' + must + '</div>' +
      '<div class="block"><div class="block-label">到期催办</div>' + chase + '</div>' +
      '<div class="block"><div class="block-label">项目异动</div><div class="deltas" style="margin-top:0;border-top:0">' + b.projectDeltas.map(function (d) {
        var t = d.tone === 'danger' ? 'red' : (d.tone === 'pending' ? 'amber' : 'green');
        return '<div class="delta"><span class="dot ' + t + '"></span><div><b>' + esc(d.name) + '</b> · ' + esc(d.line) + '</div></div>';
      }).join('') + '</div><div class="quiet">' + esc(b.quietNote) + '</div></div>' +
      '<div class="block"><div class="block-label">今日一卦</div><div class="hex" style="margin-top:0"><div class="hex-t">' + esc(b.privateLens.hexTitle) + '</div><div class="hex-b">' + esc(b.privateLens.hexBrief) + '</div><div class="hex-b">' + esc(b.privateLens.notice) + '</div><div class="hex-p">' + esc(b.privateLens.practice) + '</div></div></div>' +
      '<div class="pad-b"></div></div></section>';
  }

  function viewSearch() {
    var q = S.searchQ.trim().toLowerCase();
    function mark(s) {
      s = String(s || ''); if (!q) return esc(s);
      var i = s.toLowerCase().indexOf(q); if (i < 0) return esc(s);
      return esc(s.slice(0, i)) + '<mark>' + esc(s.slice(i, i + q.length)) + '</mark>' + esc(s.slice(i + q.length));
    }
    var body = '';
    if (!q) {
      body = '<div class="sr-group">试试</div><div class="suggest">' + ['华东', '周牧', '发件箱', 'Diff', '星海', '运行中'].map(function (s) {
        return '<button class="chip" data-act="search-fill" data-q="' + s + '">' + s + '</button>';
      }).join('') + '</div><div class="sr-group">最近</div>' +
        ['huadong-delivery', 'xinghai-mou', 'ut-core'].map(function (id) { var p = P(id); return '<button class="sr" data-act="project" data-pid="' + id + '"><span class="dot ' + (healthTone(p.health) || 'hollow') + '"></span><span class="sr-txt"><div class="sr-t">' + esc(p.name) + '</div><div class="sr-m">' + esc(p.summaryLine) + '</div></span></button>'; }).join('');
    } else {
      var has = function (s) { return String(s || '').toLowerCase().indexOf(q) >= 0; };
      var items = W.todayItems.filter(function (i) { return i.status === 'pending' && (has(i.mTitle || i.title) || has(i.meta) || has(i.tag) || (q === '发件箱' && i.kind === 'outbox')); });
      var ps = W.projects.filter(function (p) { return has(p.name) || has(p.summaryLine) || has(p.short); });
      var ts = Object.keys(W.threads).map(TH).filter(function (t) { return has(t.title) || (q === '运行中' && t.status === 'running') || (q === 'diff' && (t.files || []).length); });
      var pe = Object.keys(W.people).map(PE).filter(function (p) { return has(p.name) || has(p.role) || has(p.team); });
      if (items.length) body += '<div class="sr-group">待定夺</div>' + items.map(function (i) {
        var act = i.kind === 'outbox' ? 'data-act="ob" data-id="' + i.outboxId + '"' : (i.kind === 'event' ? 'data-act="event" data-pid="' + i.projectId + '" data-eid="' + i.eventId + '"' : 'data-act="rule" data-id="' + i.waitingId + '"');
        return '<button class="sr" ' + act + '><span class="dot ' + (i.tone === 'red' ? 'red' : 'amber') + '"></span><span class="sr-txt"><div class="sr-t">' + mark(i.mTitle || i.title) + '</div><div class="sr-m">' + esc(i.tag) + '</div></span></button>';
      }).join('');
      if (ps.length) body += '<div class="sr-group">项目</div>' + ps.map(function (p) {
        return '<button class="sr" data-act="project" data-pid="' + p.id + '"><span class="dot ' + (healthTone(p.health) || 'hollow') + '"></span><span class="sr-txt"><div class="sr-t">' + mark(p.name) + '</div><div class="sr-m">' + mark(p.summaryLine) + '</div></span></button>';
      }).join('');
      if (ts.length) body += '<div class="sr-group">线程</div>' + ts.map(function (t) {
        return '<button class="sr" data-act="thread" data-tid="' + t.id + '">' + threadDot(t) + '<span class="sr-txt"><div class="sr-t">' + mark(t.title) + '</div><div class="sr-m">' + esc(t.projectId ? P(t.projectId).name : '主对话') + '</div></span></button>';
      }).join('');
      if (pe.length) body += '<div class="sr-group">人</div>' + pe.map(function (p) {
        return '<button class="sr" data-act="person" data-id="' + p.id + '"><span class="ava">' + esc(p.name.slice(0, 1)) + '</span><span class="sr-txt"><div class="sr-t">' + mark(p.name) + '</div><div class="sr-m">' + esc(p.role + ' · ' + p.team) + '</div></span></button>';
      }).join('');
      if (!body) body = '<div class="empty">没有找到「' + esc(S.searchQ) + '」。</div>';
    }
    return '<section class="scr"><header class="tb has-back lined"><button class="back-btn" data-act="back">' + ic('chevL') + '</button>' +
      '<label class="search-field" style="flex:1;margin:0 12px 0 0;height:38px">' + ic('search') + '<input id="search-q" data-bind="search" placeholder="搜项目、线程、人、待定夺" value="' + esc(S.searchQ) + '" autocomplete="off"></label></header>' +
      '<div class="scroll" data-sk="search">' + body + '<div class="pad-b"></div></div></section>';
  }

  function renderPage(pg) {
    if (pg.k === 'dossier') return viewDossier(pg.pid);
    if (pg.k === 'thread') return viewThread(pg.tid);
    if (pg.k === 'diff') return viewDiff(pg.tid, pg.fi || 0);
    if (pg.k === 'html') return viewHtml(pg.tid, pg.aid);
    if (pg.k === 'doc') return viewDoc(pg.tid, pg.aid);
    if (pg.k === 'brief') return viewBrief();
    if (pg.k === 'search') return viewSearch();
    return '';
  }
  function pageSig(pg) { return pg.k + ':' + (pg.pid || pg.tid || '') + ':' + (pg.aid || ''); }

  // ------------------------------------------------------------------ 抽屉
  function sheetHead(title, sub) {
    var notice = S.sheetNotice ? '<div class="sheet-inline-status ' + esc(S.sheetNotice.tone || '') + '">' + esc(S.sheetNotice.text) + '</div>' : '';
    return '<div class="grab" data-grab><i></i></div><div class="sh-head"><div><div class="sh-title">' + title + '</div>' + (sub ? '<div class="sh-sub">' + sub + '</div>' : '') + '</div>' +
      '<button class="icon-btn sh-close" data-act="close-sheet" aria-label="关闭">' + ic('x') + '</button></div>' + notice;
  }

  function fcard(card) {
    var tone = card.tone === 'red' ? 'red' : (card.tone === 'orange' ? 'orange' : '');
    return '<div class="fcard"><div class="fcard-head ' + tone + '"><span class="fcard-h">' + esc(card.header) + '</span>' + (card.tag ? '<span class="fcard-tag">' + esc(card.tag) + '</span>' : '') + '</div>' +
      ((card.fields || []).length ? '<div class="fcard-fields">' + card.fields.map(function (f) { return '<div><div class="fl">' + esc(f[0]) + '</div><div class="fv">' + esc(f[1]) + '</div></div>'; }).join('') + '</div>' : '<div style="height:12px"></div>') +
      '<div class="fcard-md md" style="margin-top:0">' + md(card.md) + '</div>' +
      ((card.actions || []).length ? '<div class="fcard-acts">' + card.actions.map(function (a) { return '<span class="' + (a.primary ? 'p' : '') + '">' + esc(a.label) + '</span>'; }).join('') + '</div>' : '') +
      (card.note ? '<div class="fcard-note">' + esc(card.note) + '</div>' : '') + '</div>';
  }

  function sheetOutbox(id) {
    var ob = OB(id);
    var sent = ob.status === 'sent', returned = ob.status === 'returned';
    var view = ob.format === 'card' && ob.card ? 'card' : 'text';
    var fs = isFeishu(ob), mail = isMail(ob);
    var head = '<div class="grab" data-grab><i></i></div>';
    var eyebrow = '<div class="ob-eyebrow"><span class="idchip ' + (ob.identity === 'bot' ? 'bot' : '') + '">' + ic(ob.identity === 'bot' ? 'bot' : 'me') + (ob.identity === 'bot' ? '机器人' : '以我名义') + '</span>' +
      '<span>' + esc(ob.channel) + '</span><span class="vchip ' + (S.bumpV === id ? 'bumped' : '') + '">v' + ob.version + '</span>' +
      '<button class="icon-btn" style="margin:-8px -12px -8px auto" data-act="close-sheet" aria-label="关闭">' + ic('x') + '</button></div>';
    var editMode = !!S.obEdit[id];
    var keyboardMode = !!S.keyboard[id];
    var toolbar = '<div class="ob-toolbar"><span class="lbl">' + (editMode ? '改稿态' : (view === 'card' ? '卡片预览' : '正文预览')) + '</span>' +
      '<button class="btn sm quiet" data-act="ob-edit" data-id="' + id + '">' + (editMode ? '收起编辑' : '让 AI 改稿') + '</button>' +
      (fs ? '<div class="seg inline"><button class="' + (view === 'text' ? 'on' : '') + '" data-act="ob-view" data-id="' + id + '" data-v="text">纯文本</button><button class="' + (view === 'card' ? 'on' : '') + '" data-act="ob-view" data-id="' + id + '" data-v="card">飞书卡片</button></div>' : '') + '</div>';
    var meta = '';
    if (mail) {
      var parts = String(ob.target).split('、抄送：');
      meta = '<div class="mail-meta"><div><span>收件人</span>' + esc(parts[0].replace(/^收件人：/, '')) + '</div>' + (parts[1] ? '<div><span>抄送</span>' + esc(parts[1]) + '</div>' : '') +
        '<div><span>主题</span>Re: ' + esc(String(ob.channel).split(' · ')[1] || ob.title) + '</div></div>';
    }
    var content = view === 'card'
      ? '<div class="' + (!editMode ? 'outbox-preview-collapsed ' : '') + '">' + fcard(ob.card) + '</div><div class="fcard-edit">卡片标题、字段与按钮一并锁入哈希；改卡片内容请用下方「让 AI 改稿」。</div>'
      : (editMode ? '<textarea class="ob-text" id="ob-text-' + id + '" data-bind="obbody" data-id="' + id + '" ' + (sent ? 'readonly' : '') + '>' + esc(ob.body) + '</textarea>' : '<div class="fcard ob-preview"><div class="fcard-head"><span class="fcard-h">正文预览</span><span class="fcard-tag">v' + ob.version + '</span></div><div class="ob-preview-text">' + esc(clip(ob.body, 240)) + '</div></div>');

    var busy = S.aiBusy === id;
    // 默认态只保留预览和一个改稿入口，改稿态将输入栏贴近抽屉底部
    var ai = sent || returned || !editMode ? '' : '<div class="ai ai-dock ' + (keyboardMode ? 'keyboard-mode' : '') + '"><div class="ai-chips">' + ['short', 'soft', 'due'].map(function (k) { return '<button class="chip sm" data-act="ai-chip" data-id="' + id + '" data-mode="' + k + '" ' + (busy ? 'disabled' : '') + '>' + MODE_LABEL[k] + '</button>'; }).join('') +
      '<span class="ai-tag">draft · Haiku 5.5</span></div>' +
      (busy ? '<div class="ai-busy"><span>改稿中 · v' + ob.version + ' → v' + (ob.version + 1) + '</span><span class="shimmer"></span></div>' : composerAi(id)) +
      '<button class="btn sm quiet" data-act="keyboard-toggle" data-id="' + id + '">模拟软键盘' + (keyboardMode ? '收起' : '弹起') + '</button></div>';

    var revs = ob.revisions.map(function (r, i) {
      var open = !!S.revOpen[id + ':' + i];
      var last = i === ob.revisions.length - 1;
      var after = i + 1 < ob.revisions.length ? ob.revisions[i + 1].prev : snapshot(ob);
      return '<div class="rev"><div class="rev-head"><span class="mono">v' + r.from + ' → v' + r.to + '</span><span class="what">' + esc(r.label) + ' · ' + esc(r.time) + '</span>' +
        '<button class="' + (open ? 'open' : '') + '" data-act="rev-toggle" data-key="' + id + ':' + i + '">对比' + ic('chevR') + '</button>' +
        (last && !sent ? '<button data-act="rev-undo" data-id="' + id + '">' + ic('reset') + '撤回</button>' : '') + '</div>' +
        (open ? '<div class="rev-diff">' + diffHtml(readable(payloadText(r.prev)), readable(payloadText(after))) + '</div>' : '') + '</div>';
    }).reverse().join('');

    var pf = S.pf[id];
    var pfHtml = pf ? '<div class="pf">' + pf.checks.map(function (c) { return '<div class="pf-row ' + (c.ok ? 'ok' : 'bad') + '">' + ic(c.ok ? 'check' : 'x') + '<span>' + esc(c.t) + '</span></div>'; }).join('') + '</div>' : '';
    var alert = S.blocked[id] ? '<div class="ob-alert">' + ic('alert') + '<span>' + esc(S.blocked[id]) + '</span></div>' : '';
    var cites = (ob.cites || []).length ? '<div class="cites"><div class="block-label" style="margin-bottom:4px">依据</div><ul>' + ob.cites.map(function (c) { return '<li>' + esc(c) + '</li>'; }).join('') + '</ul></div>' : '';
    var fault = S.demoFault;
    var faultStatus = fault === 'vps' ? '<div class="sheet-inline-status amber">Mac 离线 · VPS 已接管当前席位，可继续发对话与审批。</div>' : (fault === 'offline' ? '<div class="sheet-inline-status amber">手机离线 · 该审批已排队，TTL 还剩 14 分钟。未发出。</div>' : (fault === 'unknown' ? '<div class="sheet-inline-status red">发送结果不明 · 可能已发出。重试前请先核实对方未收到。</div>' : (fault === 'conflict' ? '<div class="sheet-inline-status red">他端已更新 · 远端 v' + ((ob.version || 1) + 1) + ' 与本地 v' + ob.version + ' 冲突，确认最新版后才能预检。</div><div class="rev-diff">远端最新版：' + esc(ob.conflict && ob.conflict.remoteText || '远端已修改正文') + '<br><br>本地草稿：' + esc(ob.body) + '</div>' : '')));
    var inlineNotice = S.sheetNotice ? '<div class="sheet-inline-status ' + esc(S.sheetNotice.tone || '') + '">' + esc(S.sheetNotice.text) + '</div>' : '';

    var h = obHash(ob);
    var sendLabel = ob.identity === 'bot' ? '以机器人名义发出' : '以我名义发出';
    if (fault === 'conflict' && !ob.conflict) ob.conflict = { remoteVersion: ob.version + 1, remoteHash: h.slice(0, 12), remoteText: String(ob.body || '') + '（远端新增一句）' };
    var st = S.sending && S.sending.id === id ? S.sending.stage : null;
    var btn;
    if (sent) btn = '<button class="btn lg done" disabled>' + ic('check') + '已发出 · ' + esc(ob.sentAt) + '</button>';
    else if (returned) btn = '<button class="btn lg" disabled>已退回 draft 角色</button>';
    else if (fault === 'offline') btn = '<button class="btn pri lg" data-act="ob-queue" data-id="' + id + '">排队未发 · TTL 14 分钟</button>';
    else if (fault === 'unknown' || ob.delivery_state === 'Unknown') btn = '<button class="btn block-red lg" data-act="ob-unknown-confirm" data-id="' + id + '">我已核实对方未收到，允许重试</button>';
    else if (fault === 'conflict' || ob.delivery_state === 'Conflict') btn = '<button class="btn block-red lg" data-act="ob-conflict-confirm" data-id="' + id + '">确认远端最新版并重新预检</button>';
    else if (st === 'hash') btn = '<button class="btn pri lg" disabled style="opacity:1">' + ic('lock') + '校验哈希锁…</button>';
    else if (st === 'pf') btn = '<button class="btn pri lg" disabled style="opacity:1">干跑预检…</button>';
    else if (st === 'ok') btn = '<button class="btn lg done">' + ic('check') + '已发出</button>';
    else btn = '<button class="btn pri lg" data-act="ob-send" data-id="' + id + '">↑ ' + sendLabel + '</button>';
    var pfState = pf ? (pf.ok ? '<span class="pfs ok">预检 ✓</span>' : '<span class="pfs bad">已阻断</span>') : '';
    var stateSummary = '<span class="delivery-state">' + esc(deliveryLabel(ob)) + (ob.dirty ? ' · 未保存' : '') + '</span>';
    var foot = '<div class="sh-foot ob-foot">' + ai + '<div class="hash">' + ic('lock') + '<span class="hash-summary"><span>v' + ob.version + ' · sha256 </span><b id="ob-hash-' + id + '">' + h.slice(0, 12) + '…</b> ' + stateSummary + '</span>' + '<span id="ob-pfs-' + id + '">' + pfState + '</span>' +
      (sent || returned ? '' : '<span class="acts"><button data-act="ob-preflight" data-id="' + id + '">预检</button><button data-act="ob-return" data-id="' + id + '">退回</button></span>') + '</div>' + btn + '</div>';

    return head + inlineNotice + '<div class="sh-body" data-sk="ob-' + id + '">' + faultStatus + eyebrow +
      '<div class="ob-title">' + esc(ob.title) + '</div><div class="ob-target">发往 ' + esc(ob.target) + '</div>' +
      toolbar + meta + content + (revs ? '<div class="block-label" style="margin:18px 0 0">改稿记录 <span class="n">' + ob.revisions.length + '</span></div>' + revs : '') + pfHtml + alert + cites + '</div>' + foot;
  }
  function composerAi(id) {
    var key = 'ai:' + id;
    var v = S.voice && S.voice.k === key ? S.voice : null;
    var draft = S.drafts[key] || '';
    var mid = v && v.phase === 'rec'
      ? '<div class="rec-row"><span class="rec-dot"></span><span>正在听写…</span><span class="wave">' + Array.apply(null, Array(14)).map(function (_, i) { return '<i style="animation-delay:' + (i * 61 % 400) + 'ms"></i>'; }).join('') + '</span></div>'
      : '<textarea id="in-' + key + '" data-bind="draft" data-k="' + key + '" rows="1" placeholder="让 AI 帮我改稿…">' + esc(draft) + '</textarea>';
    return '<div class="cbox ' + (v && v.phase === 'rec' ? 'rec' : '') + '"><span style="width:6px"></span>' + mid +
      '<button class="icon-btn ' + (v && v.phase === 'rec' ? 'mic-on' : '') + '" data-act="voice" data-k="' + key + '" aria-label="语音">' + ic('mic') + '</button>' +
      '<button class="send-btn" data-act="send" data-k="' + key + '" ' + (draft.trim() ? '' : 'disabled') + ' aria-label="改稿">' + ic('up') + '</button></div>';
  }

  function topoSvg(pe) {
    // 人 × 事 小拓扑：左侧项目、中间本人、右侧群；连线 0.5px
    var left = (pe.projects || []).map(function (id) { var p = P(id); return { id: id, label: p ? p.name : id, tone: p ? healthTone(p.health) : '' }; });
    var right = (pe.groups || []).map(function (g) { return { label: g.replace(/^(飞书|邮件|GitHub) · /, ''), kind: g.split(' · ')[0] }; });
    var rows = Math.max(left.length, right.length, 1);
    var TOP = 22, H = rows * 34 + TOP + 4, Wd = 350, cx = 175, cy = TOP + (H - TOP) / 2;
    function y(i, n) { return cy + (i - (n - 1) / 2) * 34; }
    var s = '<svg viewBox="0 0 ' + Wd + ' ' + H + '" role="img" aria-label="人物拓扑">';
    left.forEach(function (n, i) {
      var yy = y(i, left.length);
      s += '<path d="M128 ' + yy + ' C 150 ' + yy + ', 150 ' + cy + ', ' + (cx - 22) + ' ' + cy + '" fill="none" stroke="var(--line-strong)" stroke-width="0.75"/>';
    });
    right.forEach(function (n, i) {
      var yy = y(i, right.length);
      s += '<path d="M' + (cx + 22) + ' ' + cy + ' C 200 ' + cy + ', 200 ' + yy + ', 222 ' + yy + '" fill="none" stroke="var(--line-strong)" stroke-width="0.75" stroke-dasharray="2 2"/>';
    });
    left.forEach(function (n, i) {
      var yy = y(i, left.length);
      s += '<g data-act="project" data-pid="' + n.id + '" style="cursor:pointer"><rect x="0" y="' + (yy - 13) + '" width="128" height="26" rx="13" fill="var(--bg)" stroke="var(--line-strong)" stroke-width="0.5"/>' +
        '<circle cx="13" cy="' + yy + '" r="3" fill="' + (n.tone === 'red' ? 'var(--red)' : (n.tone === 'amber' ? 'var(--amber)' : 'var(--ink4)')) + '"/>' +
        '<text x="22" y="' + (yy + 4) + '" font-size="11.5" fill="var(--ink)">' + esc(clipW(n.label, 8)) + '</text></g>';
    });
    right.forEach(function (n, i) {
      var yy = y(i, right.length);
      s += '<g><rect x="222" y="' + (yy - 13) + '" width="128" height="26" rx="7" fill="var(--bg2)"/><text x="232" y="' + (yy + 4) + '" font-size="11" fill="var(--ink2)">' + esc(clipW(n.label, 8.6)) + '</text></g>';
    });
    s += '<circle cx="' + cx + '" cy="' + cy + '" r="22" fill="var(--inv)"/><text x="' + cx + '" y="' + (cy + 5) + '" text-anchor="middle" font-size="14" font-weight="600" fill="var(--inv-ink)">' + esc(pe.name.slice(0, 1)) + '</text>';
    s += '<text x="64" y="10" text-anchor="middle" font-size="10" fill="var(--ink3)" font-family="var(--font-mono)">项目</text><text x="286" y="10" text-anchor="middle" font-size="10" fill="var(--ink3)" font-family="var(--font-mono)">群与渠道</text>';
    return s + '</svg>';
  }

  function sheetPerson(id) {
    var pe = PE(id);
    var related = (pe.projects || []).map(function (pid) { var p = P(pid); return p ? '<button class="person-row" data-act="project" data-pid="' + pid + '"><span class="dot ' + (healthTone(p.health) || 'hollow') + '"></span><span class="person-copy"><span class="person-name">' + esc(p.name) + '</span><span class="person-meta">' + esc(p.summaryLine || p.healthLabel || '') + '</span></span><span class="chev">' + ic('chevR') + '</span></button>' : ''; }).join('');
    var commitments = (pe.commitments || []).slice().sort(function (a, b) { var r = { overdue: 0, open: 1, done: 2 }; return r[a.status] - r[b.status]; }).slice(0, 4).map(function (c) { return '<div class="cm ' + c.status + '"><div class="cm-t">' + esc(c.text) + '</div><div class="cm-s ' + c.status + '">' + esc(c.status === 'overdue' ? '已超时' : (c.status === 'open' ? '进行中 · ' + c.due : '已完成')) + '</div></div>'; }).join('');
    var chain = pe.chain.map(function (k, i) {
      var c = PE(k); if (!c) return '';
      return (i ? '<span class="chain-link"></span>' : '') + '<button class="chain-node ' + (k === id ? 'me' : '') + '" data-act="person" data-id="' + k + '">' + esc(c.name) + '<span class="role">' + esc(c.role) + '</span></button>';
    }).join('');
    var cms = (pe.commitments || []).slice().sort(function (a, b) { var r = { overdue: 0, open: 1, done: 2 }; return r[a.status] - r[b.status]; }).map(function (c) {
      var lbl = c.status === 'overdue' ? '已超时' : (c.status === 'open' ? '进行中 · ' + c.due : '已完成');
      return '<div class="cm ' + c.status + '"><div class="cm-t">' + esc(c.text) + '</div><div class="cm-s ' + c.status + '">' + esc(lbl) + '</div><div class="cm-m">' + esc((P(c.projectId) || {}).name || '') + ' · ' + esc(c.source) + '</div></div>';
    }).join('');
    return '<div class="grab" data-grab><i></i></div><div class="sh-head"><div class="who"><span class="ava lg">' + esc(pe.name.slice(0, 1)) + '</span><div><div class="who-n">' + esc(pe.name) + '</div><div class="who-r">' + esc(pe.role + ' · ' + pe.team + ' · ' + pe.org) + '</div></div></div>' +
      '<button class="icon-btn sh-close" data-act="close-sheet" aria-label="关闭">' + ic('x') + '</button></div>' +
      '<div class="sh-body" data-sk="pe-' + id + '"><div class="sh-label">汇报链</div><div class="chain">' + chain + '</div>' +
      '<div class="sh-label">关联项目</div><div class="people-list">' + (related || '<div class="t-3" style="font-size:13px">暂无关联项目</div>') + '</div>' +
      '<div class="sh-label">关键承诺</div><div class="commitment-summary">' + (commitments || '暂无进行中的承诺') + '</div></div>' +
      '<div class="sh-foot" style="display:flex;gap:8px"><button class="btn" style="flex:1;height:44px" data-act="draft-dm" data-id="' + id + '">' + ic('chat') + '起草私聊</button>' +
      '<button class="btn pri" style="flex:1;height:44px" data-act="remind" data-who="' + id + '" data-pid="' + (pe.projects[0] || '') + '">' + ic('bell') + '提醒' + esc(pe.name) + '盯进</button></div>';
  }

  function sheetEvent(pid, eid) {
    var e = findEvent(pid, eid); var p = P(pid);
    var catLbl = { blocker: '卡点', decision: '决定', progress: '进展', dynamic: '动态', artifact: '产物' }[e.category] || '事件';
    var tone = e.category === 'blocker' ? 'red' : (e.category === 'progress' ? 'green' : 'ink');
    var quotes = (e.evidence || []).map(function (q) { return '<div class="quote"><div class="quote-h"><b>' + esc(q.speaker) + '</b><span>' + esc(q.time) + '</span></div><div class="quote-t">' + esc(q.text) + '</div></div>'; }).join('');
    var sameDay = p ? (p.events || []).filter(function (x) { return x.date === e.date && x.id !== e.id; }) : [];
    var resp = e.response ? '<div class="row-resp" style="margin-top:10px"><span class="dot sm red"></span><span class="t-red">' + esc(e.response.label) + '</span><span class="sep">·</span>指派 ' + personLink(e.assignee) + '<span class="sep">·</span>盯办 ' + personLink(e.watcher) + '</div>' : '';
    var foot = '';
    if (e.draftPreset) {
      var w = e.watcher ? PE(e.watcher) : null;
      foot = '<div class="sh-foot" style="display:flex;gap:8px">' + (w ? '<button class="btn" style="flex:1;height:46px" data-act="remind" data-who="' + e.watcher + '" data-pid="' + pid + '" data-eid="' + eid + '">' + ic('bell') + '提醒' + esc(w.name) + '盯进</button>' : '') +
        '<button class="btn pri" style="flex:1.3;height:46px" data-act="decide" data-pid="' + pid + '" data-eid="' + eid + '">拍板 · 起草' + (e.draftPreset.channel.indexOf('群') >= 0 ? '群消息' : '回复') + '</button></div>';
    } else {
      foot = '<div class="sh-foot" style="display:flex;gap:8px"><button class="btn" style="flex:1;height:46px" data-act="project" data-pid="' + pid + '">看项目档案</button><button class="btn pri" style="flex:1;height:46px" data-act="go-main">在主对话里聊</button></div>';
    }
    return '<div class="grab" data-grab><i></i></div><div class="sh-head"><div><div class="ev-tag"><span class="dot sm ' + tone + '"></span><span style="color:var(--' + (tone === 'red' ? 'red-ink' : 'ink3') + ')">' + catLbl + (e.hasChat === false ? ' · 无对话事件' : '') + ' · ' + esc(dayLabel(e.date)) + ' ' + esc(e.time) + '</span></div>' +
      '<div class="sh-title" style="margin-top:6px">' + esc(e.title) + '</div><div class="sh-sub">' + esc((p ? p.name + ' · ' : '') + e.source) + '</div>' + resp + '</div>' +
      '<button class="icon-btn sh-close" data-act="close-sheet" aria-label="关闭">' + ic('x') + '</button></div>' +
      '<div class="sh-body" data-sk="ev-' + eid + '">' + (e.summary ? '<div class="verdict" style="font-size:14.5px">' + esc(e.summary) + '</div>' : '') +
      (quotes ? '<div class="sh-label">原话</div>' + quotes : '') +
      (e.logExcerpt ? '<div class="sh-label">现场日志</div><div class="pre">' + esc(e.logExcerpt) + '</div>' : '') +
      (e.attribution ? '<div class="attr">' + esc(e.attribution) + '</div>' : '') +
      (sameDay.length ? '<div class="sh-label">同日其他 ' + sameDay.length + ' 条</div>' + sameDay.map(function (x) { return '<button class="tl-row" data-act="event" data-pid="' + pid + '" data-eid="' + x.id + '"><span class="tl-date">' + esc(x.time) + '</span><span class="dot sm ' + catDot(x) + '"></span><span class="tl-t">' + esc(x.title) + '</span></button>'; }).join('') : '') +
      '</div>' + foot;
  }

  function sheetRule(wid) {
    var w = W.waiting.find(function (x) { return x.id === wid; });
    var it = W.todayItems.find(function (i) { return i.waitingId === wid; });
    var done = it && it.status !== 'pending';
    return sheetHead('规则候选 · S28', '从你近两天的改稿里提炼，只写用户级规则，不碰任何仓库') +
      '<div class="sh-body"><div class="verdict">' + esc(w.ruleText) + '</div><div class="sh-label">依据</div>' +
      w.evidence.map(function (e) { return '<div class="quote"><div class="quote-t" style="font-size:13.5px">' + esc(e) + '</div></div>'; }).join('') +
      '<div class="sh-label">写入位置</div><div class="pre">' + esc(w.targetFile) + '</div></div>' +
      '<div class="sh-foot" style="display:flex;gap:8px">' + (done ? '<button class="btn" style="flex:1;height:46px" disabled>' + esc(it.doneLabel) + '</button>' :
        '<button class="btn" style="flex:1;height:46px" data-act="rule-no" data-item="' + it.id + '">忽略</button><button class="btn pri" style="flex:2;height:46px" data-act="rule-yes" data-item="' + it.id + '">收进长期规则</button>') + '</div>';
  }

  function sheetSeat() {
    var sd = W.seat;
    var seatOffline = S.demoFault === 'vps';
    var rows = [
      ['主席位', seatOffline ? 'mac-live · agy 1.9.4 · 心跳中断' : 'mac-live · agy 1.9.4 · 暖会话', seatOffline ? '<span class="dot sm red"></span> 离线 · VPS 兜底' : '<span class="dot sm green"></span> 在线 · 12 ms', seatOffline ? 'warn' : 'ok'],
      ...(seatOffline ? [['当前席位', 'VPS 兜底 · claude-agent-acp 0.4.2', '<span class="dot sm green"></span> 接管中 · 38 ms', 'ok']] : []),
      ['VPS 兜底', 'claude-agent-acp 0.4.2', '就绪 · 38 ms', ''],
      ['中继', 'ut-relay · Noise NK 端到端', '握手正常 · 0 重放', 'ok'],
      ['代理', 'FlClash · 规则模式', '兼容 · 中继走 443', 'ok'],
      ['本机', 'Pixel-Work · Android Keystore', '已配对 · epoch ' + sd.epoch, 'ok']
    ];
    var demo = '<div class="sh-label">演示容错态（原型）</div><div class="tags"><button class="tag" data-act="fault" data-f="vps">Mac 离线 / VPS 接管</button><button class="tag" data-act="fault" data-f="offline">手机离线 / 排队</button><button class="tag" data-act="fault" data-f="unknown">发送结果不明</button><button class="tag" data-act="fault" data-f="conflict">他端更新冲突</button><button class="tag" data-act="fault" data-f="normal">恢复正常</button></div>' + (S.narrow ? '<div class="tags"><button class="tag" data-act="demo-share">系统分享 ACTION_SEND</button><button class="tag" data-act="demo-deeplink">飞书卡片深链</button><button class="tag" data-act="demo-reset">重置演示</button></div>' : '');
    return sheetHead('席位与连接', 'Hub ' + esc(sd.hubId) + ' · ' + esc(sd.hubVersion)) +
      '<div class="sh-body">' + rows.map(function (r) {
        return '<div class="kvrow"><div><div class="k">' + r[0] + '</div><div class="v">' + esc(r[1]) + '</div></div><div class="r ' + r[3] + '" style="display:flex;align-items:center;gap:6px">' + r[2] + '</div></div>';
      }).join('') +
      '<div class="sh-label">外观</div><div class="seg"><button class="' + (S.theme === 'light' ? 'on' : '') + '" data-act="theme" data-t="light">浅色</button><button class="' + (S.theme === 'dark' ? 'on' : '') + '" data-act="theme" data-t="dark">夜间</button></div>' +
      demo + '</div><div class="sh-foot"><button class="btn" style="width:100%;height:46px" data-act="demo-pair">' + ic('qr') + '扫码重新配对</button></div>';
  }

  function sheetRunning() {
    var list = runningThreads().concat(reviewThreads());
    return sheetHead('运行中 · 待复核', '点一条直接进线程') + '<div class="sh-body">' + list.map(function (t) {
      return '<button class="trow" data-act="thread" data-tid="' + t.id + '">' + threadDot(t) + '<span class="trow-t">' + esc(t.title) + '</span><span class="chev">' + ic('chevR') + '</span><span class="trow-m">' + threadStatus(t) + ' · ' + esc(t.projectId ? P(t.projectId).name : '主对话') + (t.workerBadge ? ' · ' + esc(t.workerBadge) : '') + '</span></button>';
    }).join('') + '</div>';
  }

  function sheetArtifacts(tid) {
    var t = TH(tid);
    return sheetHead('产物 · ' + t.artifacts.length, tid === 'main' ? '主对话产出 · HTML 在隔离 WebView 打开' : esc(t.title)) + '<div class="sh-body">' + t.artifacts.map(function (a) {
      var ico = a.kind === 'html' ? 'HTML' : (a.kind === 'doc' ? 'MD' : (a.kind === 'docx' ? 'DOCX' : (a.kind === 'screenshots' ? 'IMG' : '早报')));
      return '<button class="anchor" data-act="art" data-tid="' + tid + '" data-aid="' + a.id + '"><span class="anchor-ico">' + ico + '</span><span class="anchor-txt"><div class="anchor-name ' + (a.kind === 'briefing' ? '' : 'mono') + '">' + esc(a.name) + '</div><div class="anchor-meta">' + esc(a.updatedAt + ' · ' + (a.summary || a.title)) + '</div></span><span class="chev">' + ic('chevR') + '</span></button>';
    }).join('') + '</div>';
  }

  function sheetGroup(pid) {
    var p = P(pid);
    return sheetHead('移到分组', esc(p.name)) + '<div class="sh-body">' + W.groups.map(function (g) {
      return '<button class="dest" data-act="set-group" data-pid="' + pid + '" data-g="' + g.id + '"><div><div class="k">' + esc(g.name) + '</div><div class="v">' + W.projects.filter(function (x) { return x.groupId === g.id; }).length + ' 个项目</div></div><span class="radio ' + (p.groupId === g.id ? 'on' : '') + '"></span></button>';
    }).join('') + '</div>';
  }

  function sheetModel() {
    return sheetHead('主对话模型', '只影响新的一轮；线程模型在线程里单独设') + '<div class="sh-body">' + D.MODEL_PRESETS.map(function (g) {
      return '<div class="sh-label">' + esc(g.group) + '</div>' + g.items.map(function (m) {
        return '<button class="dest" data-act="set-model" data-id="' + m.id + '"><div><div class="k">' + esc(m.label) + '</div><div class="v">' + esc(m.id) + '</div></div><span class="radio ' + (S.model === m.id ? 'on' : '') + '"></span></button>';
      }).join('');
    }).join('') + '</div>';
  }

  // 系统分享载荷（虚构）
  var SHARES = [
    { src: '微信', kind: '文章', icon: 'wechat', title: 'AGV 库位编码迁移：从四段式到三段式的 5 个坑', excerpt: '旧 WMS 的「区-排-层-位」四段编码迁到新调度端时，最容易出错的是层号与位号的合并规则——同一排不同层若按三段截断，会出现重码……', url: 'https://example.org/agv-slot-coding', suggest: 'huanan-wms', digest: '这篇讲的正是华南 2 号库区卡住的问题：四段转三段时「层 + 位」合并会重码，作者建议加一位校验段。和宋明确认映射时可以直接引用第 3 节。' },
    { src: '飞书', kind: '截图', icon: 'image', title: '华东现场交付群 · 17:40 截图', excerpt: '许航：回退脚本已就位，22:00 前完成，完成后回传 30 分钟心跳曲线。', shot: true, suggest: 'huadong-delivery', digest: '截图里许航已确认 22:00 前完成回退并回传心跳曲线，和回执卡片里的口径一致，卡片可以直接发。' },
    { src: '浏览器', kind: '链接', icon: 'globe', title: '端到端加密协同工具的离线设计笔记', excerpt: '离线优先不是缓存策略，而是数据归属的立场：设备先写本地，再与中继对账；冲突以内容哈希为准……', url: 'https://example.org/offline-e2e-notes', suggest: 'writing-quiet', digest: '和你第 3 章「看不见的哈希锁」的论点很贴，尤其「冲突以内容哈希为准」一段，可以作为引文候选。' }
  ];
  function shotSvg() {
    return '<svg viewBox="0 0 320 150" width="100%" style="display:block;background:#F5F5F5" font-family="-apple-system,PingFang SC,sans-serif">' +
      '<rect width="320" height="26" fill="#FFFFFF"/><text x="12" y="17" font-size="10.5" font-weight="600" fill="#171717">华东现场交付群（12）</text>' +
      '<circle cx="22" cy="48" r="10" fill="#D9D9D9"/><rect x="38" y="36" width="210" height="26" rx="8" fill="#FFFFFF"/><text x="46" y="53" font-size="10" fill="#333">回退脚本已就位，22:00 前完成</text>' +
      '<circle cx="22" cy="86" r="10" fill="#D9D9D9"/><rect x="38" y="74" width="236" height="26" rx="8" fill="#FFFFFF"/><text x="46" y="91" font-size="10" fill="#333">完成后回传 30 分钟心跳曲线</text>' +
      '<rect x="120" y="112" width="188" height="26" rx="8" fill="#E8E8E8"/><text x="130" y="129" font-size="10" fill="#333">收到，卡片稍后由 UnTread 发</text></svg>';
  }
  function sheetShare() {
    var sh = S.share; var x = SHARES[sh.idx];
    var dest = sh.dest;
    var grid = dest === 'project' ? '<div class="pgrid">' + W.projects.map(function (p) {
      return '<button class="' + (sh.pid === p.id ? 'on' : '') + (x.suggest === p.id ? ' sug' : '') + '" data-act="share-proj" data-pid="' + p.id + '"><span class="dot sm ' + (healthTone(p.health) || 'hollow') + '"></span><span>' + esc(p.name) + '</span></button>';
    }).join('') + '</div>' : '';
    var sug = x.suggest ? P(x.suggest) : null;
    return '<div class="grab" data-grab><i></i></div><div class="sh-head"><div class="share-src"><span class="src-ico">' + ic(x.icon) + '</span><div><div class="sh-title" style="font-size:17px">分享到 UnTread</div><div class="sh-sub">ACTION_SEND · 来自' + esc(x.src) + ' · ' + esc(x.kind) + '</div></div></div>' +
      '<button class="icon-btn sh-close" data-act="close-sheet" aria-label="关闭">' + ic('x') + '</button></div>' +
      '<div class="sh-body" data-sk="share"><div class="share-prev"><div class="sp-t">' + esc(x.title) + '</div>' + (x.shot ? '<div class="sp-img">' + shotSvg() + '</div>' : '') +
      '<div class="sp-x">' + esc(x.excerpt) + '</div>' + (x.url ? '<div class="sp-u">' + esc(x.url) + '</div>' : '') + '</div>' +
      '<div class="sh-label">交给谁</div>' +
      '<button class="dest" data-act="share-dest" data-d="main"><div><div class="k">丢给主对话</div><div class="v">主 agent 读完在主对话回你，同步飞书私聊</div></div><span class="radio ' + (dest === 'main' ? 'on' : '') + '"></span></button>' +
      '<button class="dest" data-act="share-dest" data-d="project"><div><div class="k">归入项目</div><div class="v">' + (sug ? '建议：' + esc(sug.name) + ' · 进时间线，巡检一并读' : '进项目时间线，巡检一并读') + '</div></div><span class="radio ' + (dest === 'project' ? 'on' : '') + '"></span></button>' +
      grid + '</div>' +
      '<div class="sh-foot"><input class="note-in" id="share-note" data-bind="sharenote" placeholder="补一句（可选）：比如和宋明确认映射时用得上" value="' + esc(sh.note || '') + '" style="margin:0 0 10px">' +
      '<button class="btn pri lg" data-act="share-go">' + ic('share') + '派发给 UnTread</button></div>';
  }

  function qrSvg(lit) {
    var n = 25, cells = '', seed = 7;
    function rnd() { seed = (seed * 9301 + 49297) % 233280; return seed / 233280; }
    function finder(x, y) { return '<rect x="' + x + '" y="' + y + '" width="7" height="7" fill="none" stroke="#EDEDED" stroke-width="1"/><rect x="' + (x + 2) + '" y="' + (y + 2) + '" width="3" height="3" fill="#EDEDED"/>'; }
    for (var y = 0; y < n; y++) for (var x = 0; x < n; x++) {
      var inF = (x < 8 && y < 8) || (x > n - 9 && y < 8) || (x < 8 && y > n - 9);
      if (!inF && rnd() > 0.52) cells += '<rect x="' + x + '" y="' + y + '" width="1" height="1"/>';
    }
    return '<svg class="cam-qr ' + (lit ? 'lit' : '') + '" viewBox="-0.5 -0.5 26 26" fill="#EDEDED" shape-rendering="crispEdges">' + finder(0, 0) + finder(n - 7, 0) + finder(0, n - 7) + cells + '</svg>';
  }
  var PAIR_STEPS = [
    ['读取配对邀请', 'ut-pair://hub-94a7-c2e1 · 一次性 · 5 分钟内有效'],
    ['Noise NK 公钥指纹校验', '指纹 7f3a·c901·4be2·d85e · 与桌面端显示一致'],
    ['Android Keystore 写入设备私钥', 'StrongBox · 不可导出 · 仅上送设备公钥'],
    ['ut-relay 通道就绪（FlClash 兼容）', '握手 41 ms · FlClash 规则模式下中继走 443'],
    ['配对完成', 'Pixel-Work · Android · epoch ' + (W.seat.epoch + 1)]
  ];
  function sheetPair() {
    var pr = S.pair; var step = pr.step;
    var steps = PAIR_STEPS.map(function (s, i) {
      var cls = i < step ? 'done' : (i === step && pr.running ? 'on' : '');
      return '<div class="step ' + cls + '"><span class="step-i">' + (i < step ? ic('check') : '') + '</span><span class="step-t">' + esc(s[0]) + '</span><span class="step-d">' + esc(s[1]) + '</span></div>';
    }).join('');
    var done = step >= PAIR_STEPS.length;
    return sheetHead('扫码配对', '对准桌面端「设置 → 设备 → 添加手机」里的 ut-pair:// 二维码') +
      '<div class="sh-body"><div class="cam"><div class="cam-vf"><i></i><i></i><i></i><i></i>' + qrSvg(pr.running || done) + (pr.running ? '' : (done ? '' : '<div class="cam-line"></div>')) + '</div>' +
      '<div class="cam-cap">' + (done ? '已配对 · 可以关掉相机了' : (pr.running ? '已识别 ut-pair:// · 正在握手' : '相机取景中 · 光线充足')) + '</div></div>' +
      '<div class="steps">' + steps + '</div></div>' +
      '<div class="sh-foot">' + (done ? '<button class="btn pri lg" data-act="close-sheet">' + ic('check') + '完成</button>' :
        '<button class="btn ' + (pr.running ? '' : 'pri') + ' lg" data-act="pair-start" ' + (pr.running ? 'disabled' : '') + '>' + ic('qr') + (pr.running ? '配对中…' : '模拟扫描桌面端 ut-pair:// 二维码') + '</button>') + '</div>';
  }

  function renderSheetHtml(sh) {
    switch (sh.k) {
      case 'outbox': return { cls: 'tall', html: sheetOutbox(sh.id) };
      case 'person': return { cls: '', html: sheetPerson(sh.id) };
      case 'event': return { cls: '', html: sheetEvent(sh.pid, sh.id) };
      case 'rule': return { cls: '', html: sheetRule(sh.id) };
      case 'seat': return { cls: '', html: sheetSeat() };
      case 'running': return { cls: '', html: sheetRunning() };
      case 'artifacts': return { cls: '', html: sheetArtifacts(sh.id) };
      case 'group': return { cls: '', html: sheetGroup(sh.id) };
      case 'model': return { cls: '', html: sheetModel() };
      case 'share': return { cls: 'tall', html: sheetShare() };
      case 'pair': return { cls: 'tall', html: sheetPair() };
    }
    return { cls: '', html: '' };
  }

  // ------------------------------------------------------------------ 渲染内核：字符串对比 + 滚动/焦点保留
  function saveUI(el) {
    var sc = {};
    el.querySelectorAll('[data-sk]').forEach(function (n) { sc[n.getAttribute('data-sk')] = n.scrollTop; });
    var a = document.activeElement, f = null;
    if (a && el.contains(a) && a.id) { f = { id: a.id }; try { f.s = a.selectionStart; f.e = a.selectionEnd; } catch (e) { /* 非文本框 */ } }
    return { sc: sc, f: f };
  }
  function restoreUI(el, k) {
    el.querySelectorAll('[data-sk]').forEach(function (n) {
      var key = n.getAttribute('data-sk');
      if (S.stick[key]) { n.scrollTop = n.scrollHeight; delete S.stick[key]; }
      else if (k.sc[key] != null) n.scrollTop = k.sc[key];
    });
    if (k.f) {
      var n = document.getElementById(k.f.id);
      if (n) { n.focus({ preventScroll: true }); try { if (k.f.s != null) n.setSelectionRange(k.f.s, k.f.e); } catch (e) { /* 忽略 */ } }
    }
  }
  function patch(el, html) {
    if (el.__h === html) {
      // 内容没变也要处理"滚到底"请求
      el.querySelectorAll('[data-sk]').forEach(function (n) { var key = n.getAttribute('data-sk'); if (S.stick[key]) { n.scrollTop = n.scrollHeight; delete S.stick[key]; } });
      return;
    }
    var keep = saveUI(el);
    el.innerHTML = html;
    el.__h = html;
    restoreUI(el, keep);
    el.querySelectorAll('textarea[data-bind]').forEach(autoGrow);
  }
  function autoGrow(t) {
    if (t.classList.contains('ob-text')) { t.style.height = 'auto'; t.style.height = Math.max(150, t.scrollHeight + 2) + 'px'; return; }
    t.style.height = 'auto';
    t.style.height = Math.min(120, Math.max(t.closest('.ai') ? 34 : 38, t.scrollHeight)) + 'px';
  }

  function renderTabs() {
    var view = $('#tab-view');
    if (!view.children.length) {
      view.innerHTML = '<section class="scr" data-tabv="today"></section><section class="scr" data-tabv="main"></section><section class="scr" data-tabv="projects"></section>';
    }
    ['today', 'main', 'projects'].forEach(function (k) {
      var el = view.querySelector('[data-tabv="' + k + '"]');
      el.hidden = S.tab !== k;
      if (S.tab !== k && el.__h) return; // 隐藏的 tab 不必重绘
      patch(el, k === 'today' ? viewToday() : (k === 'main' ? viewMain() : viewProjects()));
    });
  }
  function renderTabbar() {
    var n = pendingItems().length;
    var run = runningThreads().length;
    var html = [['today', '今日', 'today'], ['main', '主对话', 'chat'], ['projects', '项目', 'proj']].map(function (t) {
      var on = S.tab === t[0];
      var extra = t[0] === 'today' && n ? '<span class="badge ' + (S.bumpBadge ? 'bump' : '') + '">' + n + '</span>' : (t[0] === 'projects' && run ? '<span class="hint-dot"></span>' : '');
      return '<button class="tab ' + (on ? 'on' : '') + '" data-act="tab" data-tab="' + t[0] + '" aria-label="' + t[1] + '"><span class="tab-ico">' + ic(on ? t[2] + 'On' : t[2]) + extra + '</span><span class="tab-lbl">' + t[1] + '</span></button>';
    }).join('');
    patch($('#tabbar'), html);
    S.bumpBadge = false;
  }
  function renderPages() {
    var layer = $('#page-layer');
    var kids = Array.prototype.filter.call(layer.children, function (c) { return !c.classList.contains('leave'); });
    while (kids.length > S.stack.length) kids.pop().remove();
    S.stack.forEach(function (pg, i) {
      var el = kids[i];
      var sig = pageSig(pg);
      if (!el || el.getAttribute('data-sig') !== sig) {
        var nel = document.createElement('div');
        nel.className = 'page' + (pg.k === 'search' ? ' fade' : '');
        nel.setAttribute('data-sig', sig);
        if (S.animPage === i) {
          nel.classList.add('enter');
          nel.addEventListener('animationend', function () { nel.classList.remove('enter'); }, { once: true });
        }
        if (el) el.replaceWith(nel); else layer.appendChild(nel);
        el = nel;
      }
      patch(el, renderPage(pg));
    });
    S.animPage = -1;
  }
  function renderSheet() {
    var layer = $('#sheet-layer');
    var wrap = layer.querySelector('.sh-wrap:not(.leaving)');
    if (!S.sheet) { if (wrap) wrap.remove(); return; }
    var sig = S.sheet.k + ':' + (S.sheet.id || '');
    var r = renderSheetHtml(S.sheet);
    if (!wrap || wrap.getAttribute('data-sig') !== sig) {
      var fresh = !wrap;
      if (wrap) wrap.remove();
      wrap = document.createElement('div');
      wrap.className = 'sh-wrap';
      wrap.setAttribute('data-sig', sig);
      wrap.innerHTML = '<div class="scrim ' + (fresh ? 'enter' : '') + '" data-act="close-sheet"></div><div class="sheet enter"></div>';
      layer.appendChild(wrap);
      var shEl = wrap.querySelector('.sheet');
      shEl.addEventListener('animationend', function () { shEl.classList.remove('enter'); }, { once: true });
    }
    var sh = wrap.querySelector('.sheet');
    sh.classList.toggle('tall', r.cls === 'tall');
    patch(sh, r.html);
    S.bumpV = null;
  }
  function renderNotif() {
    var layer = $('#notif-layer');
    if (!S.notif) { layer.innerHTML = ''; return; }
    var n = S.notif;
    layer.innerHTML = '<button class="notif" data-act="notif-open"><span class="notif-ico">' + ic('bell') + '</span><span class="notif-app">飞书 · UnTread 机器人<span>现在</span></span><span class="notif-t">' + esc(n.title) + '</span><span class="notif-b">' + esc(n.body) + '<div class="notif-link">' + esc(n.link) + '</div></span></button>';
  }
  function renderDemoBar() {
    var html = '<div class="demo-head">演示控制 · 不属于手机界面</div>' +
      demoBtn('theme', S.theme === 'dark' ? 'sun' : 'moon', '浅色 / 夜间', '当前' + (S.theme === 'dark' ? '夜间' : '浅色') + ' · T') +
      demoBtn('demo-share', 'share', '系统分享 ACTION_SEND', '微信 / 飞书 / 浏览器 · S') +
      demoBtn('demo-deeplink', 'link', '飞书卡片深链', 'untread://item/… · L') +
      demoBtn('demo-pair', 'qr', '扫码配对', 'Noise NK → Keystore · P') +
      demoBtn('bare', 'frame', '全屏裸屏', (S.bare ? '已隐藏外框' : '隐藏外框 1:1') + ' · F', S.bare) +
      '<div class="demo-sep"></div>' + demoBtn('demo-reset', 'reset', '重置演示', '恢复初始数据 · R');
    patch($('#demo-bar'), html);
  }
  function demoBtn(act, icon, t, s, on) {
    return '<button class="demo-btn ' + (on ? 'on' : '') + '" data-act="' + act + '">' + ic(icon) + '<b>' + t + '</b><span>' + s + '</span></button>';
  }
  function syncTopbars() {
    document.querySelectorAll('.scr').forEach(function (scr) {
      var tb = scr.querySelector(':scope > .tb'); var sc = scr.querySelector(':scope > .scroll');
      if (!tb || !sc) return;
      tb.classList.toggle('scrolled', sc.scrollTop > (tb.classList.contains('tb-fade') ? 64 : 2));
    });
  }
  function render() {
    document.documentElement.setAttribute('data-theme', S.theme);
    renderTabs();
    renderTabbar();
    renderPages();
    renderSheet();
    renderNotif();
    renderDemoBar();
    syncTopbars();
    if (S.revealRev) {
      var body = $('.sheet .sh-body'), rv = $('.sheet .rev');
      if (body && rv) body.scrollTop += rv.getBoundingClientRect().top - body.getBoundingClientRect().top - 40;
      S.revealRev = null;
    }
    $('#statusbar .sb-time').textContent = clock();
  }

  // ------------------------------------------------------------------ 导航
  function push(pg) {
    S.stack.push(pg);
    S.animPage = S.stack.length - 1;
    render();
  }
  function pop() {
    if (!S.stack.length) return;
    var layer = $('#page-layer');
    var kids = Array.prototype.filter.call(layer.children, function (c) { return !c.classList.contains('leave'); });
    var el = kids[kids.length - 1];
    S.stack.pop();
    if (el) {
      el.classList.remove('enter');
      el.classList.add('leave');
      setTimeout(function () { el.remove(); }, 230);
    }
    render();
  }
  function openSheet(sh) { S.sheet = sh; render(); }
  function closeSheet(dragged) {
    if (!S.sheet) return;
    var wrap = $('#sheet-layer .sh-wrap:not(.leaving)');
    S.sheet = null;
    S.sheetNotice = null;
    S.sending = null;
    if (wrap) {
      wrap.classList.add('leaving');
      var sc = wrap.querySelector('.scrim'), sh = wrap.querySelector('.sheet');
      sc.classList.remove('enter'); sc.classList.add('leave');
      sh.classList.remove('enter');
      // 拖拽关闭：从手指松开的位置继续滑走，不回跳
      if (dragged === true) sh.style.transform = 'translateY(100%)';
      else { sh.style.transform = ''; sh.classList.add('leave'); }
      setTimeout(function () { wrap.remove(); }, 230);
    }
    render();
  }
  function goTab(t) { S.tab = t; S.stack = []; $('#page-layer').innerHTML = ''; render(); }
  function goProject(pid) {
    if (S.sheet) closeSheet();
    var top = S.stack[S.stack.length - 1];
    if (top && top.k === 'dossier' && top.pid === pid) return;
    push({ k: 'dossier', pid: pid });
  }

  // ------------------------------------------------------------------ Toast（单槽）
  function toast(text, tone, action) {
    if (S.sheet) {
      S.sheetNotice = { text: text, tone: tone || '' };
      render();
      clearTimeout(S.sheetNoticeT);
      S.sheetNoticeT = setTimeout(function () { S.sheetNotice = null; render(); }, action ? 3800 : 2600);
      return;
    }
    var slot = $('#toast-slot');
    var id = ++S.toastSeq;
    S.toastFn = action ? action.fn : null;
    var dot = tone === 'red' ? 'red' : (tone === 'amber' ? 'amber' : (tone === 'green' ? 'green' : ''));
    slot.innerHTML = '<div class="toast">' + (dot ? '<span class="dot sm ' + dot + '"></span>' : '') + '<span class="t-txt">' + esc(text) + '</span>' + (action ? '<button data-act="toast-act">' + esc(action.label) + '</button>' : '') + '</div>';
    clearTimeout(S.toastT);
    S.toastT = setTimeout(function () {
      var t = slot.firstElementChild; if (!t) return;
      t.classList.add('leave');
      setTimeout(function () { if (S.toastSeq === id) slot.innerHTML = ''; }, 200);
    }, action ? 3800 : 2600);
  }

  // ------------------------------------------------------------------ 业务动作
  function markItems(pred, label, tone) {
    W.todayItems.forEach(function (it) { if (it.status === 'pending' && pred(it)) { it.status = 'done'; it.doneLabel = label; it.doneTone = tone || 'green'; } });
  }
  function ensureRemind(who, pid, eid) {
    var pe = PE(who);
    var ev = eid ? findEvent(pid, eid) : null;
    var id = 'ob-remind-' + who + (eid ? '-' + eid : '');
    var ob = OB(id);
    if (!ob) {
      var body = ev
        ? pe.name + '，' + (ev.short || '现场卡点') + '这件事' + (ev.response ? '无人响应已 ' + ev.response.label.replace('无人响应 · ', '') : '还没人接') + '，麻烦你今晚盯进：先跟' + (PE(ev.assignee) ? PE(ev.assignee).name : '现场') + '确认回退 v2.4.1 的执行窗口，22:00 前给我回个进度。'
        : pe.name + '，' + ((pe.commitments || []).find(function (c) { return c.status !== 'done'; }) || { text: '手上这件事' }).text + '，麻烦盯一下，今天给我回个进度。';
      ob = {
        id: id, projectId: pid || pe.projects[0], laneId: null, identity: 'owner', channel: '飞书私聊 · ' + pe.name, target: pe.name + '（' + pe.role + '）',
        title: '提醒' + pe.name + '盯进' + (ev ? '：' + (ev.short || '现场卡点') : ''), format: 'text', versions: [], version: 1, status: 'queued_unsent', preflight: null,
        cites: ev ? [ev.source + ' ' + ev.time, '一键「提醒' + pe.name + '盯进」生成'] : ['人物拓扑 · ' + pe.name], createdAt: clock(), body: body, originalBody: body, revisions: []
      };
      initOutboxState(ob);
      W.outbox.push(ob);
      var item = { id: 'ti-' + id, kind: 'outbox', outboxId: id, projectId: ob.projectId, tag: '待批外发 · 以我名义 · 飞书私聊', tone: 'amber', title: ob.title, mTitle: ob.title, mMeta: ((P(ob.projectId) || {}).name || '') + ' · 由一键提醒生成 · ' + clock(), status: 'pending' };
      var idx = W.todayItems.findIndex(function (i) { return i.eventId === eid; });
      W.todayItems.splice(idx >= 0 ? idx + 1 : 0, 0, item);
      S.bumpBadge = true;
    }
    return ob;
  }
  function ensureDecision(pid, eid) {
    var e = findEvent(pid, eid);
    if (!e || !e.draftPreset) return null;
    var found = W.outbox.find(function (o) { return o.projectId === pid && o.originalBody === e.draftPreset.body; });
    if (found) return found;
    var dp = e.draftPreset, id = 'ob-ev-' + eid;
    var ob = { id: id, projectId: pid, identity: dp.identity, channel: dp.channel, target: dp.target, title: dp.title, format: 'text', version: 1, status: 'queued_unsent', cites: [e.source + ' ' + e.time], createdAt: clock(), body: dp.body, originalBody: dp.body, revisions: [] };
    W.outbox.push(ob);
    return ob;
  }
  function addProjectEvent(pid, title, summary, source, cat) {
    var p = P(pid); if (!p) return;
    p.events.unshift({ id: 'ev-m-' + (++S.seq), date: '12-10', dayLabel: '今天', time: clock(), category: cat || 'dynamic', title: title, summary: summary || '', source: source || 'UnTread 手机端', hasChat: false });
  }

  function doSend(id) {
    var ob = OB(id); if (!ob || S.sending) return;
    if (S.demoFault === 'offline') { ob.delivery_state = 'QueuedUnsent'; toast('手机离线 · 已排队，TTL 14 分钟 · 未发出', 'amber'); render(); return; }
    if (S.demoFault === 'unknown' || ob.delivery_state === 'Unknown') { ob.delivery_state = 'Unknown'; render(); return; }
    if (S.demoFault === 'conflict' || ob.delivery_state === 'Conflict') { ob.delivery_state = 'Conflict'; render(); return; }
    if (ob.dirty || ob.version !== ob.base_version) {
      saveOutboxVersion(ob, '发送前保存编辑');
      render();
      toast('已保存为 v' + ob.version + ' · 重新预检', 'amber');
    }
    ob.delivery_state = 'Preflight';
    S.sending = { id: id, stage: 'hash' }; S.blocked[id] = null; render();
    setTimeout(function () {
      if (!S.sheet || S.sheet.id !== id) { S.sending = null; return; }
      ob.delivery_state = 'Preflight'; S.sending.stage = 'pf'; render();
      setTimeout(function () {
        if (!S.sheet || S.sheet.id !== id) { S.sending = null; return; }
        var r = runPreflight(ob);
        S.pf[id] = r;
        if (!r.ok) {
          var bad = r.checks.find(function (c) { return !c.ok; });
          S.blocked[id] = '没有发出。' + bad.t + '——改掉后再发；哈希会随改动重算。';
          ob.delivery_state = 'QueuedUnsent'; S.sending = null; render();
          var b = $('.sheet .sh-body'); if (b) b.scrollTop = b.scrollHeight;
          toast('已阻断 · 预检未通过', 'red');
          return;
        }
        ob.delivery_state = 'Sending'; S.sending.stage = 'ok'; render();
        setTimeout(function () {
          ob.status = 'sent'; ob.delivery_state = 'Sent'; ob.sentAt = clock(); ob.sentHash = r.hash; ob.base_hash = r.hash; ob.base_version = ob.version;
          markItems(function (it) { return it.outboxId === id; }, '已发出 · ' + ob.sentAt);
          markItems(function (it) {
            if (it.kind !== 'event') return false;
            var e = findEvent(it.projectId, it.eventId);
            return !!(e && e.draftPreset && e.draftPreset.body === ob.originalBody);
          }, '已拍板 · ' + ob.sentAt);
          addProjectEvent(ob.projectId, (ob.identity === 'bot' ? '机器人' : '以我名义') + '发出：' + ob.title, ob.channel, '发件箱 · sha256 ' + r.hash.slice(0, 12), 'progress');
          S.sending = null;
          closeSheet();
          toast((ob.identity === 'bot' ? '已以机器人名义发出' : '已以我名义发出') + ' · sha256 ' + r.hash.slice(0, 8), 'green');
        }, 520);
      }, 420);
    }, 380);
  }

  function mainReply(text) {
    var r;
    if (/华南|催办|宋明|映射/.test(text)) {
      var ob = OB('ob-hn-card');
      if (ob && ob.status === 'sent') {
        r = { text: '催办宋明的卡片 ' + ob.sentAt + ' 已经发出，没法再改；要补一句的话我起草一条跟进：', obAnchors: ['ob-hn-card'] };
      } else {
        var mode = modeFromText(text), v0 = ob.version;
        reviseOutbox('ob-hn-card', mode, '主对话：' + text, true);
        r = { text: '好，催办宋明的卡片已按「' + MODE_LABEL[mode] + '」改稿（draft 角色 v' + v0 + ' → v' + ob.version + '，哈希已重算）。发之前在发件箱里过一眼：', obAnchors: ['ob-hn-card'] };
      }
    } else if (/星海|陈默|排他|备忘录/.test(text)) {
      r = { text: '星海那封底线回复还在发件箱，口径按 12-08 拍板：**6 个月排他上限、违约对等封顶、不先签后补**。要换语气直接在抽屉里让 AI 改稿：', obAnchors: ['ob-xinghai-1'] };
    } else if (/B2|华东|回退|许航|拷机/.test(text)) {
      r = { text: 'B2 回退预案线程还在跑（3/5 步）。回执卡片已备好，发出后许航 22:00 前回传心跳曲线：', obAnchors: ['ob-hd-card'], evAnchor: { pid: 'huadong-delivery', eid: 'ev-hd-1210-1', label: '许航报障：B2 线断连 3 次', meta: '无人响应 3h · 指派 许航 · 盯办 周牧' } };
    } else if (/卦|井|需/.test(text)) {
      r = { text: '今天是 **水风井 变 水天需**：先固井壁再汲水。落到今天就是——三封外发都先写清底线和事实，不替对方把退路说满；写完停半拍再点发出。' };
    } else {
      r = { text: '收到：「' + clip(text, 40) + '」。涉及具体项目的我分到对应线程，有结果在这里回你，飞书私聊同步一份。今天 ' + pendingItems().length + ' 件待定夺不受影响。' };
    }
    r.kind = 'assistant'; r.author = D.getModelPreset(S.model).label; r.time = clock();
    return r;
  }

  function sendFrom(key) {
    var text = String(S.drafts[key] || '').trim();
    if (!text) return;
    S.drafts[key] = '';
    if (key === 'main' || key.indexOf('thread:') === 0) {
      var tid = key === 'main' ? 'main' : key.slice(7);
      var t = TH(tid);
      t.messages.push({ id: 'm-u-' + (++S.seq), kind: 'user', time: clock(), text: text });
      S.typing[tid] = true;
      S.stick[key === 'main' ? 'main' : 'th-' + tid] = true;
      render();
      setTimeout(function () {
        S.typing[tid] = false;
        if (tid === 'main') t.messages.push(mainReply(text));
        else t.messages.push({ kind: 'assistant', author: t.agent + (t.model ? ' · ' + modelShort(t.model) : ''), time: clock(), text: '收到。按「' + clip(text, 30) + '」继续，完成后在这里回告，并写进项目档案时间线。' });
        S.stick[key === 'main' ? 'main' : 'th-' + tid] = true;
        render();
      }, 950);
      return;
    }
    if (key.indexOf('dispatch:') === 0) {
      var pid = key.slice(9), p = P(pid);
      var nid = 't-new-' + (++S.seq);
      W.threads[nid] = {
        id: nid, projectId: pid, title: clip(text, 20), role: 'main', agent: 'agy', model: S.model, ctxPct: 3, status: 'running', branch: null,
        progress: { goal: text, done: '已带入项目档案与近 7 天事件', next: '运行中，完成后回告' }, artifacts: [], files: [],
        messages: [
          { id: 'm-' + nid + '-1', kind: 'user', time: clock(), text: text },
          { id: 'm-' + nid + '-2', kind: 'assistant', author: D.getModelPreset(S.model).label, time: clock(), text: '已在 Mac 主席位开线程，带上「' + p.name + '」档案、关键人和近 7 天事件。先读来源，**预计 3–5 分钟**给出第一版；完成后在这里回告，并推到「今日」。', tools: [{ id: 'tc-' + nid, name: 'untread.open_lane', summary: 'project=' + pid + ' · 带入档案上下文', badge: '120 ms', input: '{"project":"' + pid + '","seat":"mac-live","model":"' + S.model + '"}', output: 'lane ' + nid + ' running · snapshot refs/ut/snap/' + nid + '/e14/1' }] }
        ]
      };
      push({ k: 'thread', tid: nid });
      toast('已开线程 · ' + clip(text, 14), 'green');
      return;
    }
    if (key.indexOf('ai:') === 0) {
      var oid = key.slice(3);
      runAi(oid, modeFromText(text), text);
    }
  }
  function runAi(id, mode, instr) {
    if (S.aiBusy) return;
    S.aiBusy = id; render();
    setTimeout(function () {
      S.aiBusy = null;
      reviseOutbox(id, mode, instr);
      render();
    }, 760);
  }

  var VOICE_TEXT = {
    main: '华南催办卡片语气改委婉一点，发之前给我看一眼。',
    ai: '再短一点，结论放第一句。',
    dispatch: '整理 B2 回退后 30 分钟心跳曲线，做成一页对照，明早站会用。',
    thread: '先别合，等真机回归门禁跑完再说。'
  };
  function startVoice(key) {
    if (S.voice) {
      if (S.voice.k === key && S.voice.phase === 'rec') { clearTimeout(S.voice.timer); typeVoice(key); }
      return;
    }
    S.voice = { k: key, phase: 'rec' };
    render();
    S.voice.timer = setTimeout(function () { typeVoice(key); }, 1400);
  }
  function typeVoice(key) {
    var base = key.split(':')[0];
    var text = VOICE_TEXT[base] || VOICE_TEXT.main;
    S.voice = { k: key, phase: 'type' };
    S.drafts[key] = '';
    render();
    var i = 0;
    var timer = setInterval(function () {
      i += 2;
      S.drafts[key] = text.slice(0, i);
      var ta = document.getElementById('in-' + key);
      if (ta) {
        ta.value = S.drafts[key]; autoGrow(ta);
        var sb = ta.closest('.cbox').querySelector('.send-btn'); if (sb) sb.disabled = !ta.value.trim();
      }
      if (i >= text.length) {
        clearInterval(timer);
        S.drafts[key] = text;
        S.voice = null;
        render();
        var t2 = document.getElementById('in-' + key);
        if (t2) { t2.focus({ preventScroll: true }); t2.setSelectionRange(text.length, text.length); }
      }
    }, 34);
  }

  function shareGo() {
    var sh = S.share, x = SHARES[sh.idx];
    var note = String(sh.note || '').trim();
    closeSheet();
    if (sh.dest === 'main') {
      var t = TH('main');
      t.messages.push({ id: 'm-s-' + (++S.seq), kind: 'user', time: clock(), text: note, share: { src: x.src + ' · ' + x.kind, title: x.title } });
      S.typing.main = true;
      S.tab = 'main'; S.stack = []; $('#page-layer').innerHTML = '';
      S.stick.main = true;
      render();
      toast('已派发给主对话', 'green');
      setTimeout(function () {
        S.typing.main = false;
        var sug = x.suggest ? P(x.suggest) : null;
        t.messages.push({ kind: 'assistant', author: D.getModelPreset(S.model).label, time: clock(), text: '读完了。' + x.digest + (sug ? '\n\n先记在主对话；要归进「' + sug.name + '」时间线，说一声就行。' : '') });
        S.stick.main = true;
        render();
      }, 1100);
    } else {
      var p = P(sh.pid);
      addProjectEvent(p.id, '系统分享：' + x.title, (note ? note + ' · ' : '') + x.excerpt, '系统分享 · ' + x.src);
      render();
      toast('已归入「' + p.name + '」· 时间线 +1', 'green', { label: '查看', fn: function () { goTab('projects'); push({ k: 'dossier', pid: p.id }); } });
    }
  }

  function startPair() {
    S.pair.running = true; S.pair.step = 0; render();
    var tick = function () {
      if (!S.sheet || S.sheet.k !== 'pair') return;
      S.pair.step++;
      if (S.pair.step >= PAIR_STEPS.length) {
        S.pair.running = false;
        W.seat.epoch += 1;
        var dev = W.seat.devices.find(function (d) { return d.role === 'Android'; });
        if (dev) { dev.version = 'v0.30.0-dev+9f4c21a'; dev.lastSeen = '当前在线'; }
        render();
        toast('配对完成 · Pixel-Work 已加入 epoch ' + W.seat.epoch, 'green');
        return;
      }
      render();
      setTimeout(tick, 680);
    };
    setTimeout(tick, 680);
  }

  function deepLink(id) {
    S.notif = null; renderNotif();
    if (!OB(id)) { toast('事项已失效或无权查看', 'red'); return; }
    if (S.sheet) { var w = $('#sheet-layer .sh-wrap'); if (w) w.remove(); S.sheet = null; }
    S.tab = 'today'; S.stack = []; $('#page-layer').innerHTML = '';
    openSheet({ k: 'outbox', id: id });
    toast('untread://item/' + id + ' · 直达发件箱', 'amber');
  }

  // ------------------------------------------------------------------ 事件表
  var ACT = {
    'tab': function (d) {
      if (S.sheet) closeSheet();
      if (S.tab === d.tab && !S.stack.length) { var sc = $('[data-tabv="' + d.tab + '"] .scroll'); if (sc) sc.scrollTo({ top: 0, behavior: 'smooth' }); return; }
      goTab(d.tab);
    },
    'search': function () { S.searchQ = ''; push({ k: 'search' }); setTimeout(function () { var i = $('#search-q'); if (i) i.focus(); }, 60); },
    'search-fill': function (d) { S.searchQ = d.q; render(); },
    'seat': function () { openSheet({ k: 'seat' }); },
    'back': function () { pop(); },
    'close-sheet': function () { closeSheet(); },
    'ob': function (d) { openSheet({ k: 'outbox', id: d.id }); },
    'event': function (d) { openSheet({ k: 'event', pid: d.pid, id: d.eid }); },
    'person': function (d) { openSheet({ k: 'person', id: d.id }); },
    'rule': function (d) { openSheet({ k: 'rule', id: d.id }); },
    'remind': function (d) {
      var ob = ensureRemind(d.who, d.pid, d.eid);
      openSheet({ k: 'outbox', id: ob.id });
      toast('已生成私聊草稿 · 入待定夺', 'amber');
    },
    'decide': function (d) {
      var ob = ensureDecision(d.pid, d.eid);
      if (ob) openSheet({ k: 'outbox', id: ob.id });
    },
    'rule-yes': function (d) {
      markItems(function (it) { return it.id === d.item; }, '已收进长期规则 · user-rules.md');
      if (S.sheet) closeSheet(); else render();
      toast('已收进长期规则 · agy / claude 下一轮生效', 'green');
    },
    'rule-no': function (d) {
      markItems(function (it) { return it.id === d.item; }, '已忽略 · 不再提示同类候选', 'ink');
      if (S.sheet) closeSheet(); else render();
      toast('已忽略这条规则候选');
    },
    'done-fold': function () { S.doneOpen = !S.doneOpen; render(); },
    'brief': function () { S.briefOpen = !S.briefOpen; render(); },
    'brief-page': function () { push({ k: 'brief' }); },
    'brief-draft': function () { toast('已在主对话起草，稍后入待定夺', 'amber'); },
    'go-main': function () { if (S.sheet) closeSheet(); goTab('main'); S.stick.main = true; render(); },
    'today-filter': function (d) { S.todayFilter = d.f; render(); },
    'proj-filter': function (d) { S.projFilter = d.f; render(); },
    'project': function (d) {
      if (S.sheet) closeSheet();
      var top = S.stack[S.stack.length - 1];
      if (top && top.k === 'search') { S.stack.pop(); var l = $('#page-layer').lastElementChild; if (l) l.remove(); }
      goProject(d.pid);
    },
    'thread': function (d) {
      if (S.sheet) closeSheet();
      var top = S.stack[S.stack.length - 1];
      if (top && top.k === 'search') { S.stack.pop(); var l = $('#page-layer').lastElementChild; if (l) l.remove(); }
      if (S.tab !== 'projects' && !S.stack.length && TH(d.tid).projectId) { S.tab = 'projects'; }
      push({ k: 'thread', tid: d.tid });
    },
    'running': function () { openSheet({ k: 'running' }); },
    'patrol': function (d) {
      if (S.patrolBusy[d.pid]) return;
      S.patrolBusy[d.pid] = true; render();
      setTimeout(function () {
        S.patrolBusy[d.pid] = false;
        var p = P(d.pid); p.patrol.updatedAt = '刚刚';
        render();
        toast('巡检完成 · ' + p.name + ' · ' + (p.health === 'normal' ? '无新异动' : '卡点未变，判断已刷新'), p.health === 'normal' ? 'green' : 'amber');
      }, 1500);
    },
    'proj-action': function (d) {
      var p = P(d.pid), a = p.actions.find(function (x) { return x.id === d.aid; });
      if (/patrol/.test(a.cmd)) return ACT.patrol(d);
      toast('已在 ' + a.node + ' 执行 · ' + a.cmd, 'green');
    },
    'draft-sync': function (d) {
      var p = P(d.pid), id = 'ob-sync-' + d.pid;
      if (!OB(id)) {
        var body = '【' + p.name + ' · 今日同步】' + p.summaryLine + '。' + p.verdict.text.split('。')[0] + '。';
        W.outbox.push({ id: id, projectId: d.pid, identity: 'owner', channel: '飞书私聊 · 孙启', target: '孙启（交付总监）', title: p.name + ' · 今日同步', format: 'text', version: 1, status: 'queued_unsent', cites: ['项目档案 · 现状判断', '巡检 ' + p.patrol.updatedAt], createdAt: clock(), body: body, originalBody: body, revisions: [] });
        W.todayItems.unshift({ id: 'ti-' + id, kind: 'outbox', outboxId: id, projectId: d.pid, tag: '待批外发 · 以我名义 · 飞书私聊', tone: 'amber', title: p.name + ' · 今日同步', mTitle: p.name + ' · 今日同步', mMeta: '由项目档案一键起草 · ' + clock(), status: 'pending' });
        S.bumpBadge = true;
      }
      openSheet({ k: 'outbox', id: id });
    },
    'group': function (d) { openSheet({ k: 'group', id: d.pid }); },
    'set-group': function (d) { P(d.pid).groupId = d.g; closeSheet(); toast('已移到「' + GROUP_NAME[d.g] + '」'); },
    'tool': function (d) { S.tools[d.key] = !S.tools[d.key]; render(); },
    'diff': function (d) { push({ k: 'diff', tid: d.tid, fi: +d.fi || 0 }); },
    'diff-file': function (d) { var top = S.stack[S.stack.length - 1]; if (top && top.k === 'diff') { top.fi = +d.fi; render(); var sc = $('.page:last-child .scroll'); if (sc) sc.scrollTop = 0; } },
    'art': function (d) {
      if (S.sheet) closeSheet();
      var f = findArtifact(d.tid, d.aid); if (!f) return;
      if (f.a.kind === 'html') push({ k: 'html', tid: f.tid, aid: f.a.id });
      else if (f.a.kind === 'briefing') push({ k: 'brief' });
      else push({ k: 'doc', tid: f.tid, aid: f.a.id });
    },
    'artifacts': function (d) { openSheet({ k: 'artifacts', id: d.tid }); },
    'open-browser': function (d) {
      var f = findArtifact(d.tid, d.aid);
      try {
        var url = URL.createObjectURL(new Blob([f.a.html], { type: 'text/html' }));
        window.open(url, '_blank', 'noopener');
        setTimeout(function () { URL.revokeObjectURL(url); }, 60000);
      } catch (e) { /* 原型环境可能拦截弹窗 */ }
      toast('已交给系统浏览器打开 · ' + f.a.name);
    },
    'send': function (d) { sendFrom(d.k); },
    'voice': function (d) { startVoice(d.k); },
    'attach': function () { toast('附件 · 相册 / 文件 / 拍照（原型不取真实文件）'); },
    'model': function () { openSheet({ k: 'model' }); },
    'set-model': function (d) { S.model = d.id; closeSheet(); toast('主对话模型 · ' + D.getModelPreset(d.id).label); },
    'ob-edit': function (d) {
      var ob = OB(d.id); if (!ob || ob.status === 'sent') return;
      S.obEdit[d.id] = !S.obEdit[d.id];
      if (S.obEdit[d.id]) ob.edit_base = snapshot(ob);
      render();
    },
    'keyboard-toggle': function (d) { S.keyboard[d.id] = !S.keyboard[d.id]; render(); },
    'fault': function (d) {
      S.demoFault = d.f || 'normal';
      var ob = S.sheet && S.sheet.k === 'outbox' ? OB(S.sheet.id) : null;
      if (ob && S.demoFault === 'unknown') ob.delivery_state = 'Unknown';
      if (ob && S.demoFault === 'conflict') ob.delivery_state = 'Conflict';
      if (ob && S.demoFault === 'normal' && ob.delivery_state !== 'Sent') { ob.delivery_state = 'QueuedUnsent'; ob.conflict = null; }
      render();
    },
    'ob-queue': function (d) { var ob = OB(d.id); if (ob) { ob.delivery_state = 'QueuedUnsent'; toast('已排队 · TTL 14 分钟 · 未发出', 'amber'); render(); } },
    'ob-unknown-confirm': function (d) {
      var ob = OB(d.id); if (!ob || !window.confirm('请确认你已核实对方未收到。这次发送结果可能已经成功。继续重试吗？')) return;
      ob.delivery_state = 'QueuedUnsent'; S.demoFault = 'normal'; render(); toast('已确认未收到 · 可以重新预检', 'amber');
    },
    'ob-conflict-confirm': function (d) {
      var ob = OB(d.id); if (!ob || !window.confirm('确认采用远端最新版，并丢弃冲突标记吗？')) return;
      ob.version = (ob.conflict && ob.conflict.remoteVersion) || (ob.version + 1); ob.body = (ob.conflict && ob.conflict.remoteText) || ob.body; ob.draft_text = ob.body; ob.base_version = ob.version; ob.base_hash = obHash(ob); ob.dirty = false; ob.conflict = null; ob.delivery_state = 'QueuedUnsent'; S.demoFault = 'normal'; render(); toast('已确认远端最新版 · 请重新预检', 'amber');
    },
    'ob-view': function (d) {
      var ob = OB(d.id); if (ob.status === 'sent') return;
      if (d.v === 'text' && ob.format === 'card') { ob.format = 'text'; ob.body = D.cardToPlain(ob.card); }
      else if (d.v === 'card' && ob.format !== 'card') {
        if (!ob.card) ob.card = { tone: '', header: ob.title, tag: ob.identity === 'bot' ? '待处理' : '', fields: [], md: ob.body, note: 'UnTread 代发 · 回复本卡片即进入对应线程', actions: [{ label: '已知悉', primary: true }] };
        else ob.card.md = ob.card.md || ob.body;
        ob.format = 'card';
      }
      S.pf[d.id] = null; S.blocked[d.id] = null;
      render();
    },
    'ai-chip': function (d) { runAi(d.id, d.mode, ''); },
    'rev-toggle': function (d) { S.revOpen[d.key] = !S.revOpen[d.key]; render(); },
    'rev-undo': function (d) {
      var ob = OB(d.id); var r = ob.revisions.pop(); if (!r) return;
      ob.body = r.prev.body; ob.format = r.prev.format; ob.card = r.prev.card; ob.version = r.prevV;
      S.pf[d.id] = null; S.blocked[d.id] = null; S.bumpV = d.id;
      render();
      toast('已撤回到 v' + ob.version + ' · 哈希已重算');
    },
    'ob-preflight': function (d) {
      var ob = OB(d.id);
      if (ob.dirty || ob.version !== ob.base_version) { saveOutboxVersion(ob, '预检前保存编辑'); }
      if (ob.conflict || S.demoFault === 'conflict' || ob.delivery_state === 'Conflict') { toast('版本冲突 · 先确认远端最新版', 'red'); render(); return; }
      if (S.demoFault === 'offline') { ob.delivery_state = 'QueuedUnsent'; toast('手机离线 · 只能排队，未发出', 'amber'); render(); return; }
      ob.delivery_state = 'Preflight';
      var r = runPreflight(ob); S.pf[d.id] = r;
      S.blocked[d.id] = r.ok ? null : '预检未通过：' + r.checks.find(function (c) { return !c.ok; }).t;
      render();
      var b = $('.sheet .sh-body'); if (b) b.scrollTo({ top: b.scrollHeight, behavior: 'smooth' });
      toast(r.ok ? '预检通过 · 干跑投递 OK' : '预检未通过', r.ok ? 'green' : 'red');
    },
    'ob-send': function (d) { doSend(d.id); },
    'ob-return': function (d) {
      var ob = OB(d.id); ob.status = 'returned'; ob.delivery_state = 'Conflict';
      markItems(function (it) { return it.outboxId === d.id; }, '已退回 draft 角色重写', 'ink');
      closeSheet();
      toast('已退回 · draft 角色会按依据重写');
    },
    'draft-dm': function (d) {
      var pe = PE(d.id), id = 'ob-dm-' + d.id;
      if (!OB(id)) {
        var c = (pe.commitments || []).find(function (x) { return x.status !== 'done'; });
        var body = pe.name + '，' + (c ? '「' + c.text + '」这件' : '最近手上的事') + '方便的话今天给我回个进度。';
        W.outbox.push({ id: id, projectId: pe.projects[0], identity: 'owner', channel: '飞书私聊 · ' + pe.name, target: pe.name + '（' + pe.role + '）', title: '私聊' + pe.name, format: 'text', version: 1, status: 'queued_unsent', cites: c ? [c.source] : [], createdAt: clock(), body: body, originalBody: body, revisions: [] });
        W.todayItems.splice(1, 0, { id: 'ti-' + id, kind: 'outbox', outboxId: id, projectId: pe.projects[0], tag: '待批外发 · 以我名义 · 飞书私聊', tone: 'amber', title: '私聊' + pe.name, mTitle: '私聊' + pe.name, mMeta: '由人物拓扑起草 · ' + clock(), status: 'pending' });
        S.bumpBadge = true;
      }
      openSheet({ k: 'outbox', id: id });
    },
    'demo-share': function () {
      var idx = S.shareIdx % SHARES.length; S.shareIdx++;
      var x = SHARES[idx];
      S.share = { idx: idx, dest: x.suggest === 'writing-quiet' ? 'main' : 'project', pid: x.suggest || 'huanan-wms', note: '' };
      openSheet({ k: 'share', id: String(idx) });
    },
    'share-dest': function (d) { S.share.dest = d.d; render(); },
    'share-proj': function (d) { S.share.pid = d.pid; S.share.dest = 'project'; render(); },
    'share-go': function () { shareGo(); },
    'demo-deeplink': function () {
      if (S.sheet) closeSheet();
      S.notif = { id: 'ob-hd-card', title: '待你审批：B2 线回退进度回执', body: '华东现场交付群 · 点按直达发件箱', link: 'untread://item/ob-hd-card' };
      renderNotif();
      clearTimeout(S.notifT);
      S.notifT = setTimeout(function () { if (S.notif) ACT['notif-open'](); }, 2200);
    },
    'notif-open': function () {
      clearTimeout(S.notifT);
      var n = S.notif; if (!n) return;
      var el = $('#notif-layer .notif');
      if (el) el.classList.add('leave');
      setTimeout(function () { deepLink(n.id); }, 160);
    },
    'demo-pair': function () { S.pair = { step: 0, running: false }; if (S.sheet) { var w = $('#sheet-layer .sh-wrap'); if (w) w.remove(); S.sheet = null; } openSheet({ k: 'pair' }); },
    'pair-start': function () { startPair(); },
    'theme': function (d) { S.theme = d.t || (S.theme === 'dark' ? 'light' : 'dark'); render(); },
    'bare': function () { S.bare = !S.bare; fit(); render(); },
    'demo-reset': function () { location.hash = ''; location.reload(); },
    'toast-act': function () { var fn = S.toastFn; $('#toast-slot').innerHTML = ''; if (fn) fn(); }
  };

  // ------------------------------------------------------------------ 事件绑定
  document.addEventListener('click', function (e) {
    var el = e.target.closest('[data-act]');
    if (!el || el.disabled) return;
    var fn = ACT[el.getAttribute('data-act')];
    if (!fn) return;
    e.preventDefault();
    var d = {};
    Array.prototype.forEach.call(el.attributes, function (a) { if (a.name.indexOf('data-') === 0) d[a.name.slice(5)] = a.value; });
    fn(d, el, e);
  });
  document.addEventListener('input', function (e) {
    var t = e.target, b = t.getAttribute && t.getAttribute('data-bind');
    if (!b) return;
    if (b === 'draft') {
      S.drafts[t.getAttribute('data-k')] = t.value; autoGrow(t);
      var sb = t.closest('.cbox') && t.closest('.cbox').querySelector('.send-btn'); if (sb) sb.disabled = !t.value.trim();
    } else if (b === 'projq') { S.projQuery = t.value; render(); }
    else if (b === 'search') { S.searchQ = t.value; render(); }
    else if (b === 'sharenote') { S.share.note = t.value; }
    else if (b === 'obbody') {
      var ob = OB(t.getAttribute('data-id'));
      if (!ob.edit_base) ob.edit_base = snapshot(ob);
      ob.body = t.value; ob.draft_text = t.value; ob.dirty = t.value !== payloadText(ob.edit_base); ob.delivery_state = 'QueuedUnsent'; S.pf[ob.id] = null; S.blocked[ob.id] = null;
      autoGrow(t);
      var hEl = document.getElementById('ob-hash-' + ob.id); if (hEl) hEl.textContent = obHash(ob).slice(0, 12) + '…';
      var pEl = document.getElementById('ob-pfs-' + ob.id); if (pEl) pEl.innerHTML = '<span class="pfs">已改 · 待预检</span>';
      var al = $('.sheet .ob-alert'); if (al) al.remove();
      var pf = $('.sheet .pf'); if (pf) pf.remove();
    }
  });
  document.addEventListener('keydown', function (e) {
    var t = e.target;
    if (t && t.getAttribute && t.getAttribute('data-bind') === 'draft' && e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
      e.preventDefault(); sendFrom(t.getAttribute('data-k')); return;
    }
    if (e.key === 'Escape') { if (S.sheet) closeSheet(); else if (S.stack.length) pop(); return; }
    var typing = t && (t.tagName === 'INPUT' || t.tagName === 'TEXTAREA');
    if (typing || e.metaKey || e.ctrlKey || e.altKey) return;
    var map = { t: 'theme', s: 'demo-share', l: 'demo-deeplink', p: 'demo-pair', f: 'bare' };
    var k = map[e.key.toLowerCase()];
    if (k) { e.preventDefault(); ACT[k]({}); }
  });
  document.addEventListener('scroll', function (e) {
    var sc = e.target;
    if (!sc.getAttribute || !sc.getAttribute('data-sk')) return;
    var scr = sc.closest('.scr'); if (!scr) return;
    var tb = scr.querySelector(':scope > .tb'); if (!tb) return;
    tb.classList.toggle('scrolled', sc.scrollTop > (tb.classList.contains('tb-fade') ? 64 : 2));
  }, true);

  // 抽屉拖拽条：下拉超过 96px 关闭，否则回弹
  (function () {
    var drag = null;
    document.addEventListener('pointerdown', function (e) {
      var g = e.target.closest('[data-grab]'); if (!g) return;
      var sh = g.closest('.sheet'); if (!sh) return;
      drag = { sh: sh, y: e.clientY, dy: 0 };
      sh.style.transition = 'none';
      g.setPointerCapture && g.setPointerCapture(e.pointerId);
    });
    document.addEventListener('pointermove', function (e) {
      if (!drag) return;
      drag.dy = Math.max(0, e.clientY - drag.y);
      drag.sh.style.transform = 'translateY(' + drag.dy + 'px)';
    });
    document.addEventListener('pointerup', function () {
      if (!drag) return;
      var d = drag; drag = null;
      d.sh.style.transition = 'transform .22s cubic-bezier(.2,.8,.2,1)';
      if (d.dy > 96) closeSheet(true);
      else d.sh.style.transform = '';
      setTimeout(function () { d.sh.style.transition = ''; }, 240);
    });
  })();

  // ------------------------------------------------------------------ 舞台适配：机框缩放 / 窄屏自动裸屏
  function fit() {
    var narrow = window.innerWidth <= 600;
    S.narrow = narrow;
    document.body.classList.toggle('narrow', narrow);
    document.body.classList.toggle('bare', narrow || S.bare);
    var wrap = $('#device-wrap');
    if (narrow || S.bare) { wrap.style.transform = ''; return; }
    var s = Math.min(1, (window.innerHeight - 32) / 866);
    wrap.style.transform = s < 1 ? 'scale(' + s.toFixed(3) + ')' : '';
  }
  window.addEventListener('resize', function () { fit(); render(); });

  // ------------------------------------------------------------------ 链接直达（也用于截图验收）：#tab=main&sheet=outbox:ob-hd-card&theme=dark
  function applyHash() {
    var h = (location.hash || '').replace(/^#/, '');
    var custom = h.match(/^untread:\/\/item\/(.+)$/) || String(location.href).match(/untread:\/\/item\/([^#?]+)/);
    if (custom) h = 'item=' + encodeURIComponent(custom[1]);
    if (!h) return;
    var q = {};
    h.split('&').forEach(function (kv) { var i = kv.indexOf('='); if (i > 0) q[kv.slice(0, i)] = decodeURIComponent(kv.slice(i + 1)); else if (kv) q[kv] = '1'; });
    if (q.theme) S.theme = q.theme === 'dark' ? 'dark' : 'light';
    if (q.bare) S.bare = true;
    if (q.tab) S.tab = q.tab;
    if (q.project) S.stack.push({ k: 'dossier', pid: q.project });
    if (q.thread) S.stack.push({ k: 'thread', tid: q.thread });
    if (q.diff) S.stack.push({ k: 'diff', tid: q.diff, fi: +(q.fi || 0) });
    if (q.html) { var hp = q.html.split(':'); S.stack.push({ k: 'html', tid: hp[0], aid: hp[1] }); }
    if (q.item) { if (OB(q.item)) S.sheet = { k: 'outbox', id: q.item }; else S.pendingDeepLink = q.item; }
    if (q.sheet) {
      var sp = q.sheet.split(':');
      if (sp[0] === 'share') { var x = SHARES[+(sp[1] || 0)]; S.shareIdx = +(sp[1] || 0) + 1; S.share = { idx: +(sp[1] || 0), dest: 'project', pid: x.suggest || 'huanan-wms', note: '' }; S.sheet = { k: 'share', id: sp[1] || '0' }; }
      else if (sp[0] === 'pair') { S.pair = { step: 0, running: false }; S.sheet = { k: 'pair' }; }
      else if (sp[0] === 'event') S.sheet = { k: 'event', pid: sp[1], id: sp[2] };
      else S.sheet = { k: sp[0], id: sp[1] };
    }
    if (q.brief) S.briefOpen = true;
  }

  // 暴露给验收脚本（只读用途）
  window.__ut = { S: S, W: W, ACT: ACT, render: render, obHash: obHash, runPreflight: runPreflight };

  applyHash();
  fit();
  render();
  if (S.pendingDeepLink) { toast('事项已失效或无权查看', 'red'); S.pendingDeepLink = null; }
  setInterval(function () { $('#statusbar .sb-time').textContent = clock(); }, 20000);
})();
