// Bastion web UI – bootstrap, login, navigation and routing.
import { $, h, api, icon, state, formData, closeModal, modalOpen, connectEvents, disconnectEvents, clearPageListeners } from './lib.js';
import { pageDashboard, pageAgents, pageAgent, pageVM, pageSnapshot } from './pages-machines.js';
import { pagePlans, pagePlanEdit, pageStorages, pageJobs, pageJob } from './pages-backup.js';
import { pageRollout, pageRescue, pageSettings } from './pages-admin.js';
import { pageRestores } from './restores.js';
import { pageAcronis } from './acronis.js';
import { pageBackups } from './backups.js';

const nav = [
  ['Übersicht', [['', 'home', 'Dashboard'], ['agents', 'monitor', 'Maschinen'], ['backups', 'hdd', 'Backups'], ['jobs', 'list', 'Aufträge'], ['restores', 'restore', 'Wiederherstellungen']]],
  ['Sicherung', [['plans', 'calendar', 'Backup-Pläne'], ['storages', 'db', 'Speicherorte']]],
  ['Verwaltung', [['rollout', 'send', 'Agent-Verteilung'], ['rescue', 'life', 'Rettungssysteme'], ['acronis', 'download', 'Acronis-Import'], ['settings', 'gear', 'Einstellungen']]],
];

const routes = [
  [/^#?\/?$/, pageDashboard], [/^#\/agents$/, pageAgents], [/^#\/agents\/(\w+)$/, pageAgent], [/^#\/agents\/(\w+)\/vms\/([^/?]+)$/, pageVM],
  [/^#\/snapshots\/([\w-]+)(?:\?vol=(.*))?$/, pageSnapshot], [/^#\/plans$/, pagePlans], [/^#\/plans\/(new|\d+)$/, pagePlanEdit],
  [/^#\/storages$/, pageStorages], [/^#\/jobs(?:\?(.*))?$/, pageJobs], [/^#\/jobs\/(\d+)$/, pageJob], [/^#\/restores(?:\?(.*))?$/, pageRestores], [/^#\/backups(?:\?(.*))?$/, pageBackups],
  [/^#\/rollout$/, pageRollout], [/^#\/acronis$/, pageAcronis], [/^#\/rescue$/, pageRescue], [/^#\/settings$/, pageSettings],
];

// ---------- theme ----------
function applyTheme(t) {
  const dark = t ? t === 'dark' : matchMedia('(prefers-color-scheme: dark)').matches;
  document.documentElement.dataset.theme = dark ? 'dark' : 'light';
  $('#theme-btn').title = dark ? 'Hellen Modus verwenden' : 'Dunklen Modus verwenden';
  $('#theme-btn').replaceChildren(icon(dark ? 'sun' : 'moon'));
}
$('#theme-btn').addEventListener('click', () => {
  const cur = document.documentElement.dataset.theme || (matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light');
  const next = cur === 'dark' ? 'light' : 'dark';
  try { localStorage.setItem('bastion-theme', next); } catch { /* private mode */ }
  applyTheme(next);
});
try { applyTheme(localStorage.getItem('bastion-theme')); } catch { applyTheme(null); }

$('#logout').append(icon('logout'));
$('#menu-btn').replaceChildren(icon('menu'));
function toggleMenu(open) {
  $('#sidebar').classList.toggle('open', open);
  $('#menu-btn').setAttribute('aria-expanded', String(open));
  $('.main-wrap').inert = open;
  if (open) $('#nav a.active')?.focus();
}
$('#menu-btn').addEventListener('click', () => toggleMenu(!$('#sidebar').classList.contains('open')));
matchMedia('(max-width: 1080px)').addEventListener('change', () => toggleMenu(false));
$('#shade').addEventListener('click', () => toggleMenu(false));
$('#nav').addEventListener('click', () => toggleMenu(false));
$('#modal').addEventListener('click', (e) => { if (e.target.id === 'modal') closeModal(); });
document.addEventListener('keydown', (e) => {
  if (e.key !== 'Escape') return;
  if (modalOpen()) closeModal();
  else if ($('#sidebar').classList.contains('open')) { toggleMenu(false); $('#menu-btn').focus(); }
});

// ---------- login ----------
function showLogin() {
  seq++;
  clearPageListeners();
  disconnectEvents();
  closeModal();
  toggleMenu(false);
  state.me = null;
  $('#main').replaceChildren();
  $('#modal-box').replaceChildren();
  $('#app').classList.add('hidden');
  $('#login').classList.remove('hidden');
  setTimeout(() => $('#login-form [name=name]').focus(), 50);
}
window.addEventListener('bastion-logout', showLogin);

$('#login-form').addEventListener('submit', async (e) => {
  e.preventDefault();
  const d = formData(e.target);
  try {
    await api('POST', '/api/login', { name: d.name, password: d.password });
    $('#login-error').textContent = '';
    e.target.reset();
    start();
  } catch (err) { $('#login-error').textContent = err.message; }
});
$('#logout').addEventListener('click', async () => { await api('POST', '/api/logout'); showLogin(); });

async function start() {
  try { state.me = await api('GET', '/api/me'); } catch { return; }
  $('#login').classList.add('hidden');
  $('#app').classList.remove('hidden');
  $('#nav').replaceChildren(...nav.map(([label, items]) =>
    h('div', { class: 'nav-group' }, h('div', { class: 'nav-label' }, label),
      items.map(([k, ic, t]) => h('a', { href: '#/' + k, 'data-nav': k }, icon(ic), h('span', {}, t))))));
  $('#me').replaceChildren(h('b', {}, state.me.name), h('span', {}, ` · ${state.me.role} · v${state.me.version}`));
  connectEvents();
  route();
}

// ---------- routing ----------
let seq = 0;
async function route(keepScroll) {
  if (!state.me) return;
  const hash = location.hash || '#/';
  const my = ++seq;
  clearPageListeners();
  toggleMenu(false);
  let active = '';
  // a backup belongs to the "Maschinen" section
  const section = hash.startsWith('#/snapshots') ? 'agents' : (hash.match(/^#\/(\w+)/) || [, ''])[1];
  for (const a of document.querySelectorAll('[data-nav]')) {
    const isActive = a.dataset.nav === section;
    a.classList.toggle('active', isActive);
    if (isActive) {
      active = a.textContent;
      a.setAttribute('aria-current', 'page');
    } else a.removeAttribute('aria-current');
  }
  const group = nav.find(([, items]) => items.some(([k]) => k === section));
  $('#crumb').replaceChildren(group ? group[0] : 'Bastion', h('span', {}, '/'),
    h('a', { href: '#/' + (group ? section : '') }, active || 'Übersicht'));
  document.title = (active || 'Übersicht') + ' · Bastion Backup';
  for (const [re, fn] of routes) {
    const m = hash.match(re);
    if (!m) continue;
    try {
      const el = await fn(...m.slice(1));
      if (my !== seq || !el) return;
      const y = window.scrollY;
      $('#main').replaceChildren(el);
      if (keepScroll) window.scrollTo(0, y); else window.scrollTo(0, 0);
    } catch (e) {
      if (my === seq) $('#main').replaceChildren(h('div', { class: 'callout bad' }, icon('alert'), h('span', {}, e.message)));
    }
    return;
  }
  $('#main').replaceChildren(h('div', { class: 'empty' }, 'Seite nicht gefunden'));
}
window.addEventListener('hashchange', () => route());
window.addEventListener('bastion-refresh', () => { if (!modalOpen()) route(true); });

start().catch(showLogin);
