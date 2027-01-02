// Bausteine im Aussehen der Weboberfläche. Die Klassen stammen aus deren
// Stylesheet. DOM entsteht nur über h(), Daten werden nie als HTML gelesen.

export function h(tag, attrs, ...children) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v === undefined || v === null || v === false || k === 'value') continue;
    if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else if (k === 'class') el.className = v;
    else if (k === 'checked') el.checked = true;
    else el.setAttribute(k, v === true ? '' : v);
  }
  for (const c of children.flat(Infinity)) {
    if (c === null || c === undefined || c === false) continue;
    el.append(c instanceof Node ? c : document.createTextNode(String(c)));
  }
  if (attrs?.value !== undefined && attrs.value !== null) {
    if (tag === 'option') el.setAttribute('value', attrs.value); else el.value = attrs.value;
  }
  return el;
}

const paths = {
  info: '<circle cx="12" cy="12" r="10"/><path d="M12 16v-4M12 8h.01"/>',
  alert: '<path d="m21.73 18-8-14a2 2 0 0 0-3.48 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3M12 9v4M12 17h.01"/>',
  x: '<path d="M18 6 6 18M6 6l12 12"/>',
  send: '<path d="M22 2 11 13M22 2l-7 20-4-9-9-4z"/>',
  folder: '<path d="M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z"/>',
  file: '<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7ZM14 2v4a2 2 0 0 0 2 2h4"/>',
  up: '<path d="m5 12 7-7 7 7M12 19V5"/>',
  network: '<rect x="16" y="16" width="6" height="6" rx="1"/><rect x="2" y="16" width="6" height="6" rx="1"/><rect x="9" y="2" width="6" height="6" rx="1"/><path d="M5 16v-3a1 1 0 0 1 1-1h12a1 1 0 0 1 1 1v3M12 12V8"/>',
  download: '<path d="M12 15V3M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4M7 10l5 5 5-5"/>',
};
export function icon(name) {
  const s = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  for (const [k, v] of Object.entries({ viewBox: '0 0 24 24', fill: 'none', stroke: 'currentColor', 'stroke-width': 2, 'stroke-linecap': 'round', 'stroke-linejoin': 'round', class: 'lucide', 'aria-hidden': 'true' })) s.setAttribute(k, v);
  s.innerHTML = paths[name];
  return s;
}

export async function api(path, method = 'GET', body) {
  const r = await fetch('/api/' + path, { method, cache: 'no-store', headers: method === 'GET' ? {} : { 'X-Bastion': '1', 'Content-Type': 'application/json' },
    body: method === 'GET' ? undefined : JSON.stringify(body ?? {}) })
    // Der Browser meldet Verbindungsfehler auf Englisch
    .catch(() => { throw new Error('Keine Verbindung zum Server.'); });
  if (!r.ok) {
    const text = (await r.text()).trim().slice(0, 600);
    throw new Error(text ? text[0].toUpperCase() + text.slice(1) : 'API-Fehler ' + r.status);
  }
  return r.json();
}

let hideToast;
export function toast(text) {
  document.querySelector('.ext-toast')?.remove();
  const el = h('div', { class: 'ext-toast', role: 'status', popover: 'manual' }, text);
  document.body.append(el);
  el.showPopover?.(); // über offenen Dialogen
  clearTimeout(hideToast);
  hideToast = setTimeout(() => el.remove(), 4500);
}

export const state = (tone, text, title) => h('span', { class: 'state ' + tone, title }, text);
export const note = (tone, ...body) => h('div', { class: 'note ' + tone, role: tone === 'bad' ? 'alert' : null }, icon(tone ? 'alert' : 'info'), h('div', { class: 'ext-grow' }, body));
export const field = (label, input, hint) => h('label', {}, label, input, hint ? h('small', {}, hint) : null);
// Wie field, für mehrere Bedienelemente unter einer Überschrift
export const group = (label, body, hint) => h('div', { class: 'ext-group', role: 'group', 'aria-label': label }, h('span', {}, label), hint ? h('small', {}, hint) : null, body);
export const check = (input, text) => h('label', { class: 'check' }, input, text);
export const block = (title, ...body) => h('section', { class: 'block' }, title ? h('h3', {}, title) : null, body);
export const fold = (title, ...body) => h('details', { class: 'ext-fold' }, h('summary', {}, title), h('div', {}, body));
export const actions = (...items) => h('div', { class: 'actions left' }, items);
export const grid = (...items) => h('div', { class: 'grid' }, items);
export const options = (list, selected) => list.map(([value, text, disabled]) => h('option', { value, disabled, selected: String(value) === String(selected ?? '') }, text));

const jobStates = { queued: ['pause', 'Geplant'], running: ['run', 'Läuft'], waiting: ['pause', 'Wartet'], success: ['ok', 'Erfolgreich'], done: ['ok', 'Fertig'], failed: ['bad', 'Fehlgeschlagen'], canceled: ['off', 'Abgebrochen'] };
export const jobState = (status, text, title) => state(jobStates[status]?.[0] ?? 'off', text || jobStates[status]?.[1] || status, title);
export const openJob = (id) => { location.hash = '#/jobs/' + id; };

export function table(columns, rows, empty) {
  if (!rows.length) return h('p', { class: 'ext-empty' }, empty);
  return h('table', {}, h('thead', {}, h('tr', {}, columns.map(([title]) => h('th', { scope: 'col' }, title || h('span', { class: 'hidden' }, 'Aktionen'))))),
    h('tbody', {}, rows.map((r) => h('tr', {}, columns.map(([, cell]) => h('td', {}, cell(r)))))));
}

// button führt run aus, sperrt sich dabei und meldet Fehler.
export function button(label, run, cls, extra) {
  const el = h('button', { type: 'button', class: cls, ...extra, onclick: async () => {
    el.disabled = true;
    try { await run(el); } catch (e) { toast(e.message); } finally { el.disabled = false; }
  } }, label);
  return el;
}

// dialog: mitten auf der Seite oder als Fenster rechts (side).
export function dialog(title, body, { side, wide } = {}) {
  const el = h('dialog', { class: side ? 'ext' : 'ext center' + (wide ? ' wide' : ''), 'aria-label': title });
  const close = () => el.close();
  el.append(h('article', {}, h('h2', {}, title, h('button', { type: 'button', 'aria-label': 'Schließen', onclick: close }, icon('x'))), body));
  el.addEventListener('close', () => el.remove());
  el.addEventListener('pointerdown', (e) => { if (e.target === el) close(); });
  document.body.append(el);
  el.showModal();
  return { el, close };
}

export function confirm(title, text, label, run, danger) {
  const error = h('div');
  const d = dialog(title, [h('p', {}, text), error, h('div', { class: 'actions' },
    h('button', { type: 'button', onclick: () => d.close() }, 'Abbrechen'),
    button(label, async () => {
      try { await run(); d.close(); } catch (e) { error.replaceChildren(note('bad', e.message)); }
    }, 'primary' + (danger ? ' danger' : '')))]);
}

// form sammelt benannte Felder und zeigt Fehler unter ihnen an.
export function form(body, label, submit, extra) {
  const error = h('div', { class: 'ext-error' });
  const send = h('button', { class: 'primary' }, label);
  const el = h('form', { onsubmit: async (e) => {
    e.preventDefault();
    error.replaceChildren();
    send.disabled = true;
    try { await submit(values(el)); } catch (err) { error.replaceChildren(note('bad', err.message)); } finally { send.disabled = false; }
  }, onchange: () => error.replaceChildren() }, body, error, h('div', { class: 'actions' + (extra?.left ? ' left' : '') }, send, extra?.buttons));
  return el;
}
export function values(root) {
  const out = {};
  for (const el of root.querySelectorAll('[name]')) out[el.name] = el.type === 'checkbox' ? el.checked : el.value;
  return out;
}

export function copyBox(text) {
  return h('div', { class: 'ext-copy' }, h('pre', { class: 'command' }, text), actions(button('Kopieren', () =>
    navigator.clipboard.writeText(text).then(() => toast('Kopiert'), () => toast('Kopieren nicht möglich. Bitte markieren.')))));
}
