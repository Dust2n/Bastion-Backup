// Bastion web UI – bootstrap, login, navigation and routing.
import { $, h, api, icon, jobText, state, formData, closeModal, modalOpen, connectEvents, disconnectEvents, clearPageListeners } from './lib.js';
import { pageDashboard, pageAgents, pageAgent, pageVM, pageSnapshot } from './pages-machines.js';
import { pagePlans, pagePlanEdit, pageStorages, pageJobs, pageJob } from './pages-backup.js';
import { pageRollout, pageRescue, pageSettings } from './pages-admin.js';
import { pageRestores } from './restores.js';
import { pageAcronis } from './acronis.js';
import { pageBackups } from './backups.js';

const nav = [
  ['Übersicht', [['', 'home', 'Übersicht'], ['agents', 'monitor', 'Maschinen'], ['backups', 'hdd', 'Backups'], ['jobs', 'list', 'Aufträge'], ['restores', 'restore', 'Wiederherstellungen']]],
  ['Sicherung', [['plans', 'calendar', 'Backup-Pläne'], ['storages', 'db', 'Speicherorte']]],
  ['Verwaltung', [['rollout', 'send', 'Agent-Verteilung'], ['rescue', 'life', 'Rettungssysteme'], ['acronis', 'download', 'Acronis-Import'], ['settings', 'gear', 'Einstellungen']]],
];

const routes = [
  [/^#?\/?$/, pageDashboard], [/^#\/agents(?:\?(.*))?$/, pageAgents], [/^#\/agents\/(\w+)$/, pageAgent], [/^#\/agents\/(\w+)\/vms\/([^/?]+)$/, pageVM],
  [/^#\/snapshots\/([\w-]+)(?:\?vol=(.*))?$/, pageSnapshot], [/^#\/plans$/, pagePlans], [/^#\/plans\/(new|\d+)$/, pagePlanEdit],
  [/^#\/storages$/, pageStorages], [/^#\/jobs(?:\?(.*))?$/, pageJobs], [/^#\/jobs\/(\d+)$/, pageJob], [/^#\/restores(?:\?(.*))?$/, pageRestores], [/^#\/backups(?:\?(.*))?$/, pageBackups],
  [/^#\/rollout$/, pageRollout], [/^#\/acronis$/, pageAcronis], [/^#\/rescue$/, pageRescue], [/^#\/settings$/, pageSettings],
];

// ---------- theme ----------
function applyTheme(t) {
  const dark = t === 'dark';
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

// Search is scoped to the current session and loads its index on demand.
const query = h('input', { type: 'search', placeholder: 'Maschinen, Aufträge oder Speicherorte suchen …', 'aria-label': 'Globale Suche' });
const results = h('div', { class: 'search-results', hidden: true });
const search = h('div', { class: 'global-search' }, icon('search'), query, results);
$('#crumb').replaceChildren(search);
$('.brand .logo').replaceWith(icon('shield'));
let searchTimer, index;
function dismissSearch() {
  clearTimeout(searchTimer);
  query.value = '';
  results.hidden = true;
  results.replaceChildren();
  index = null;
}
async function searchItems() {
  const [agents, stores, jobs] = await Promise.all(['/api/agents', '/api/storages', '/api/jobs?status=all&limit=100'].map(path => api('GET', path)));
  const items = nav.flatMap(([, links]) => links);
  for (const a of agents) {
    const path = 'agents/' + a.id;
    items.push([path, 'monitor', a.hostname || a.id, (a.ips || []).join(' ')]);
    for (const v of a.vms || []) items.push([path + '/vms/' + encodeURIComponent(v.id), 'vm', v.name || v.id, a.hostname]);
  }
  for (const s of stores) items.push(['storages', 'db', s.name]);
  for (const j of jobs) items.push(['jobs/' + j.id, 'list', '#' + j.id + ' · ' + (j.plan_name || jobText[j.type] || j.type), j.hostname]);
  return items;
}
query.addEventListener('input', () => {
  clearTimeout(searchTimer);
  const term = query.value.trim().toLowerCase();
  results.hidden = true;
  if (!term) return;
  searchTimer = setTimeout(async () => {
    const pending = index ||= searchItems();
    const items = await pending.catch(() => null);
    if (pending !== index || term !== query.value.trim().toLowerCase()) return;
    if (!items) index = null;
    const matches = (items || []).filter(([, , label, extra]) => [label, extra].join(' ').toLowerCase().includes(term));
    results.replaceChildren(...matches.slice(0, 10).map(([path, ic, label, extra]) =>
      h('a', { href: '#/' + path }, icon(ic), label, h('small', {}, extra))));
    if (!matches.length) results.append(items ? 'Keine Treffer' : 'Suche nicht verfügbar');
    results.hidden = false;
  }, 160);
});
search.addEventListener('keydown', e => {
  if (e.key === 'Escape') { dismissSearch(); query.focus(); }
  if (results.hidden) return;
  if (e.key === 'Enter' && e.target === query) results.querySelector('a')?.click();
  if (['ArrowDown', 'ArrowUp'].includes(e.key)) {
    e.preventDefault();
    const links = [query, ...results.children];
    links[(links.indexOf(e.target) + (e.key === 'ArrowDown' ? 1 : -1) + links.length) % links.length].focus();
  }
});
results.addEventListener('click', () => setTimeout(dismissSearch));
document.addEventListener('pointerdown', e => { if (!search.contains(e.target)) dismissSearch(); });
search.addEventListener('focusout', e => { if (e.relatedTarget && !search.contains(e.relatedTarget)) dismissSearch(); });

// ---------- login ----------
function showLogin() {
  seq++;
  clearPageListeners();
  disconnectEvents();
  closeModal();
  toggleMenu(false);
  dismissSearch();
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
      items.map(([k, ic, t]) => h('a', { href: '#/' + k, 'data-nav': k }, icon('nav-' + ic), h('span', {}, t))))));
  $('#me').replaceChildren(icon('profile'), h('div', {}, h('b', {}, state.me.name), h('small', {}, state.me.role + ' · v' + state.me.version)), $('#logout'));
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
  if (!keepScroll) dismissSearch();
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
