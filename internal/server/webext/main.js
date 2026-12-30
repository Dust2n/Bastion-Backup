// Hängt die Seiten aus diesem Ordner in die Weboberfläche ein: als weitere
// Reiter und im Dialog „System hinzufügen“.
// Die Oberfläche selbst bleibt unverändert, ihr Aufbau ist der einzige
// Berührungspunkt: section.panel.list > h2 + .tabs.
import { h, api, icon } from './ui.js';
import { route } from './logic.js';
import { testsPage } from './tests.js';
import { acronisPage } from './acronis.js';
import { rolloutPage } from './rollout.js';
import { rescuePage } from './rescue.js';

const pages = {
  Backups: { Tests: testsPage, 'Acronis-Import': acronisPage },
  Verwaltung: { 'Agent-Verteilung': rolloutPage, Rettungssysteme: rescuePage },
};

let admin;      // undefined: noch nicht gefragt
let mounted;    // { key, section, el, stop }

async function askRole() {
  admin = false;
  try { admin = ['admin', 'super'].includes((await api('me')).role); } catch { admin = undefined; return; }
  sync();
}

function unmount() {
  if (!mounted) return;
  mounted.stop();
  mounted.el.remove();
  delete mounted.section.dataset.ext;
  mounted = undefined;
}

function mount(section, page, tab) {
  const key = page + '/' + tab;
  if (mounted?.key === key && mounted.section === section && mounted.el.isConnected) return;
  unmount();
  const stops = [];
  let events;
  const ctx = {
    onStop: (fn) => stops.push(fn),
    // Meldungen des Servers zu Aufträgen, Verteilung und neuen Agents
    on: (types, fn) => {
      events ??= new EventSource('/api/events');
      let timer;
      events.addEventListener('message', (m) => {
        try {
          const ev = JSON.parse(m.data);
          if (!types.includes(ev.type)) return;
          clearTimeout(timer);
          timer = setTimeout(() => { if (el.isConnected) fn(ev.data); }, 500);
        } catch { /* keine JSON-Meldung */ }
      });
    },
  };
  const el = h('div', { class: 'ext scroll blocks', role: 'tabpanel', 'aria-label': tab });
  section.dataset.ext = '';
  section.append(el);
  mounted = { key, section, el, stop: () => { events?.close(); stops.forEach((fn) => fn()); } };
  pages[page][tab](el, ctx).catch((e) => el.replaceChildren(h('p', { role: 'alert' }, e.message)));
}

function syncTabs(section, page, active) {
  const bar = section.querySelector(':scope > .tabs');
  if (!bar) return;
  for (const name of Object.keys(pages[page])) {
    let b = bar.querySelector(`[data-tab="${name}"]`);
    if (!b) {
      b = h('button', { type: 'button', role: 'tab', 'data-tab': name, onclick: () => { location.hash = '#' + encodeURIComponent(page) + '/' + encodeURIComponent(name); } }, name);
      bar.append(b);
    }
    const on = String(name === active);
    if (b.getAttribute('aria-selected') !== on) b.setAttribute('aria-selected', on);
  }
  // Die Oberfläche hält bei einer Seite von hier ihren ersten Reiter für
  // gewählt. Beim Zurückwechseln setzt sie ihn nicht neu, sie kennt ihn ja so.
  const own = '[role=tab]:not([data-tab])';
  const chosen = bar.querySelector(own + '[aria-selected=true]');
  const before = bar.querySelector(own + '[data-before]');
  if (active) {
    if (!chosen) return;
    before?.removeAttribute('data-before');
    chosen.setAttribute('data-before', '');
    chosen.setAttribute('aria-selected', 'false');
  } else if (before) {
    before.removeAttribute('data-before');
    if (!chosen) before.setAttribute('aria-selected', 'true');
  }
}

function sync() {
  const section = document.querySelector('main > section.panel.list');
  if (!section) { unmount(); if (!document.querySelector('main')) admin = undefined; return; }
  if (admin === undefined) { askRole(); return; }
  if (!admin) return;

  // Die Seite steht im Menü. Der Hash kann schon weiter sein als die Anzeige.
  const page = document.querySelector('nav [aria-current]')?.textContent.trim();
  const at = route(location.hash);
  if (pages[page]) {
    const active = at.page === page && Object.hasOwn(pages[page], at.tab) ? at.tab : '';
    syncTabs(section, page, active);
    if (active) mount(section, page, active); else unmount();
  } else unmount();

  // Rettungsmedien stehen im eigenen Reiter und nicht ein zweites Mal hier.
  if (page === 'Verwaltung' && at.tab === 'Updates und Wartung') {
    for (const t of section.querySelectorAll('.block > h3')) {
      if (t.textContent === 'Rettungsmedien' && !t.closest('.ext') && !t.parentNode.hidden) t.parentNode.hidden = true;
    }
  }
}

function syncDialog() {
  const choices = admin && document.querySelector('dialog.add-system .choices');
  if (!choices || choices.querySelector('.ext-push')) return;
  choices.append(h('button', { type: 'button', class: 'ext-push', onclick: () => {
    choices.closest('dialog').querySelector('h2 button')?.click();
    location.hash = '#Verwaltung/Agent-Verteilung';
  } }, icon('send'), h('strong', {}, 'Mehrere Systeme'), h('small', {}, 'Agent über WinRM oder SSH verteilen')));
}

let queued = false;
const schedule = () => {
  if (queued) return;
  queued = true;
  requestAnimationFrame(() => { queued = false; sync(); syncDialog(); });
};
new MutationObserver(schedule).observe(document.body, { childList: true, subtree: true, attributes: true, attributeFilter: ['aria-current'] });
addEventListener('hashchange', schedule);
schedule();
