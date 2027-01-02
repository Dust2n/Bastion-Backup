// Explorer: Dateien oder einen Ordner auf einem Windows-System auswählen.
// Der Agent liest jeden Ordner in dem Moment, in dem er geöffnet wird.
import { h, api, icon, note, field, grid, button } from './ui.js';
import { bytes, fitting, isShare } from './logic.js';

let count = 0;

// reader: Auswahlfeld mit dem lesenden System
// pick:   'file', 'files' (Reihenfolge zählt) oder 'folder' (der geöffnete Ordner)
// login:  Freigaben mit Benutzer und Passwort. Ohne gelten die Rechte des Agents
export function explorer(reader, { pick, endings, missing, value = '', username = '', savedPassword, login }) {
  const group = 'ext-explorer-' + ++count;
  let chosen = value ? [value] : [];
  let list, error, turn = 0;
  const el = h('div', { class: 'paths' });
  const result = h('div', { class: 'ext-chosen', 'aria-live': 'polite' });
  const view = h('div', { class: 'picker files' });
  const address = h('input', { autocomplete: 'off', placeholder: '\\\\nas\\acronis', value: isShare(value) ? value : '' });
  const user = h('input', { autocomplete: 'off', placeholder: 'Leer = Rechte des Agents', value: username });
  const password = h('input', { type: 'password', autocomplete: 'new-password', placeholder: savedPassword ? 'Unverändert' : undefined });
  const access = (path) => (login && isShare(path) ? { user: user.value.trim(), password: password.value } : { user: '', password: '' });

  const showResult = () => {
    result.hidden = !chosen.length;
    if (pick === 'files') {
      result.replaceChildren(h('div', { class: 'chips' }, chosen.map((p, i) => h('button', { type: 'button', title: p + ' entfernen', onclick: () => choose(chosen.filter((x) => x !== p)) }, `${i + 1}. ${p.split('\\').pop()} ×`))));
    } else result.replaceChildren(h('small', {}, 'Ausgewählt: ', h('strong', {}, chosen[0])));
  };
  const choose = (paths) => {
    chosen = paths;
    showResult();
    for (const input of view.querySelectorAll('input')) input.checked = chosen.includes(input.value);
  };
  const row = (e) => {
    const input = !e.dir && pick !== 'folder' && h('input', { type: pick === 'file' ? 'radio' : 'checkbox', name: group, value: e.path, checked: chosen.includes(e.path),
      onchange: (x) => choose(pick === 'file' ? [e.path] : x.target.checked ? [...chosen, e.path] : chosen.filter((p) => p !== e.path)) });
    if (e.dir) return h('div', {}, h('button', { type: 'button', onclick: () => open(e.path) }, icon('folder'), e.name));
    return h(input ? 'label' : 'div', { title: e.name }, input, h('span', { class: 'ext-file' }, icon('file'), h('span', {}, e.name)), h('small', {}, bytes(e.size)));
  };
  const render = () => {
    const rows = list ? fitting(list.entries, endings) : [];
    const top = !list?.path;
    view.replaceChildren(...[
      !top && h('button', { type: 'button', 'aria-label': 'Übergeordneter Ordner', onclick: () => open(list.parent) }, icon('up'), h('span', { class: 'ext-path' }, list.path)),
      error && note('bad', error.text, h('div', { class: 'inline' }, button('Erneut versuchen', () => open(error.path)), error.path && button('Laufwerke anzeigen', () => open('')))),
      !list && !error && h('p', {}, 'Wird geladen …'),
      ...rows.map(row),
      list && !top && !rows.some((e) => !e.dir) && h('p', {}, missing),
      list && list.total > list.entries.length && h('p', {}, `Der Ordner hat ${list.total.toLocaleString('de-DE')} Einträge, gezeigt werden nur die ersten ${list.entries.length.toLocaleString('de-DE')}.`),
    ].filter(Boolean));
  };
  async function open(path) {
    const mine = ++turn;
    list = error = null;
    render();
    try {
      const id = reader.value;
      if (!id) throw new Error('Zuerst ein System auswählen.');
      const a = access(path);
      const r = await api(`agents/${id}/browse`, 'POST', { path, share_user: a.user, share_password: a.password });
      if (mine !== turn) return;
      list = r;
      // Freigaben enden mit \, der Server vergleicht sie ohne
      if (pick === 'folder') choose(r.path ? [r.path.length > 3 ? r.path.replace(/\\$/, '') : r.path] : []);
    } catch (e) {
      if (mine !== turn) return;
      error = { text: e.message, path };
    }
    render();
    view.scrollTop = 0;
  }
  const openShare = () => {
    const path = address.value.trim();
    address.setCustomValidity(isShare(path) ? '' : 'Bitte als \\\\server\\freigabe angeben.');
    if (address.reportValidity()) open(path);
  };
  address.oninput = () => address.setCustomValidity('');
  const onEnter = (e) => { if (e.key === 'Enter') { e.preventDefault(); openShare(); } };
  for (const input of [address, user, password]) input.onkeydown = onEnter;
  const share = h('details', { class: 'ext-fold' }, h('summary', {}, 'Netzwerkfreigabe öffnen'), h('div', {},
    field('Adresse', address), login && grid(field('Benutzer', user), field('Passwort', password)),
    h('div', { class: 'actions left' }, h('button', { type: 'button', onclick: openShare }, 'Öffnen'))));
  share.open = isShare(value);
  reader.addEventListener('change', () => { choose([]); open(''); });

  el.append(view, result, share);
  showResult();
  // Das gespeicherte Passwort kennt nur der Server, damit öffnet der Explorer nichts
  if (isShare(value) && username) {
    view.append(h('p', {}, 'Zum Durchsuchen das Passwort eingeben und auf „Öffnen“ klicken.'));
  } else open(value);
  return {
    el,
    get paths() {
      if (!chosen.length) throw new Error(pick === 'folder' ? 'Bitte im Explorer einen Ordner öffnen.' : 'Bitte im Explorer eine Datei auswählen.');
      return chosen;
    },
    access: () => access(chosen[0] || ''),
  };
}
