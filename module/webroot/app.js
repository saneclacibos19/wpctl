'use strict';

const BIN = '/data/adb/modules/wpctl/bin/wpctl';
const HAS_KSU = typeof ksu !== 'undefined' && typeof ksu.exec === 'function';
const $ = (id) => document.getElementById(id);
const main = $('main');
const sheetWrap = $('sheetWrap');
const sheetBody = $('sheetBody');

let LANG = 'ru';
const EN = window.I18N_EN || {};

function tr(s, vars) {
  let out = LANG === 'en' ? (EN[s] || s) : s;
  if (vars) {
    for (const k in vars) out = out.split('{' + k + '}').join(String(vars[k]));
  }
  return out;
}

function detectLang() {
  const l = ((navigator.languages && navigator.languages[0]) || navigator.language || 'en').toLowerCase();
  return l.startsWith('ru') ? 'ru' : 'en';
}

function applyLangFromConfig() {
  const mode = (S.status && S.status.config && S.status.config.lang) || 'auto';
  LANG = mode === 'auto' ? detectLang() : (mode === 'ru' ? 'ru' : 'en');
  document.documentElement.lang = LANG;
}

function applyStaticLang() {
  document.documentElement.lang = LANG;
  document.title = tr('Рабочий профиль');
  const h1 = document.querySelector('.top h1');
  if (h1) h1.textContent = tr('Рабочий профиль');
  const nav = document.querySelector('.nav');
  if (nav) nav.setAttribute('aria-label', tr('Разделы'));
  const labels = { apps: 'Приложения', profile: 'Профиль', settings: 'Настройки' };
  document.querySelectorAll('.nav-item').forEach((b) => {
    const k = labels[b.dataset.tab];
    if (!k) return;
    b.setAttribute('aria-label', tr(k));
    b.setAttribute('title', tr(k));
  });
  const master = document.querySelector('label.master');
  if (master) master.title = tr('Автоматизация');
  const ms = $('masterSwitch');
  if (ms) ms.setAttribute('aria-label', tr('Автоматизация'));
  const pl = $('profileLine');
  if (pl && !S.status) pl.textContent = tr('Загрузка…');
  const bootP = document.querySelector('#boot p');
  if (bootP) bootP.textContent = tr('Подключение к демону…');
}

const I18N_SKIP = '[data-no-i18n], pre, option, input, textarea, script, style';

function applyLangDom(root) {
  if (LANG !== 'en' || !root) return;
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  let n;
  while ((n = walker.nextNode())) {
    const p = n.parentElement;
    if (!p || p.closest(I18N_SKIP)) continue;
    const key = n.nodeValue.trim();
    if (key && EN[key]) n.nodeValue = n.nodeValue.split(key).join(EN[key]);
  }
  root.querySelectorAll('[placeholder],[aria-label],[title]').forEach((el) => {
    if (el.closest('[data-no-i18n], pre, option, script, style')) return;
    ['placeholder', 'aria-label', 'title'].forEach((a) => {
      const v = el.getAttribute(a);
      if (v && EN[v]) el.setAttribute(a, EN[v]);
    });
  });
}

const MODES = [
  {
    id: 'disable',
    title: 'Отключение',
    tag: 'Полная блокировка',
    icon: 'i-lock',
    works: ['Все процессы завершаются', 'Фоновая активность останавливается и выключается', 'Запуск заблокирован до разморозки', 'Данные и настройки сохраняются'],
    off: ['Уведомления не приходят', 'Иконка может исчезнуть из лаунчера'],
    back: 'Включение только через модуль',
  },
  {
    id: 'suspend',
    title: 'Приостановка',
    tag: 'Длительная блокировка',
    icon: 'i-snow',
    works: ['Все процессы завершаются', 'Иконка отображается в сером режиме', 'Запуск заблокирован до разморозки', 'Данные и настройки сохраняются'],
    off: ['Уведомления не приходят'],
    back: 'Разморозка через модуль',
  },
  {
    id: 'hard',
    title: 'Жёсткая остановка',
    tag: 'Остановка до открытия',
    icon: 'i-power',
    works: ['Все процессы завершаются', 'Фоновые процессы не работают до ручного открытия', 'Данные и настройки сохраняются', 'Иконка остаётся на месте'],
    off: ['Остановка действует, пока приложение закрыто', 'Запуск другим приложением', 'После открытия оно снова работает в фоне'],
    back: 'Восстановление не нужно',
  },
  {
    id: 'soft',
    title: 'Мягкая остановка',
    tag: 'Разовый стоп',
    icon: 'i-stop',
    works: ['Все процессы завершаются', 'Иконка и данные остаются на месте'],
    off: ['Приложение может запускаться само', 'Система может запустить его сама'],
    back: 'Восстановление не нужно',
  },
];
const modeInfo = (id) => MODES.find((m) => m.id === id) || MODES.find((m) => m.id === 'suspend');
const modeLabel = (m) => (LANG === 'ru' ? tr(m.title).toLowerCase() : tr(m.title));

const S = {
  status: null,
  tab: 'apps',
  sheet: null,
  sheetCtx: null,
  detail: null,
  available: null,
  availableAt: 0,
  pickSel: new Set(),
  iconsDone: false,
  iconsTried: false,
  diag: null,
  json: '',
  search: '',
  delaySec: 0,
  returnScroll: 0,
  notice: '',
  warning: '',
  role: '',
};

const esc = (s) => String(s == null ? '' : s).replace(/[&<>"']/g, (c) => (
  { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]
));

const letter = (label) => {
  const t = String(label || '?').trim();
  return esc(t ? t[0].toUpperCase() : '?');
};

function iconHtml(url, label) {
  const img = url ? `<img src="${esc(url)}" alt="" loading="lazy">` : '';
  return `<span class="app-icon"><b>${letter(label)}</b>${img}</span>`;
}

/* ---------------- transport ---------------- */

function raw(cmd) {
  return new Promise((resolve) => {
    if (!HAS_KSU) {
      resolve({ errno: -1, out: '', err: 'WebUI открыт вне менеджера' });
      return;
    }
    const name = 'cb_' + Math.random().toString(36).slice(2) + '_' + Date.now();
    let done = false;
    const finish = (errno, out, err) => {
      if (done) return;
      done = true;
      delete window[name];
      clearTimeout(timer);
      resolve({ errno: errno, out: out || '', err: err || '' });
    };
    const timer = setTimeout(() => finish(-2, '', 'таймаут'), 45000);
    window[name] = (errno, out, err) => finish(errno, out, err);
    try {
      ksu.exec(cmd, '{}', name);
    } catch (e) {
      finish(-3, '', String(e));
    }
  });
}

async function api(args) {
  const r = await raw(`${BIN} ${args}`);
  const lines = String(r.out || '').trim().split('\n').filter(Boolean);
  const line = lines.length ? lines[lines.length - 1] : '';
  try {
    return JSON.parse(line);
  } catch (e) {
    return { ok: false, error: String(r.err || line || 'нет ответа').trim() || 'нет ответа' };
  }
}

let toastTimer = 0;
function toast(msg) {
  const el = $('toast');
  el.textContent = tr(msg);
  el.classList.add('show');
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => el.classList.remove('show'), 2400);
}

async function run(cmd, okMsg) {
  const r = await api(cmd);
  if (!r.ok) {
    toast(r.error || 'Ошибка');
    return false;
  }
  if (okMsg) toast(okMsg);
  await loadStatus(true);
  return true;
}

/* ---------------- formatting ---------------- */

function fmtDelay(sec) {
  sec = Math.max(0, Math.floor(Number(sec) || 0));
  if (sec === 0) return tr('сразу');
  const h = Math.floor(sec / 3600);
  const m = Math.floor((sec % 3600) / 60);
  const s = sec % 60;
  const out = [];
  if (h) out.push(h + ' ' + tr('ч'));
  if (m) out.push(m + ' ' + tr('мин'));
  if (s) out.push(s + ' ' + tr('с'));
  return out.join(' ');
}

const WHEEL_ITEM = 56;
const DELAY_HINT = {
  exit_delay: 'После выхода из приложения',
  screen_delay: 'После выключения экрана',
  inactive_delay: 'После неактивности профиля',
};
const PRESETS = [0, 30, 60, 300, 900, 1800, 3600];

function delayRow(scope, pkg, key, sec, open, dis) {
  const pk = pkg ? ` data-pkg="${esc(pkg)}"` : '';
  return `<button class="delay-row ${open ? 'open' : ''}" data-act="delay" data-scope="${scope}" data-key="${key}" data-sec="${sec}"${pk}${dis ? ' disabled' : ''}>
    <svg class="i"><use href="#i-timer"/></svg>
    <span class="row-sub">Задержка</span>
    <b class="delay-val">${fmtDelay(sec)}</b>
    <svg class="i chev"><use href="#i-chevron"/></svg>
  </button>`;
}

function toggle(scope, pkg, key, on, dis) {
  const pk = pkg ? ` data-pkg="${esc(pkg)}"` : '';
  return `<label class="switch"><input type="checkbox" data-toggle data-scope="${scope}" data-key="${key}"${pk}${on ? ' checked' : ''}${dis ? ' disabled' : ''}><span></span></label>`;
}

function ruleBlock(title, sub, scope, pkg, key, on, delay, dis) {
  return `<div class="rule">
    <div class="row">
      <div class="row-text"><div class="row-title">${esc(title)}</div><div class="row-sub">${esc(sub)}</div></div>
      ${toggle(scope, pkg, key + '_on', on, dis)}
    </div>
    ${delayRow(scope, pkg, key + '_delay', delay, on, dis)}
  </div>`;
}

function switchRow(title, sub, scope, pkg, key, on, dis) {
  return `<div class="row">
    <div class="row-text"><div class="row-title">${esc(title)}</div><div class="row-sub">${esc(sub)}</div></div>
    ${toggle(scope, pkg, key, on, dis)}
  </div>`;
}

/* ---------------- status ---------------- */

function applyTheme(mode, persist) {
  const mq = window.matchMedia('(prefers-color-scheme: dark)');
  const real = mode === 'auto' ? (mq.matches ? 'dark' : 'light') : mode;
  document.documentElement.dataset.theme = real;
  const meta = document.querySelector('meta[name="theme-color"]');
  if (meta) meta.setAttribute('content', real === 'dark' ? '#100E16' : '#F6F4FB');
  if (persist) S.theme = mode;
}

function applyThemeFromConfig() {
  const t = S.status && S.status.config && S.status.config.theme;
  if (t) applyTheme(t, true);
}

// Очередь, а не отбрасывание: иначе действие, начатое во время опроса, оставляло бы
// в интерфейсе устаревшее состояние до следующего опроса.
let statusQueue = Promise.resolve();

function loadStatus(quiet) {
  statusQueue = statusQueue.then(() => fetchStatus(quiet), () => fetchStatus(quiet));
  return statusQueue;
}

async function fetchStatus(quiet) {
  const st = await api('status');
  if (!st.ok) {
    if (!quiet) toast(st.error || 'Демон недоступен');
    return;
  }
  S.status = st;
  applyThemeFromConfig();
  applyLangFromConfig();
  applyStaticLang();
  render();
  applyLangDom(document.body);
  const boot = $('boot');
  if (boot) {
    boot.classList.add('hide');
    setTimeout(() => boot.remove(), 400);
  }
  if (st.config_error && !quiet) toast(st.config_error);
}

function ensureIcons() {
  if (S.iconsDone) return Promise.resolve();
  S.iconsDone = true;
  return api('icons').then((r) => {
    if (r.ok && r.generated > 0) return loadStatus(true);
  });
}

function loadAvailable() {
  return api('available').then((r) => {
    if (!r.ok) return r;
    S.available = r.apps;
    S.availableAt = Date.now();
    if (S.sheet === 'add') renderSheet();
    return r;
  });
}

function render() {
  if (!S.status) return;
  const st = S.status;
  const cfg = st.config || {};
  $('masterSwitch').checked = !!cfg.enabled;

  const p = st.profile || {};
  if (S.role !== p.role) {
    S.role = p.role;
    S.available = null;
    S.availableAt = 0;
  }
  const isWork = p.role === 'work';
  const title = isWork ? tr('Рабочий профиль') : tr('Основной профиль');
  const h1 = document.querySelector('.top h1');
  if (h1) h1.textContent = title;
  document.title = title;

  let line;
  if (p.found) {
    line = isWork
      ? `${tr('Рабочий')} · ${tr('пользователь')} ${p.user} · ${p.quiet ? tr('выключен') : tr('включён')} · ${p.running ? tr('активен') : tr('остановлен')}`
      : `${tr('Основной')} · ${tr('пользователь')} ${p.user} · ${tr('неактивен')}`;
  } else {
    line = tr('Профиль не найден');
  }
  $('profileLine').textContent = line;

  if (st.notice && st.notice !== S.notice) {
    S.notice = st.notice;
    toast(st.notice);
  }
  // Ошибка автоматики: показываем один раз, а не только в журнале.
  const warn = st.warning || '';
  if (warn !== S.warning) {
    if (warn) toast(warn);
    S.warning = warn;
  }

  renderApps();
  renderProfile();
  renderSettings();
  renderNav();
  // Окна задержки, добавления и импорта не зависят от статуса: перерисовка сбросила бы
  // выбранные значения колеса, фокус поиска и вставленный текст.
  if (S.sheet && !['delay', 'add', 'import', 'export'].includes(S.sheet)) {
    const top = sheetBody.scrollTop;
    renderSheet();
    sheetBody.scrollTop = top;
  }
  applyLangDom(document.body);
}

function renderNav() {
  document.querySelectorAll('.nav-item').forEach((b) => {
    b.classList.toggle('active', b.dataset.tab === S.tab);
  });
  ['apps', 'profile', 'settings'].forEach((t) => {
    const el = $('tab-' + t);
    if (el) el.hidden = t !== S.tab;
  });
}

function stateChip(app) {
  const p = (S.status && S.status.profile) || {};
  if (!app.installed) return `<span class="chip warn"><svg class="i"><use href="#i-alert"/></svg>${tr('нет')}</span>`;
  if (app.disabled) return `<span class="chip frozen"><svg class="i"><use href="#i-lock"/></svg>${tr('отключено')}</span>`;
  if (app.suspended) return `<span class="chip frozen"><svg class="i"><use href="#i-snow"/></svg>${tr('приостановлено')}</span>`;
  // Активно только при живом процессе: после запуска soft/hard приложение снова активное,
  // а без процесса оно остановлено, даже если приложение включено.
  if (app.running) return `<span class="chip good">${tr('активно')}</span>`;
  if (p.role === 'work' && p.quiet) return `<span class="chip mute">${tr('неактивно')}</span>`;
  return `<span class="chip mute">${tr('остановлено')}</span>`;
}

function modeRow(scope, pkg, mode) {
  const m = modeInfo(mode);
  const pk = pkg ? ` data-pkg="${esc(pkg)}"` : '';
  return `<button class="mode-row" data-act="mode" data-scope="${scope}"${pk}>
    <span class="mode-icon"><svg class="i"><use href="#${m.icon}"/></svg></span>
    <span class="mode-text"><span class="row-title">Способ остановки</span><span class="mode-name">${esc(m.title)}</span></span>
    <svg class="i chev"><use href="#i-chevron"/></svg>
  </button>`;
}

function modeEffect(m, app) {
  const icon = app
    ? iconHtml(app.icon, app.label)
    : `<span class="app-icon"><svg class="i"><use href="#i-apps"/></svg></span>`;
  return `<div class="fx">
    <div class="fx-flow">
      ${icon}
      <span class="fx-line"></span>
      <span class="fx-state"><svg class="i"><use href="#${m.icon}"/></svg></span>
    </div>
    <div class="fx-groups">
      <div class="fx-group good">
        <div class="fx-title"><svg class="i"><use href="#i-check"/></svg>Работает</div>
        ${m.works.map((t) => `<div class="fx-item">${esc(t)}</div>`).join('')}
      </div>
      <div class="fx-group bad">
        <div class="fx-title"><svg class="i"><use href="#i-alert"/></svg>Ограничения</div>
        ${m.off.map((t) => `<div class="fx-item">${esc(t)}</div>`).join('')}
      </div>
    </div>
    <div class="fx-back"><svg class="i"><use href="#i-reset"/></svg><span>${esc(m.back)}</span></div>
  </div>`;
}

function ruleSummary(app) {
  if (!app.installed) return tr('Приложение не установлено в профиле');
  if (!app.auto) return tr('Автоматизация отключена');
  const parts = [`<em>${esc(modeLabel(modeInfo(app.effective_mode)))}</em>`];
  if (app.effective_exit != null) parts.push(`<em>${esc(tr('выход'))}</em> ${fmtDelay(app.effective_exit)}`);
  if (app.effective_screen != null) parts.push(`<em>${esc(tr('экран'))}</em> ${fmtDelay(app.effective_screen)}`);
  if (app.custom) parts.push(`<em>${esc(tr('свои правила'))}</em>`);
  return parts.length ? parts.join(' · ') : tr('Правила не заданы');
}

/* ---------------- apps tab ---------------- */

function renderApps() {
  const st = S.status;
  const root = $('tab-apps');
  if (!st.profile || !st.profile.found) {
    root.innerHTML = `<div class="card empty">
      <svg class="i"><use href="#i-work"/></svg>
      <b>${tr('Профиль не найден')}</b>
      <p>${tr('Выберите профиль в настройках.')}</p>
    </div>`;
    return;
  }
  const g = st.config.global;
  const apps = st.apps || [];
  const quiet = !!(st.profile && st.profile.quiet);
  const canRestore = apps.some((a) => a.frozen || (a.installed && a.stopped));
  const restoreOff = quiet || !canRestore;
  const restoreTitle = quiet ? tr('Профиль выключен') : (!canRestore ? tr('Нет приложений для включения') : '');

  let html = `<div class="section-title">Общие правила</div>
  <div class="card">
    ${modeRow('global', null, g.mode)}
    ${ruleBlock('Остановка после выхода', 'Когда приложение уходит в фон', 'global', null, 'exit', g.exit.on, g.exit.delay)}
    ${ruleBlock('Остановка после экрана', 'Когда гаснет экран', 'global', null, 'screen', g.screen.on, g.screen.delay)}
    ${switchRow('Разморозка при разблокировке', 'Возвращать приложения после снятия блокировки', 'global', null, 'unfreeze', g.unfreeze)}
    <div class="notice"><svg class="i"><use href="#i-info"/></svg>Можно включить только одно правило: после выхода или после экрана.</div>
  </div>
  <div class="quick-actions">
    <button class="btn outline small" data-act="apply-global">
      <svg class="i"><use href="#i-reset"/></svg>Применить ко всем
    </button>
    <button class="btn tonal small" data-act="restore-stopped"${restoreOff ? ' disabled' : ''}${restoreTitle ? ` title="${esc(restoreTitle)}"` : ''}>
      <svg class="i"><use href="#i-play"/></svg>Включить остановленные
    </button>
  </div>
  <div class="section-head"><div class="section-title">${tr('Приложения')} · ${apps.length}</div>
    <button class="btn tonal small" data-act="edit"><svg class="i"><use href="#i-plus"/></svg>Изменить</button></div>`;

  if (!apps.length) {
    html += `<div class="card empty">
      <svg class="i"><use href="#i-apps"/></svg>
      <b>Пока пусто</b>
      <p>Добавьте приложения этого профиля.</p>
    </div>`;
  } else {
    for (const app of apps) {
      html += `<button class="app-card" data-act="detail" data-pkg="${esc(app.pkg)}">
        ${iconHtml(app.icon, app.label)}
        <div class="app-info">
          <div class="app-name" data-no-i18n>${esc(app.label)}</div>
          <div class="app-pkg" data-no-i18n>${esc(app.pkg)}</div>
          <div class="app-rules">${ruleSummary(app)}</div>
        </div>
        <div class="app-side">${stateChip(app)}<svg class="i chev"><use href="#i-chevron"/></svg></div>
      </button>`;
    }
  }
  root.innerHTML = html;
}

/* ---------------- profile tab ---------------- */

function renderProfile() {
  const st = S.status;
  const root = $('tab-profile');
  const p = st.profile || {};
  if (!p.found) {
    root.innerHTML = `<div class="card empty">
      <svg class="i"><use href="#i-work"/></svg>
      <b>${tr('Профиль не найден')}</b>
      <p>${tr('Выберите профиль в настройках.')}</p>
    </div>`;
    return;
  }
  const pr = st.config.profile;
  if (p.role !== 'work') {
    root.innerHTML = `
  <div class="hero">
    <div class="hero-head">
      <div class="hero-icon"><svg class="i"><use href="#i-home"/></svg></div>
      <div>
        <div class="hero-title">${tr('Основной профиль')}</div>
        <div class="hero-sub">${tr('Пользователь')} ${p.user} · ${tr('неактивен')}</div>
      </div>
    </div>
    <div class="hero-state"><span class="chip mute">${tr('Неактивен')}</span></div>
  </div>

  <div class="card">
    <div class="notice"><svg class="i"><use href="#i-info"/></svg>${tr('В основном профиле нельзя менять правила профиля. Переключитесь на рабочий профиль.')}</div>
  </div>

  <div class="section-title">${tr('Автоматизация профиля')}</div>
  <div class="card disabled">
    ${ruleBlock('Остановка после неактивности', 'После выхода из последнего приложения профиля', 'profile', null, 'inactive', pr.inactive.on, pr.inactive.delay, true)}
    ${ruleBlock('Остановка после экрана', 'Когда гаснет экран', 'profile', null, 'screen', pr.screen.on, pr.screen.delay, true)}
    ${switchRow('Восстановление при разблокировке', 'Включать профиль, выключенный автоматизацией', 'profile', null, 'auto_restore', pr.auto_restore, true)}
  </div>`;
    return;
  }
  const quiet = !!p.quiet;
  root.innerHTML = `
  <div class="hero">
    <div class="hero-head">
      <div class="hero-icon"><svg class="i"><use href="#i-work"/></svg></div>
      <div>
        <div class="hero-title" data-no-i18n>${esc(p.name || tr('Рабочий профиль'))}</div>
        <div class="hero-sub">${tr('Пользователь')} ${p.user} · ${quiet ? tr('выключен') : tr('включён')}</div>
      </div>
    </div>
    <div class="hero-state">
      <span class="chip ${quiet || !st.config.enabled ? 'mute' : 'good'}">${quiet || !st.config.enabled ? tr('неактивно') : tr('Активен')}</span>
      <span class="chip">${p.running ? tr('запущен') : tr('остановлен')}</span>
    </div>
  </div>

  <div class="card">
    <button class="btn block ${quiet ? '' : 'tonal'}" data-act="profile-toggle" ${p.supported ? '' : 'disabled'}>
      <svg class="i"><use href="#i-power"/></svg>
      ${quiet ? tr('Включить рабочий профиль') : tr('Выключить рабочий профиль')}
    </button>
    ${p.supported ? '' : `<div class="notice warn"><svg class="i"><use href="#i-alert"/></svg>${tr('Управление Quiet Mode не поддерживается на этой версии Android.')}</div>`}
    <div class="notice"><svg class="i"><use href="#i-info"/></svg>${tr('Если у профиля отдельный пароль, включение может запросить подтверждение.')}</div>
  </div>

  <div class="section-title">${tr('Автоматизация профиля')}</div>
  <div class="card">
    ${ruleBlock('Остановка после неактивности', 'После выхода из последнего приложения профиля', 'profile', null, 'inactive', pr.inactive.on, pr.inactive.delay)}
    ${ruleBlock('Остановка после экрана', 'Когда гаснет экран', 'profile', null, 'screen', pr.screen.on, pr.screen.delay)}
    ${switchRow('Восстановление при разблокировке', 'Включать профиль, выключенный автоматизацией', 'profile', null, 'auto_restore', pr.auto_restore)}
    <div class="notice"><svg class="i"><use href="#i-info"/></svg>${tr('Можно включить только одно правило: после неактивности или после экрана.')}</div>
  </div>`;
}

/* ---------------- settings tab ---------------- */

function themeBtn(mode, label, icon) {
  const t = (S.status.config.theme || 'auto') === mode;
  return `<button data-act="theme" data-mode="${mode}" class="${t ? 'active' : ''}">
    <svg class="i"><use href="#${icon}"/></svg>${label}</button>`;
}

function renderSettings() {
  const st = S.status;
  const cfg = st.config;
  const root = $('tab-settings');
  const prof = st.profile || {};
  const currentTitle = prof.found
    ? `${prof.role === 'work' ? tr('Рабочий профиль') : tr('Основной профиль')} · ${tr('Пользователь')} ${prof.user}`
    : tr('Не найден');
  const d = st.daemon || {};
  const log = S.diag && S.diag.log ? S.diag.log : '';

  root.innerHTML = `
  <div class="section-title">Оформление</div>
  <div class="card">
    <div class="segmented">
      ${themeBtn('auto', 'Системная', 'i-monitor')}
      ${themeBtn('light', 'Светлая', 'i-sun')}
      ${themeBtn('dark', 'Тёмная', 'i-moon')}
    </div>
  </div>

  <div class="section-title">Автоматизация</div>
  <div class="card">
    ${switchRow('Глобальная автоматизация', 'Соблюдать правила для приложений и профиля', 'global', null, 'enabled', !!cfg.enabled)}
    ${switchRow('Диагностическое логирование', 'Подробные записи в журнал модуля', 'global', null, 'verbose', !!cfg.verbose)}
  </div>

  <div class="section-title">${tr('Профиль')}</div>
  <div class="card">
    <button class="mode-row" data-act="profile-pick">
      <span class="mode-icon"><svg class="i"><use href="#${prof.role === 'work' ? 'i-work' : 'i-home'}"/></svg></span>
      <span class="mode-text"><span class="row-title">${tr('Профиль')}</span><span class="mode-name">${esc(currentTitle)}</span></span>
      <svg class="i chev"><use href="#i-chevron"/></svg>
    </button>
  </div>

  <div class="section-title">Резервная копия</div>
  <div class="card">
    <button class="mode-row" data-act="export">
      <span class="mode-icon"><svg class="i"><use href="#i-download"/></svg></span>
      <span class="mode-text"><span class="row-title">Экспорт</span><span class="mode-name">Скопировать все настройки в JSON</span></span>
      <svg class="i chev"><use href="#i-chevron"/></svg>
    </button>
    <button class="mode-row" data-act="import">
      <span class="mode-icon"><svg class="i"><use href="#i-upload"/></svg></span>
      <span class="mode-text"><span class="row-title">Импорт</span><span class="mode-name">Заменить настройки из JSON</span></span>
      <svg class="i chev"><use href="#i-chevron"/></svg>
    </button>
  </div>

  <div class="section-title">Демон</div>
  <div class="card">
    <div class="kv"><span>${tr('Состояние')}</span><span>${d.running ? tr('работает') + ' · pid ' + d.pid : tr('остановлен')}</span></div>
    <div class="kv"><span>Версия модуля</span><span>${esc(st.version)}</span></div>
    <div class="kv"><span>Android SDK</span><span>${st.sdk || '—'}</span></div>
    <div class="btn-row" style="margin-top:12px">
      <button class="btn tonal" data-act="restart"><svg class="i"><use href="#i-refresh"/></svg>Перезапустить</button>
    </div>
  </div>

  <div class="section-title">Восстановление</div>
  <div class="card">
    <div class="row-text" style="margin-bottom:12px">
      <div class="row-title">Вернуть исходное состояние</div>
      <div class="row-sub">Разморозить приложения, замороженные модулем, и включить профиль, если его выключил модуль.</div>
    </div>
    <button class="btn outline block" data-act="restore-all"><svg class="i"><use href="#i-shield"/></svg>Восстановить всё</button>
  </div>

  <details class="card" id="diagCard">
    <summary>
      <svg class="i"><use href="#i-info"/></svg>
      <span style="flex:1">Диагностика</span>
      <svg class="i chev"><use href="#i-chevron"/></svg>
    </summary>
    <div class="details-body">
      <div class="btn-row" style="margin-bottom:10px">
        <button class="btn tonal" data-act="diag"><svg class="i"><use href="#i-refresh"/></svg>Обновить</button>
      </div>
      <pre class="log" id="diagLog">${esc(log || tr('Нажмите «Обновить», чтобы получить журнал.'))}</pre>
    </div>
  </details>

  <div class="foot-note">Work Profile Controller · <b>${esc(st.version)}</b><br>Все данные хранятся локально</div>`;
}

/* ---------------- sheet ---------------- */

function openSheet(kind, pkg, ctx) {
  if (S.sheet === 'detail' && kind !== 'detail') S.returnScroll = sheetBody.scrollTop;
  S.sheet = kind;
  S.detail = pkg || null;
  S.sheetCtx = ctx ? Object.assign({ kind }, ctx) : null;
  sheetWrap.hidden = false;
  requestAnimationFrame(() => sheetWrap.classList.add('open'));
  if (kind === 'add') {
    S.search = '';
    S.pickSel = new Set((S.status.apps || []).map((a) => a.pkg));
    renderSheet();
    if (!S.available) {
      loadAvailable().then((r) => {
        if (r && !r.ok) toast(r.error || 'Не удалось получить список');
      });
    } else if (Date.now() - S.availableAt > 30000) {
      loadAvailable();
    }
  } else {
    renderSheet();
  }
  sheetBody.scrollTop = 0;
}

function closeSheet() {
  sheetWrap.classList.remove('open');
  S.sheet = null;
  S.sheetCtx = null;
  S.detail = null;
  setTimeout(() => {
    if (!S.sheet) {
      sheetWrap.hidden = true;
      sheetBody.innerHTML = '';
    }
  }, 320);
}

// Вложенный экран возвращает к карточке приложения, верхний — закрывает окно.
function leaveSheet() {
  const c = S.sheetCtx;
  if (c && c.back === 'detail' && S.detail && findApp(S.detail)) {
    S.sheet = 'detail';
    S.sheetCtx = null;
    renderSheet();
    sheetBody.scrollTop = S.returnScroll || 0;
    S.returnScroll = 0;
    return;
  }
  closeSheet();
}

function renderSheet() {
  if (!S.sheet) return;
  if (S.sheet === 'add') renderAddSheet();
  else if (S.sheet === 'detail') renderDetailSheet();
  else if (S.sheet === 'mode') renderModeSheet();
  else if (S.sheet === 'delay') renderDelaySheet();
  else if (S.sheet === 'export') renderExportSheet();
  else if (S.sheet === 'import') renderImportSheet();
  else if (S.sheet === 'confirm') renderConfirmSheet();
  else if (S.sheet === 'profile') renderProfileSheet();
  applyLangDom(sheetBody);
}

function findApp(pkg) {
  return (S.status.apps || []).find((a) => a.pkg === pkg);
}

const SHEET_CLOSE = `<button class="icon-btn" data-close aria-label="Закрыть"><svg class="i"><use href="#i-close"/></svg></button>`;
const SHEET_BACK = `<button class="icon-btn" data-act="back" aria-label="Назад"><svg class="i"><use href="#i-back"/></svg></button>`;

/* ---------------- mode picker ---------------- */

function openMode(scope, pkg) {
  const app = pkg ? findApp(pkg) : null;
  const cur = scope === 'app' ? (app && app.mode) || 'suspend' : (S.status.config.global.mode || 'disable');
  openSheet('mode', pkg, { scope, pkg, sel: cur, back: pkg ? 'detail' : null });
}

function modeNow(c) {
  if (c.scope === 'app') {
    const app = findApp(c.pkg);
    return (app && app.mode) || 'suspend';
  }
  return S.status.config.global.mode || 'disable';
}

function renderModeSheet() {
  const c = S.sheetCtx;
  sheetBody.innerHTML = `
    <div class="sheet-head">
      ${c.back ? SHEET_BACK : ''}
      <h2 id="sheetTitle">Способ остановки</h2>
      ${SHEET_CLOSE}
    </div>
    <p class="sheet-lead">Выберите способ: схема покажет результат.</p>
    <div class="mode-grid">
      ${MODES.map((m) => `<button class="mode-card" data-pick-mode="${m.id}">
        <span class="mode-card-icon"><svg class="i"><use href="#${m.icon}"/></svg></span>
        <span class="mode-card-text"><span class="mode-card-title">${esc(m.title)}</span><span class="mode-card-tag">${esc(m.tag)}</span></span>
      </button>`).join('')}
    </div>
    <div id="modeFx"></div>
    <div class="sheet-foot"><button class="btn block" data-act="mode-apply" id="modeApply">Применить</button></div>`;
  paintMode();
}

function paintMode() {
  const c = S.sheetCtx;
  if (!c) return;
  sheetBody.querySelectorAll('[data-pick-mode]').forEach((b) => {
    b.classList.toggle('on', b.dataset.pickMode === c.sel);
  });
  const fx = $('modeFx');
  if (fx) {
    fx.innerHTML = modeEffect(modeInfo(c.sel), c.scope === 'app' ? findApp(c.pkg) : null);
    applyLangDom(fx);
  }
  const btn = $('modeApply');
  if (btn) btn.textContent = tr(c.sel === modeNow(c) ? 'Готово' : 'Применить');
}

async function applyMode() {
  const c = S.sheetCtx;
  if (!c || c.kind !== 'mode') return;
  if (c.sel === modeNow(c)) {
    leaveSheet();
    return;
  }
  const cmd = c.scope === 'app' ? `appcfg ${c.pkg} mode=${c.sel}` : `cfg mode=${c.sel}`;
  const mode = modeLabel(modeInfo(c.sel));
  if (await run(cmd, tr('Способ: {mode}', { mode }))) leaveSheet();
}

/* ---------------- delay picker ---------------- */

function openDelay(scope, pkg, key, sec) {
  openSheet('delay', pkg, { scope, pkg, key, sec: Math.max(0, Number(sec) || 0), back: pkg ? 'detail' : null });
}

function wheelCol(unit, max, val, label) {
  let items = '';
  for (let i = 0; i <= max; i++) {
    items += `<button type="button" tabindex="-1" class="wheel-item${i === val ? ' on' : ''}" data-val="${i}">${i}</button>`;
  }
  return `<div class="wheel-col">
    <div class="wheel" data-unit="${unit}" data-max="${max}" data-val="${val}" tabindex="0" role="listbox" aria-label="${label}">${items}</div>
    <span class="wheel-label">${label}</span>
  </div>`;
}

function renderDelaySheet() {
  const c = S.sheetCtx;
  const sec = Number(c.sec) || 0;
  sheetBody.innerHTML = `
    <div class="sheet-head">
      ${c.back ? SHEET_BACK : ''}
      <h2 id="sheetTitle">Задержка</h2>
      ${SHEET_CLOSE}
    </div>
    <p class="sheet-lead">${esc(tr(DELAY_HINT[c.key] || 'Когда срабатывает правило'))}</p>
    <div class="delay-big" id="delayBig">${fmtDelay(sec)}</div>
    <div class="presets">${PRESETS.map((p) => `<button class="preset${p === sec ? ' on' : ''}" data-chip="${p}">${fmtDelay(p)}</button>`).join('')}</div>
    <div class="wheels">
      <div class="wheel-focus"></div>
      ${wheelCol('h', 719, Math.min(719, Math.floor(sec / 3600)), tr('ч'))}
      ${wheelCol('m', 59, Math.floor((sec % 3600) / 60), tr('мин'))}
      ${wheelCol('s', 59, sec % 60, tr('с'))}
    </div>
    <div class="sheet-foot"><button class="btn block" data-act="delay-ok">Готово</button></div>`;
  sheetBody.querySelectorAll('.wheel').forEach((w) => {
    w.scrollTop = Number(w.dataset.val) * WHEEL_ITEM;
    w._on = w.querySelector(`.wheel-item[data-val="${Number(w.dataset.val)}"]`);
    w.addEventListener('scroll', () => onWheel(w), { passive: true });
    w.addEventListener('keydown', (e) => onWheelKey(w, e));
  });
  S.delaySec = sec;
}

function readWheel(w) {
  const max = Number(w.dataset.max);
  return Math.max(0, Math.min(max, Math.round(w.scrollTop / WHEEL_ITEM)));
}

function markWheel(w) {
  const next = w.querySelector(`.wheel-item[data-val="${Number(w.dataset.val)}"]`);
  if (w._on === next) return;
  if (w._on) w._on.classList.remove('on');
  if (next) next.classList.add('on');
  w._on = next;
}

function onWheel(w) {
  const v = readWheel(w);
  if (v === Number(w.dataset.val)) return;
  w.dataset.val = v;
  markWheel(w);
  updateDelayBig();
}

function onWheelKey(w, e) {
  const step = e.key === 'ArrowDown' ? 1 : e.key === 'ArrowUp' ? -1 : 0;
  if (!step) return;
  e.preventDefault();
  const v = Math.max(0, Math.min(Number(w.dataset.max), Number(w.dataset.val) + step));
  w.scrollTo({ top: v * WHEEL_ITEM, behavior: 'smooth' });
}

function updateDelayBig() {
  const vals = {};
  sheetBody.querySelectorAll('.wheel').forEach((w) => {
    vals[w.dataset.unit] = Number(w.dataset.val);
  });
  const sec = (vals.h || 0) * 3600 + (vals.m || 0) * 60 + (vals.s || 0);
  S.delaySec = sec;
  const big = $('delayBig');
  if (big) big.textContent = fmtDelay(sec);
  sheetBody.querySelectorAll('[data-chip]').forEach((b) => {
    b.classList.toggle('on', Number(b.dataset.chip) === sec);
  });
}

function setWheels(sec) {
  sheetBody.querySelectorAll('.wheel').forEach((w) => {
    const v = w.dataset.unit === 'h'
      ? Math.min(719, Math.floor(sec / 3600))
      : w.dataset.unit === 'm'
        ? Math.floor((sec % 3600) / 60)
        : sec % 60;
    w.dataset.val = v;
    markWheel(w);
    w.scrollTop = v * WHEEL_ITEM;
  });
  updateDelayBig();
}

async function applyDelay() {
  const c = S.sheetCtx;
  if (!c || c.kind !== 'delay') return;
  const sec = Number(S.delaySec) || 0;
  if (sec === Number(c.sec)) {
    leaveSheet();
    return;
  }
  const cmd = c.scope === 'global'
    ? `cfg ${c.key}=${sec}`
    : c.scope === 'profile'
      ? `profilecfg ${c.key}=${sec}`
      : `appcfg ${c.pkg} ${c.key}=${sec}`;
  if (await run(cmd)) leaveSheet();
}

/* ---------------- confirmation ---------------- */

function confirmAction(o) {
  openSheet('confirm', o.pkg || null, Object.assign({ kind: 'confirm', back: o.pkg ? 'detail' : null }, o));
}

function renderConfirmSheet() {
  const c = S.sheetCtx;
  if (!c) return;
  sheetBody.innerHTML = `
    <div class="sheet-head">
      <h2 id="sheetTitle">${esc(c.title)}</h2>
      ${SHEET_CLOSE}
    </div>
    ${c.body || ''}
    ${c.text ? `<p class="confirm-text">${esc(c.text)}</p>` : ''}
    <div class="sheet-foot">
      <button class="btn outline" data-close>Отмена</button>
      <button class="btn${c.danger ? ' danger' : ''}" data-act="confirm-ok">${esc(c.ok || 'Готово')}</button>
    </div>`;
}

function askFreeze(pkg) {
  const app = findApp(pkg);
  if (!app) return;
  const m = modeInfo(app.effective_mode);
  const label = m.id === 'disable' ? 'Отключить' : m.id === 'suspend' ? 'Приостановить' : 'Остановить';
  confirmAction({
    pkg,
    title: label + ' приложение?',
    body: modeEffect(m, app),
    ok: label,
    act: async () => {
      const r = await api(`freeze ${pkg}`);
      if (!r.ok) {
        toast(r.error || 'Ошибка');
        return false;
      }
      await loadStatus(true);
      if (!r.changed) toast('Приложение уже выключено');
      else toast(m.id === 'soft' || m.id === 'hard' ? 'Остановлено' : 'Заморожено');
      return true;
    },
  });
}

function askRemove(pkg) {
  const app = findApp(pkg);
  if (!app) return;
  confirmAction({
    pkg,
    title: 'Удалить из списка?',
    text: tr('«{name}» останется в системе. Если модуль заморозил его, состояние восстановится.', { name: app.label }),
    ok: 'Удалить',
    danger: true,
    act: () => run(`remove ${pkg}`, 'Удалено'),
  });
}

function askApplyGlobal() {
  confirmAction({
    title: 'Применить общие правила?',
    text: 'Индивидуальные настройки всех приложений будут сброшены на общие.',
    ok: 'Применить',
    act: () => run('apply-global', 'Общие правила применены ко всем'),
  });
}

function askRestore() {
  const n = (S.status && S.status.frozen_total) || 0;
  confirmAction({
    title: 'Восстановить всё?',
    text: (n ? tr('Будет разморожено приложений: {n}. ', { n }) : '') + tr('Рабочий профиль будет включён, если его выключил модуль.'),
    ok: 'Восстановить',
    act: () => run('restore-all', 'Состояние восстановлено'),
  });
}

function askProfile() {
  const quiet = !!(S.status.profile && S.status.profile.quiet);
  confirmAction({
    title: quiet ? 'Включить рабочий профиль?' : 'Выключить рабочий профиль?',
    text: quiet
      ? 'Приложения профиля снова станут доступны.'
      : 'Приложения профиля перестанут работать. Включить можно здесь.',
    ok: quiet ? 'Включить' : 'Выключить',
    danger: !quiet,
    act: () => run(`profile ${quiet ? 'on' : 'off'}`, quiet ? 'Профиль включён' : 'Профиль выключен'),
  });
}

function renderDetailSheet() {
  const app = findApp(S.detail);
  if (!app) {
    sheetBody.innerHTML = `<div class="empty"><b>Приложение удалено из списка</b></div>`;
    return;
  }
  const quiet = !!(S.status.profile && S.status.profile.quiet);
  const rulesOn = app.custom;
  const exitOn = rulesOn ? app.exit.on : !!app.effective_exit;
  const exitDelay = rulesOn ? app.exit.delay : (app.effective_exit || 0);
  const screenOn = rulesOn ? app.screen.on : !!app.effective_screen;
  const screenDelay = rulesOn ? app.screen.delay : (app.effective_screen || 0);
  const unfreeze = rulesOn ? app.unfreeze : app.effective_unfreeze;
  const emode = app.effective_mode || 'suspend';
  const mi = modeInfo(emode);
  const freezeLabel = mi.id === 'disable' ? 'Отключить' : mi.id === 'suspend' ? 'Приостановить' : 'Остановить';
  // Выключено не модулем (пользователь, админ устройства): такое состояние не трогаем.
  const foreign = !app.frozen && (app.disabled || app.suspended);

  sheetBody.innerHTML = `
    <div class="sheet-head">
      <h2 id="sheetTitle">Приложение</h2>
      ${SHEET_CLOSE}
    </div>
    <div class="detail-head">
      ${iconHtml(app.icon, app.label)}
      <div style="min-width:0;flex:1">
        <div class="detail-name" data-no-i18n>${esc(app.label)}</div>
        <div class="detail-pkg" data-no-i18n>${esc(app.pkg)}</div>
      </div>
      ${stateChip(app)}
    </div>

    <div class="detail-actions">
      ${app.frozen
        ? `<button class="btn tonal" data-act="unfreeze" data-pkg="${esc(app.pkg)}"><svg class="i"><use href="#i-play"/></svg>Разморозить</button>`
        : `<button class="btn" data-act="freeze" data-pkg="${esc(app.pkg)}" ${app.installed && !quiet && !foreign ? '' : 'disabled'}><svg class="i"><use href="#${mi.icon}"/></svg>${freezeLabel}</button>`}
      <button class="btn danger" data-act="remove" data-pkg="${esc(app.pkg)}"><svg class="i"><use href="#i-trash"/></svg>Удалить</button>
    </div>
    ${quiet ? `<div class="notice warn"><svg class="i"><use href="#i-alert"/></svg>Профиль выключен. Операции с приложениями временно недоступны.</div>` : ''}
    ${foreign ? `<div class="notice warn"><svg class="i"><use href="#i-alert"/></svg>${tr('Выключено не модулем. Модуль это состояние не меняет.')}</div>` : ''}

    <div class="section-title" style="margin-left:4px">Правила</div>
    <div class="rules-card">
      <div class="row">
        <div class="row-text"><div class="row-title">Источник правил</div><div class="row-sub">Общие настройки или собственные — что-то одно</div></div>
      </div>
      <div class="segmented two">
        <button data-act="src" data-src="global" data-pkg="${esc(app.pkg)}" class="${app.custom ? '' : 'active'}"><svg class="i"><use href="#i-apps"/></svg>Общие</button>
        <button data-act="src" data-src="custom" data-pkg="${esc(app.pkg)}" class="${app.custom ? 'active' : ''}"><svg class="i"><use href="#i-settings"/></svg>Свои</button>
      </div>
      ${switchRow('Автоматизация', app.auto ? 'Правила применяются к приложению' : 'Правила временно не применяются', 'app', app.pkg, 'auto', !!app.auto)}
      ${app.custom
        ? modeRow('app', app.pkg, app.mode) +
          ruleBlock('Остановка после выхода', 'Когда приложение уходит в фон', 'app', app.pkg, 'exit', exitOn, exitDelay) +
          ruleBlock('Остановка после экрана', 'Когда гаснет экран', 'app', app.pkg, 'screen', screenOn, screenDelay) +
          switchRow('Разморозка при разблокировке', 'Возвращать после снятия блокировки', 'app', app.pkg, 'unfreeze', !!unfreeze) +
          `<div class="notice"><svg class="i"><use href="#i-info"/></svg>Можно включить только одно правило: после выхода или после экрана.</div>`
        : `<div class="notice"><svg class="i"><use href="#i-info"/></svg>${tr('Сейчас: {mode} и общие правила. Выберите «Свои», чтобы настроить приложение отдельно.', { mode: esc(modeLabel(mi)) })}</div>`}
    </div>
    <p class="foot-note">Данные приложения сохраняются при остановке</p>`;
}

function renderAddSheet() {
  sheetBody.innerHTML = `
    <div class="sheet-head">
      <h2 id="sheetTitle">Приложения профиля</h2>
      <button class="icon-btn" data-close aria-label="Закрыть"><svg class="i"><use href="#i-close"/></svg></button>
    </div>
    <p class="row-sub" style="margin:-4px 4px 12px">Отметьте приложения, которыми управляет модуль</p>
    <div class="search">
      <svg class="i"><use href="#i-search"/></svg>
      <input id="pickSearch" type="search" placeholder="Поиск по названию или пакету" value="${esc(S.search)}" autocomplete="off">
    </div>
    <div class="pick-list" id="pickList"></div>
    <div class="sheet-foot">
      <button class="btn block" id="addBtn" data-act="apply" ${S.available ? '' : 'disabled'}>${tr('Применить')}${S.available ? ' · ' + S.pickSel.size : ''}</button>
    </div>`;
  renderPickList(S.search);
}

/* ---------------- profile picker ---------------- */

function renderProfileSheet() {
  const st = S.status || {};
  const cur = (st.profile && st.profile.role) || '';
  const rows = (st.profiles || []).map((p) => {
    const isWork = p.role === 'work';
    const title = isWork ? tr('Рабочий профиль') : tr('Основной профиль');
    const sub = p.available
      ? `${tr('Пользователь')} ${p.id} · ${isWork ? (p.quiet ? tr('выключен') : tr('включён')) : tr('неактивен')}`
      : tr('Не найден');
    return `<button class="mode-card${p.role === cur ? ' on' : ''}" data-pick-profile="${p.role}" ${p.available ? '' : 'disabled'}>
      <span class="mode-card-icon"><svg class="i"><use href="#${isWork ? 'i-work' : 'i-home'}"/></svg></span>
      <span class="mode-card-text"><span class="mode-card-title">${esc(title)}</span><span class="mode-card-tag">${esc(sub)}</span></span>
    </button>`;
  }).join('');
  sheetBody.innerHTML = `
    <div class="sheet-head">
      <h2 id="sheetTitle">${tr('Профиль')}</h2>
      ${SHEET_CLOSE}
    </div>
    <p class="sheet-lead">${tr('Выберите профиль для управления.')}</p>
    <div class="mode-grid">${rows}</div>`;
}

/* ---------------- export / import ---------------- */

const hex = (s) => Array.from(new TextEncoder().encode(s), (b) => b.toString(16).padStart(2, '0')).join('');

async function openExport() {
  const r = await api('export');
  if (!r.ok) {
    toast(r.error || 'Ошибка');
    return;
  }
  S.json = r.json || '';
  openSheet('export');
}

function renderExportSheet() {
  sheetBody.innerHTML = `
    <div class="sheet-head">
      <h2 id="sheetTitle">Экспорт</h2>
      ${SHEET_CLOSE}
    </div>
    <p class="sheet-lead">Скопируйте текст и сохраните его как файл JSON.</p>
    <textarea class="json-box" id="jsonBox" readonly spellcheck="false">${esc(S.json)}</textarea>
    <div class="sheet-foot">
      <button class="btn tonal" data-act="copy">Скопировать</button>
      <button class="btn" data-close>Готово</button>
    </div>`;
}

function renderImportSheet() {
  sheetBody.innerHTML = `
    <div class="sheet-head">
      <h2 id="sheetTitle">Импорт</h2>
      ${SHEET_CLOSE}
    </div>
    <p class="sheet-lead">Вставьте JSON в поле ниже.</p>
    <textarea class="json-box" id="jsonBox" spellcheck="false" autocapitalize="off"></textarea>
    <div class="notice"><svg class="i"><use href="#i-info"/></svg>Текущие настройки будут заменены. Заморозка приложений не переносится.</div>
    <div class="sheet-foot">
      <button class="btn outline" data-close>Отмена</button>
      <button class="btn" data-act="import-apply">Импортировать</button>
    </div>`;
}

async function copyJson() {
  const box = $('jsonBox');
  if (!box) return;
  box.select();
  let ok = false;
  try {
    ok = document.execCommand('copy');
  } catch (e) {}
  if (!ok) {
    try {
      await navigator.clipboard.writeText(box.value);
      ok = true;
    } catch (e) {}
  }
  toast(ok ? 'Скопировано' : 'Скопируйте текст вручную');
}

async function importJson() {
  const box = $('jsonBox');
  const text = box ? box.value.trim() : '';
  if (!text) {
    toast('Пусто');
    return;
  }
  const data = hex(text);
  if (data.length > 100000) {
    toast('Файл слишком большой');
    return;
  }
  if (await run(`import ${data}`, 'Настройки импортированы')) closeSheet();
}

/* ---------------- actions ---------------- */

async function onApply() {
  if (!S.available) {
    toast('Список ещё загружается');
    return;
  }
  const avail = new Set(S.available.map((a) => a.pkg));
  const current = new Set((S.status.apps || []).map((a) => a.pkg));
  const add = Array.from(S.pickSel).filter((p) => !current.has(p));
  const rem = Array.from(current).filter((p) => avail.has(p) && !S.pickSel.has(p));
  if (!add.length && !rem.length) {
    closeSheet();
    return;
  }
  if (rem.length) {
    const r = await api(`remove ${rem.join(' ')}`);
    if (!r.ok) {
      toast(r.error || 'Ошибка');
      await loadStatus(true);
      return;
    }
  }
  if (add.length) {
    const r = await api(`add ${add.join(' ')}`);
    if (!r.ok) {
      toast(r.error || 'Ошибка');
      await loadStatus(true);
      return;
    }
  }
  closeSheet();
  await loadStatus(true);
  toast('Список обновлён');
}

async function restoreStopped() {
  const r = await api('restore-apps');
  if (!r.ok) {
    toast(r.error || 'Ошибка');
    return;
  }
  await loadStatus(true);
  toast(r.restored ? tr('Восстановлено приложений: {n}', { n: r.restored }) : tr('Нет приложений для включения'));
}

async function toggleTheme(mode) {
  const r = await api(`cfg theme=${mode}`);
  if (!r.ok) {
    toast(r.error || 'Ошибка');
    return;
  }
  applyTheme(mode, true);
  if (S.status) S.status.config.theme = mode;
  renderSettings();
  render();
}

function bindEvents() {
  document.addEventListener('click', async (e) => {
    if (e.target.closest('[data-close-all]')) {
      closeSheet();
      return;
    }
    const closer = e.target.closest('[data-close]');
    if (closer) {
      leaveSheet();
      return;
    }
    const pp = e.target.closest('[data-pick-profile]');
    if (pp) {
      if (pp.disabled) return;
      const role = pp.dataset.pickProfile;
      const cur = (S.status && S.status.profile && S.status.profile.role) || '';
      if (role === cur) {
        closeSheet();
        return;
      }
      if (await run(`cfg profile=${role}`, 'Профиль сменён')) closeSheet();
      return;
    }
    const pm = e.target.closest('[data-pick-mode]');
    if (pm) {
      const c = S.sheetCtx;
      if (c && c.kind === 'mode') {
        c.sel = pm.dataset.pickMode;
        paintMode();
      }
      return;
    }
    const wi = e.target.closest('.wheel-item');
    if (wi) {
      const w = wi.closest('.wheel');
      if (w) w.scrollTop = Number(wi.dataset.val) * WHEEL_ITEM;
      return;
    }
    const chip = e.target.closest('[data-chip]');
    if (chip) {
      setWheels(Number(chip.dataset.chip));
      return;
    }
    const tab = e.target.closest('[data-tab]');
    if (tab) {
      S.tab = tab.dataset.tab;
      renderNav();
      if (S.tab === 'settings') {
        renderSettings();
        applyLangDom(document.body);
      }
      return;
    }
    const pick = e.target.closest('[data-pick]');
    if (pick) {
      const pkg = pick.dataset.pick;
      if (!S.available) return;
      if (S.pickSel.has(pkg)) S.pickSel.delete(pkg);
      else S.pickSel.add(pkg);
      pick.classList.toggle('selected', S.pickSel.has(pkg));
      const btn = $('addBtn');
      if (btn) btn.textContent = tr('Применить') + ' · ' + S.pickSel.size;
      return;
    }
    const act = e.target.closest('[data-act]');
    if (!act) return;
    const a = act.dataset.act;
    const pkg = act.dataset.pkg;
    if (a === 'detail') {
      openSheet('detail', pkg);
    } else if (a === 'edit') {
      openSheet('add');
    } else if (a === 'apply') {
      await onApply();
    } else if (a === 'mode') {
      openMode(act.dataset.scope, pkg);
    } else if (a === 'mode-apply') {
      await applyMode();
    } else if (a === 'delay') {
      openDelay(act.dataset.scope, pkg, act.dataset.key, act.dataset.sec);
    } else if (a === 'delay-ok') {
      await applyDelay();
    } else if (a === 'back') {
      leaveSheet();
    } else if (a === 'src') {
      const app = findApp(pkg);
      if (!app) return;
      const custom = act.dataset.src === 'custom';
      if (custom === !!app.custom) return;
      await run(`appcfg ${pkg} custom=${custom ? 1 : 0}`, custom ? 'Правила: свои' : 'Правила: общие');
    } else if (a === 'freeze') {
      askFreeze(pkg);
    } else if (a === 'unfreeze') {
      await run(`unfreeze ${pkg}`, 'Разморожено');
    } else if (a === 'remove') {
      askRemove(pkg);
    } else if (a === 'apply-global') {
      askApplyGlobal();
    } else if (a === 'restore-stopped') {
      await restoreStopped();
    } else if (a === 'profile-toggle') {
      askProfile();
    } else if (a === 'restart') {
      await run('restart', 'Демон перезапущен');
    } else if (a === 'restore-all') {
      askRestore();
    } else if (a === 'confirm-ok') {
      const c = S.sheetCtx;
      if (!c || typeof c.act !== 'function') return;
      act.disabled = true;
      let ok = false;
      try {
        ok = await c.act();
      } catch (err) {
        toast(String(err));
      }
      if (ok === false) act.disabled = false;
      else leaveSheet();
    } else if (a === 'profile-pick') {
      openSheet('profile');
    } else if (a === 'diag') {
      const d = await api('diag');
      if (d.ok) {
        S.diag = d;
        const pre = $('diagLog');
        if (pre) pre.textContent = d.log || tr('Журнал пуст');
      } else {
        toast(d.error || 'Ошибка диагностики');
      }
    } else if (a === 'theme') {
      await toggleTheme(act.dataset.mode);
    } else if (a === 'export') {
      await openExport();
    } else if (a === 'import') {
      openSheet('import');
    } else if (a === 'copy') {
      await copyJson();
    } else if (a === 'import-apply') {
      await importJson();
    }
  });

  document.addEventListener('change', async (e) => {
    const t = e.target;
    if (t.id === 'masterSwitch') {
      await run(`cfg enabled=${t.checked ? 1 : 0}`, t.checked ? 'Автоматизация включена' : 'Автоматизация выключена');
      return;
    }
    if (t.matches('[data-toggle]')) {
      const scope = t.dataset.scope;
      const pkg = t.dataset.pkg;
      const key = t.dataset.key;
      const val = t.checked ? 1 : 0;
      let cmd = '';
      if (scope === 'global') {
        if (key === 'exit_on' && t.checked) cmd = 'cfg exit_on=1 screen_on=0';
        else if (key === 'screen_on' && t.checked) cmd = 'cfg screen_on=1 exit_on=0';
        else cmd = `cfg ${key}=${val}`;
      } else if (scope === 'profile') {
        if (key === 'inactive_on' && t.checked) cmd = 'profilecfg inactive_on=1 screen_on=0';
        else if (key === 'screen_on' && t.checked) cmd = 'profilecfg screen_on=1 inactive_on=0';
        else cmd = `profilecfg ${key}=${val}`;
      } else {
        if (key === 'exit_on' && t.checked) cmd = `appcfg ${pkg} exit_on=1 screen_on=0`;
        else if (key === 'screen_on' && t.checked) cmd = `appcfg ${pkg} screen_on=1 exit_on=0`;
        else cmd = `appcfg ${pkg} ${key}=${val}`;
      }
      await run(cmd);
      return;
    }
    if (t.id === 'pickSearch') {
      S.search = t.value;
      const list = $('pickList');
      if (!list || !S.available) return;
      renderPickList(t.value);
    }
  });

  document.addEventListener('input', (e) => {
    if (e.target.id === 'pickSearch') {
      S.search = e.target.value;
      renderPickList(e.target.value);
    }
  });

  document.addEventListener('error', (e) => {
    if (e.target && e.target.tagName === 'IMG') e.target.style.display = 'none';
  }, true);

  document.addEventListener('visibilitychange', () => {
    if (!document.hidden) loadStatus(true);
  });

  window.matchMedia('(prefers-color-scheme: dark)').addEventListener('change', () => {
    if ((S.status && S.status.config.theme) === 'auto') applyTheme('auto');
  });

  window.addEventListener('languagechange', () => {
    if (!S.status || (S.status.config.lang || 'auto') !== 'auto') return;
    applyLangFromConfig();
    applyStaticLang();
    render();
  });
}

function renderPickList(q) {
  const list = $('pickList');
  if (!list) return;
  const btn = $('addBtn');
  if (btn && S.available) {
    btn.disabled = false;
    btn.textContent = tr('Применить') + ' · ' + S.pickSel.size;
  }
  if (!S.available) {
    list.innerHTML = `<div class="empty"><div class="spinner" style="margin:6px auto 12px"></div><p>${tr('Загрузка приложений…')}</p></div>`;
    applyLangDom(list);
    return;
  }
  q = String(q || '').trim().toLowerCase();
  const filtered = S.available.filter((a) => !q || a.label.toLowerCase().includes(q) || a.pkg.toLowerCase().includes(q));
  if (!filtered.length) {
    list.innerHTML = `<div class="empty"><b>${tr('Ничего не найдено')}</b><p>${tr('Измените запрос.')}</p></div>`;
    applyLangDom(list);
    return;
  }
  list.innerHTML = filtered.map((a) => {
    const sel = S.pickSel.has(a.pkg);
    return `<div class="pick ${sel ? 'selected' : ''}" data-pick="${esc(a.pkg)}">
      ${iconHtml(a.icon, a.label)}
      <div class="app-info">
        <div class="app-name" data-no-i18n>${esc(a.label)}</div>
        <div class="app-pkg" data-no-i18n>${esc(a.pkg)}</div>
      </div>
      <span class="check"><svg class="i"><use href="#i-check"/></svg></span>
    </div>`;
  }).join('');
  applyLangDom(list);
}

/* ---------------- boot ---------------- */

async function boot() {
  try {
    applyTheme('auto');
    LANG = detectLang();
    applyStaticLang();
    if (!HAS_KSU) {
      const b = $('boot');
      b.classList.add('error');
      b.innerHTML = '<b style="color:var(--text);font-size:16px">' + tr('WebUI недоступен') + '</b><p>' + tr('Откройте интерфейс через менеджер root (KernelSU / OriginSU) в разделе модуля.') + '</p>';
      return;
    }
    const slow = setTimeout(() => {
      if (!S.status) {
        const b = $('boot');
        if (b) {
          b.classList.add('error');
          b.innerHTML = '<b style="color:var(--text);font-size:16px">' + tr('Демон не отвечает') + '</b><p>' + tr('Проверьте модуль и нажмите «Перезапустить» в настройках после загрузки.') + '</p>';
        }
      }
    }, 8000);
    await loadStatus();
    clearTimeout(slow);
    loadAvailable().catch(() => {});
    ensureIcons().then(() => loadAvailable()).catch(() => {});
    setInterval(() => {
      if (!document.hidden && !S.sheet && S.tab !== 'settings') loadStatus(true);
    }, 12000);
  } catch (e) {
    const b = $('boot');
    b.classList.add('error');
    b.innerHTML = '<b style="color:var(--text)">' + tr('Ошибка запуска') + '</b><p>' + esc(String(e)) + '</p>';
  }
}

bindEvents();
boot();
