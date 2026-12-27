// Verwaltung › Agent-Verteilung: Agents über WinRM oder SSH auf mehreren
// Systemen installieren. Ein einzelnes System fügt „Systeme“ hinzu.
import { h, api, state, note, field, block, fold, actions, grid, options, jobState, table, button, dialog, confirm, form, values, toast } from './ui.js';
import { bytes, when, parseTargets } from './logic.js';

const id = (x) => x.name || x.ip;
const IGNORE = 'Der Server prüft dann nicht, ob er wirklich mit dem richtigen Rechner spricht. Kein Domänen-Admin-Konto verwenden.';

export async function rolloutPage(el, ctx) {
  let [creds, plans, rollouts, tokens, info] = await Promise.all([api('credentials'), api('plans'), api('rollouts'), api('tokens'), api('install-info')]);
  creds ||= [];
  let found = [];
  const selected = new Set();

  // ---------- Systeme auswählen ----------
  const names = h('textarea', { rows: 3, name: 'names', placeholder: 'PC-01\n10.0.0.25', 'aria-label': 'Systeme' });
  const results = h('div', { class: 'ext-scroll', hidden: true });
  const count = h('small');
  const targets = () => parseTargets(selected, names.value);
  const showCount = () => { const n = targets().length; count.textContent = n ? (n === 1 ? '1 System ausgewählt' : n + ' Systeme ausgewählt') : 'Kein System ausgewählt'; };
  names.oninput = showCount;
  const renderFound = () => {
    results.hidden = false;
    const free = found.filter((x) => !x.agent_id);
    const all = h('input', { type: 'checkbox', 'aria-label': 'Alle ohne Agent auswählen', checked: free.length > 0 && free.every((x) => selected.has(id(x))), onchange: (e) => {
      free.forEach((x) => e.target.checked ? selected.add(id(x)) : selected.delete(id(x)));
      renderFound();
    } });
    results.replaceChildren(table([
      ['', (x) => h('input', { type: 'checkbox', 'aria-label': id(x), checked: selected.has(id(x)), onchange: (e) => { e.target.checked ? selected.add(id(x)) : selected.delete(id(x)); renderFound(); } })],
      ['System', (x) => h('div', { class: 'two' }, h('b', {}, id(x)), h('small', {}, x.name ? x.ip || '' : ''))],
      ['Betriebssystem', (x) => x.os || '–'],
      ['Erreichbar über', (x) => [x.smb && 'SMB', x.winrm && 'WinRM', x.ssh && 'SSH'].filter(Boolean).join(', ') || (x.last_logon ? 'Letzte Anmeldung ' + when(x.last_logon) : '–')],
      ['Agent', (x) => x.agent_id ? state('ok', 'Vorhanden') : state('off', 'Fehlt')],
    ], found, 'Keine Systeme gefunden.'));
    if (found.length) results.querySelector('th').replaceChildren(all);
    showCount();
  };
  const search = async (run) => { found = await run() || []; selected.clear(); renderFound(); };

  // ---------- Zugangsdaten ----------
  const credSelects = [];
  const credSelect = () => { const s = h('select', { name: 'cred_id', required: true }); credSelects.push(s); return s; };
  const credList = h('div', { class: 'ext-scroll' });
  const renderCreds = (choose) => {
    for (const s of credSelects) {
      const keep = choose ?? s.value;
      s.replaceChildren(...options([['', creds.length ? 'Bitte wählen' : 'Zuerst Zugangsdaten anlegen'], ...creds.map((c) => [c.id, `${c.name} (${c.username})`])], keep || (creds.length === 1 ? creds[0].id : '')));
    }
    credList.replaceChildren(table([
      ['Name', (c) => h('b', {}, c.name)], ['Benutzer', (c) => c.username], ['Für', (c) => c.kind === 'ssh' ? 'Linux (SSH)' : 'Windows'],
      ['', (c) => h('div', { class: 'inline' }, button('Löschen', () => confirm('Zugangsdaten löschen', `„${c.name}“ wird gelöscht. Wartende Installationen mit diesen Zugangsdaten schlagen fehl.`, 'Löschen', async () => {
        await api('credentials/' + c.id, 'DELETE');
        creds = await api('credentials') || [];
        renderCreds();
      }, true), 'danger'))],
    ], creds, 'Noch keine Zugangsdaten gespeichert.'));
  };
  const addCred = () => {
    const secret = h('input', { type: 'password', name: 'secret', required: true, autocomplete: 'new-password' });
    const key = h('textarea', { rows: 5, class: 'ext-mono', placeholder: '-----BEGIN OPENSSH PRIVATE KEY-----' });
    const keyFold = fold('Privater Schlüssel statt Passwort', key);
    keyFold.hidden = true;
    const kind = h('select', { name: 'kind', onchange: () => { keyFold.hidden = kind.value !== 'ssh'; if (keyFold.hidden) key.value = ''; key.oninput(); } }, options([['windows', 'Windows (WinRM, Active Directory)'], ['ssh', 'Linux (SSH)']]));
    key.oninput = () => { secret.required = !key.value.trim(); };
    const d = dialog('Zugangsdaten hinzufügen', form([
      field('Name', h('input', { name: 'name', required: true, placeholder: 'z. B. Domänen-Admin' })),
      field('Für', kind),
      field('Benutzer', h('input', { name: 'username', required: true, autocomplete: 'off', placeholder: 'FIRMA\\admin' })),
      field('Passwort', secret), keyFold,
    ], 'Speichern', async (v) => {
      const before = new Set(creds.map((c) => c.id));
      await api('credentials', 'POST', { name: v.name.trim(), kind: v.kind, username: v.username.trim(), secret: key.value.trim() ? key.value.trim() + '\n' : v.secret });
      creds = await api('credentials') || [];
      renderCreds(creds.find((c) => !before.has(c.id))?.id);
      d.close();
    }));
  };

  // ---------- Installieren ----------
  const imagePlans = (plans || []).map((p) => p.plan ?? p).filter((p) => p.kind !== 'vm');
  const roleNote = note('', 'Der Backup-Auftrag sichert nur den Host. VMs danach unter „Aufträge“ auswählen.');
  roleNote.hidden = true;
  const install = async (v, list) => {
    const r = await api('rollouts', 'POST', { targets: list, method: v.method, unverified: !!v.unverified, cred_id: Number(v.cred_id), plan_id: Number(v.plan_id), group: v.group.trim() });
    toast(r.queued === list.length ? 'Installation gestartet' : `${r.queued} von ${list.length} Installationen gestartet`);
    selected.clear();
    names.value = '';
    if (found.length) renderFound();
    showCount();
    await loadHistory();
    history.scrollIntoView({ behavior: 'smooth', block: 'start' });
  };
  const chosen = () => {
    const list = targets();
    if (!list.length) throw new Error('Kein System ausgewählt.');
    return list;
  };
  // Nur Windows weist sich mit einem Zertifikat aus
  const certificate = h('label', { class: 'check' }, h('input', { type: 'checkbox', name: 'unverified' }),
    h('span', {}, 'Zertifikat der Rechner ignorieren', h('small', {}, IGNORE)));
  const installForm = form([
    grid(field('Rolle', h('select', { name: 'role', onchange: (e) => { roleNote.hidden = e.target.value !== 'hyperv'; } }, options([['', 'PC oder Server'], ['hyperv', 'Hyper-V-Host']]))),
      field('Zugangsdaten', credSelect())),
    roleNote, certificate,
    fold('Methode, Auftrag und Gruppe', grid(
      field('Methode', h('select', { name: 'method' }, options([['auto', 'Automatisch'], ['winrm', 'WinRM'], ['ssh', 'SSH (Linux)']])), null),
      field('Backup-Auftrag', h('select', { name: 'plan_id' }, options([[0, 'Keiner'], ...imagePlans.map((p) => [p.id, p.name])]))),
      field('Gruppe', h('input', { name: 'group' })))),
  ], 'Prüfen und installieren', async (v) => {
    const list = chosen();
    const res = await api('rollouts/check', 'POST', { targets: list, method: v.method, unverified: !!v.unverified, cred_id: Number(v.cred_id), role: v.role });
    const good = res.filter((r) => r.ok).map((r) => r.target);
    const d = dialog('Prüfung', [
      h('p', {}, good.length === res.length ? 'Alle Systeme sind bereit.' : `${good.length} von ${res.length} Systemen sind bereit.`),
      h('div', { class: 'ext-checks' }, res.map((r) => {
        const f = fold([h('b', {}, r.target), r.ok ? state('ok', 'Bereit') : state('bad', 'Problem'), r.method ? h('small', {}, r.method.toUpperCase()) : null, r.agent_id ? h('small', {}, 'Agent schon vorhanden') : null],
          h('ul', {}, (r.steps || []).map((s) => h('li', {}, state(s.ok ? 'ok' : 'bad', s.name), ' ', h('small', {}, s.detail)))));
        f.open = !r.ok;
        return f;
      })),
      h('div', { class: 'actions' }, h('button', { type: 'button', onclick: () => d.close() }, 'Abbrechen'),
        good.length ? button(good.length === 1 ? 'Auf 1 System installieren' : `Auf ${good.length} Systemen installieren`, async () => { await install(v, good); d.close(); }, 'primary') : null),
    ], { wide: true });
  }, { left: true, buttons: button('Ohne Prüfung installieren', () => {
    if (!installForm.reportValidity()) return;
    const v = values(installForm);
    const list = chosen();
    confirm('Ohne Prüfung installieren', 'Der Agent wird installiert auf: ' + list.join(', '), 'Installieren', () => install(v, list));
  }) });

  // ---------- Verlauf ----------
  const historyList = h('div', { class: 'ext-scroll' });
  const history = block('Verlauf', h('p', {}, 'Nicht erreichbare Systeme versucht der Server von selbst erneut.'), historyList);
  const renderHistory = () => historyList.replaceChildren(table([
    ['System', (r) => h('b', {}, r.target)], ['Methode', (r) => r.method === 'auto' ? 'Automatisch' : r.method.toUpperCase()],
    ['Status', (r) => jobState(r.status)],
    ['Meldung', (r) => h('small', {}, r.message || '')], ['Zeit', (r) => when(r.updated)],
    ['', (r) => h('div', { class: 'inline' },
      r.untrusted && r.status === 'failed' ? button('Zertifikat ignorieren', () => confirm('Zertifikat ignorieren', IGNORE, 'Ignorieren und installieren', async () => { await api(`rollouts/${r.id}/retry?unverified=1`, 'POST'); await loadHistory(); })) : null,
      r.status === 'failed' || r.status === 'waiting' ? button('Erneut versuchen', async () => { await api(`rollouts/${r.id}/retry`, 'POST'); await loadHistory(); }) : null,
      button('Entfernen', async () => { await api('rollouts/' + r.id, 'DELETE'); await loadHistory(); }))],
  ], rollouts || [], 'Noch keine Installation gestartet.'));
  const loadHistory = async () => { rollouts = await api('rollouts'); renderHistory(); };

  // ---------- Installationscodes und Programme ----------
  const tokenList = h('div', { class: 'ext-scroll' });
  const renderTokens = () => tokenList.replaceChildren(table([
    ['Bezeichnung', (t) => h('b', {}, t.label || '–')], ['Gruppe', (t) => t.group || '–'],
    ['Verwendungen', (t) => t.uses < 0 ? 'Unbegrenzt' : t.uses], ['Gültig bis', (t) => t.expires ? when(t.expires) : 'Unbegrenzt'],
    ['', (t) => h('div', { class: 'inline' }, button('Widerrufen', () => confirm('Code widerrufen', 'Der Installationsbefehl wird ungültig. Installierte Agents bleiben verbunden.', 'Widerrufen',
      async () => { await api('tokens/' + t.hash, 'DELETE'); await loadTokens(); }, true), 'danger'))],
  ], (tokens || []).filter((t) => t.uses && (!t.expires || t.expires > Date.now() / 1000)), 'Keine gültigen Codes. Neue entstehen unter „System hinzufügen“.'));
  const loadTokens = async () => { tokens = await api('tokens'); renderTokens(); };
  const binaries = h('div', { class: 'ext-scroll' });
  const renderBinaries = () => binaries.replaceChildren(table([
    ['Plattform', (b) => h('b', {}, b.os_arch)], ['Version', (b) => b.version || '–'], ['Größe', (b) => bytes(b.size)],
    ['SHA-256', (b) => h('span', { class: 'ext-mono', title: b.sha256 }, b.sha256.slice(0, 16) + '…')],
  ], info.binaries || [], 'Keine Agent-Programme gefunden.'));

  const adForm = form([grid(
    field('Domänencontroller', h('input', { name: 'server', required: true, placeholder: 'dc01.firma.local' })),
    field('Zugangsdaten', credSelect()),
    field('Suchbereich', h('input', { name: 'base', placeholder: 'OU=Clients,DC=firma,DC=local' }), 'Leer = ganze Domäne'))],
  'Suchen', (v) => search(() => api('discover/ldap', 'POST', { server: v.server.trim(), base: v.base.trim(), cred_id: Number(v.cred_id) })), { left: true });
  const netForm = form([grid(field('Netzwerk', h('input', { name: 'cidr', required: true, placeholder: '192.168.1.0/24' })))],
    'Suchen', (v) => search(() => api('discover/scan', 'POST', { cidr: v.cidr.trim() })), { left: true });

  renderCreds(); renderHistory(); renderTokens(); renderBinaries(); showCount();
  el.append(
    block('Systeme auswählen', field('Name oder IP-Adresse, ein System je Zeile', names),
      fold('Im Netzwerk suchen', netForm), fold('Im Active Directory suchen', adForm), results, count),
    block('Agent installieren', installForm),
    history,
    block('Zugangsdaten', h('p', {}, 'Werden verschlüsselt gespeichert und nur für Suche und Installation verwendet.'), credList, actions(button('Zugangsdaten hinzufügen', addCred))),
    block('Installationscodes', tokenList),
    block('Agent-Programme auf dem Server', binaries, actions(button('Neu einlesen', async () => {
      await api('agent-binaries/rescan', 'POST');
      info = await api('install-info');
      renderBinaries();
      toast('Agent-Programme neu eingelesen');
    }))));
  ctx.on(['rollout', 'enrolled'], () => { loadHistory().catch(() => {}); loadTokens().catch(() => {}); });
}
