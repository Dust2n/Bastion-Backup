// Agent-Verteilung, Rettungssysteme und Einstellungen.
import { h, api, icon, bytes, dt, badge, can, state, toast, act, table, copyBox, formData, field, pageHead, card, fold, onPage, modal, closeModal, confirmBox } from './lib.js';

// ---------- Agent-Verteilung ----------
const planPicker = (plans) => h('select', { name: 'plan_id' },
  h('option', { value: 0 }, 'Kein zusätzlicher Plan'),
  plans.filter(({ plan }) => plan.kind !== 'vm').map(({ plan }) => h('option', { value: plan.id }, plan.name)));

function powerShellSetup(info, plans, refreshTokens) {
  const panel = card('Windows per PowerShell');
  if (!info.server?.startsWith('https://')) {
    panel.append(h('div', { class: 'callout warn' }, icon('alert'), h('span', {}, 'Für den PowerShell-Befehl ist eine HTTPS-Adresse erforderlich. ', h('a', { href: '#/settings' }, 'Server-Adresse bearbeiten'))));
    return panel;
  }
  const ready = info.binaries?.some((b) => b.os_arch === 'windows-amd64' && b.path?.endsWith('.exe'));
  if (!ready) {
    panel.append(h('div', { class: 'callout warn' }, icon('alert'),
      'Der Windows-Agent fehlt. Lege bastion-agent.exe unter agents/windows-amd64 im Datenverzeichnis ab und lies die Agent-Programme unter „Weitere Methoden“ neu ein.'));
    return panel;
  }

  const options = fold('Gruppe und Backup-Plan (optional)', h('div', { class: 'form-grid' },
    field('Gruppe', h('input', { name: 'group', placeholder: 'z. B. Büro' })),
    field('Backup-Plan', planPicker(plans))));
  const output = h('div', { 'aria-live': 'polite' });
  let activeHash;
  const create = h('button', { class: 'btn primary', onclick: async () => {
    const f = formData(options);
    create.disabled = true;
    try {
      const result = await api('POST', '/api/tokens', {
        label: 'PowerShell · ' + state.me.name, group: f.group.trim(), plan_id: Number(f.plan_id), days: 1, uses: 1,
      });
      const command = result.commands.windows_download;
      if (!command) throw new Error('Der Windows-Agent ist nicht verfügbar. Bitte Agent-Programme neu einlesen.');
      activeHash = result.hash;
      options.classList.add('hidden');
      create.classList.add('hidden');
      const text = h('textarea', { class: 'install-code', readonly: true, 'aria-label': 'PowerShell-Befehl', rows: 4, value: command, onclick: (e) => e.target.select() });
      const reveal = fold('Befehl anzeigen', text);
      const copy = h('button', { class: 'btn primary', onclick: async () => {
        try {
          await navigator.clipboard.writeText(command);
          copy.replaceChildren(icon('check'), 'Kopiert');
        } catch {
          reveal.open = true;
          text.focus();
          text.select();
          toast('Kopiere den markierten Befehl mit Strg+C.');
        }
      } }, icon('copy'), 'Befehl kopieren');
      output.replaceChildren(
        h('div', { class: 'actions' }, copy, badge('ok', 'Einmalig · 24 Stunden')),
        h('p', { class: 'small muted' }, 'Der Befehl enthält einen persönlichen Installationscode. Kopiere ihn, bevor du diese Seite verlässt.'),
        reveal);
      copy.focus();
      await refreshTokens();
    } catch (e) { toast(e.message, true); }
    finally { create.disabled = false; }
  } }, icon('terminal'), 'Befehl erstellen');

  panel.updateToken = (tokens) => {
    if (!activeHash) return;
    const token = tokens.find((t) => t.hash === activeHash);
    if (token && token.uses && token.expires > Date.now() / 1000) return;
    activeHash = null;
    const used = token?.uses === 0;
    output.replaceChildren(h('div', { class: 'callout ' + (used ? 'ok' : 'warn') },
      icon(used ? 'check' : 'alert'), used ? 'Maschine registriert.' : 'Der Befehl ist nicht mehr gültig.'));
    create.classList.remove('hidden');
    options.classList.remove('hidden');
  };
  panel.append(
    h('p', { class: 'muted' }, 'Für einen Windows-PC oder Server mit 64 Bit. Du brauchst keine Zugangsdaten in Bastion zu speichern.'),
    h('div', { class: 'install-step' }, h('span', {}, '1'), h('div', {},
      h('strong', {}, 'Befehl für eine Maschine erstellen'),
      h('p', { class: 'muted small' }, 'Bastion-Server · ', info.server), options, output, create)),
    h('div', { class: 'install-step' }, h('span', {}, '2'), h('div', {},
      h('strong', {}, 'Auf der Windows-Maschine ausführen'),
      h('p', {}, 'Befehl in PowerShell als Administrator ausführen.'))),
    h('div', { class: 'install-step' }, h('span', {}, '3'), h('div', {},
      h('strong', {}, 'Anmeldung prüfen'),
      h('p', {}, 'Die Maschine erscheint nach der Anmeldung unter ', h('a', { href: '#/agents' }, 'Maschinen'), '.'))));
  return panel;
}

export async function pageRollout() {
  const admin = can('admin');
  const [rolls, plans, info, tokens, creds] = await Promise.all([
    api('GET', '/api/rollouts'), admin ? api('GET', '/api/plans') : [],
    admin ? api('GET', '/api/install-info') : {}, admin ? api('GET', '/api/tokens') : [],
    admin ? api('GET', '/api/credentials') : [],
  ]);
  const history = h('div');
  const renderHistory = (rows) => history.replaceChildren(table([
    ['Maschine', (r) => r.agent_id ? h('a', { href: '#/agents/' + r.agent_id }, r.target) : r.target],
    ['Methode', (r) => r.method],
    ['Status', (r) => badge(r.status)],
    ['Meldung', (r) => h('span', { class: 'small' }, r.message)],
    ['Zeit', (r) => dt(r.updated)],
    ['', (r) => admin ? h('span', { class: 'actions' },
      r.status === 'failed' || r.status === 'waiting' ? h('button', { class: 'btn small',
        onclick: () => act(() => api('POST', `/api/rollouts/${r.id}/retry`), null, refreshHistory) }, r.status === 'waiting' ? 'Jetzt versuchen' : 'Wiederholen') : null,
      h('button', { class: 'btn small', onclick: () => act(() => api('DELETE', '/api/rollouts/' + r.id), null, refreshHistory) }, 'Entfernen')) : null],
  ], rows, { empty: 'Noch keine zentralen Installationen', stack: true }));
  const refreshHistory = async () => {
    try { renderHistory(await api('GET', '/api/rollouts')); }
    catch (e) { toast(e.message, true); }
  };
  let reload;
  onPage('rollout', () => {
    clearTimeout(reload);
    reload = setTimeout(() => { if (history.isConnected) refreshHistory(); }, 400);
  });
  renderHistory(rolls);
  const historyPanel = card('Zentrale Installationen', history);
  if (!admin) return h('div', {}, pageHead('Agent-Verteilung'), historyPanel);

  const tokenList = h('div');
  const refreshTokens = async () => {
    try { renderTokens(await api('GET', '/api/tokens')); }
    catch (e) { toast(e.message, true); }
  };
  const windows = powerShellSetup(info, plans, refreshTokens);
  const tokenOut = h('div');
  const renderTokens = (list) => {
    windows.updateToken?.(list);
    const valid = list.filter((t) => t.uses && (!t.expires || t.expires > Date.now() / 1000));
    if (tokenOut.dataset.hash && !valid.some((t) => t.hash === tokenOut.dataset.hash)) tokenOut.replaceChildren();
    tokenList.replaceChildren(table([
      ['Bezeichnung', (t) => t.label || '–'], ['Gruppe', (t) => t.group || '–'],
      ['Verwendungen', (t) => t.uses < 0 ? 'Unbegrenzt' : t.uses],
      ['Gültig bis', (t) => t.expires ? dt(t.expires) : 'Unbegrenzt'],
      ['', (t) => h('button', { class: 'btn small danger-o', onclick: () => {
        modal('Code widerrufen', h('p', {}, 'Der zugehörige Installationsbefehl wird ungültig. Installierte Agents bleiben verbunden.'),
          h('button', { class: 'btn danger', onclick: () => {
            closeModal();
            act(async () => { await api('DELETE', '/api/tokens/' + t.hash); await refreshTokens(); }, 'Widerrufen', () => {});
          } }, 'Widerrufen'));
      } }, 'Widerrufen')],
    ], valid, { empty: 'Keine aktiven Installationscodes', stack: true }));
  };
  renderTokens(tokens);
  onPage('enrolled', () => { refreshTokens(); refreshHistory(); });

  const tabs = h('div', { class: 'tabs rollout-tabs' });
  const panels = [];
  const show = (index) => panels.forEach((panel, i) => {
    panel.classList.toggle('hidden', index !== i);
    tabs.children[i].classList.toggle('active', index === i);
    tabs.children[i].setAttribute('aria-pressed', String(index === i));
  });
  const tab = (title, ic, panel) => {
    const index = panels.length;
    panels.push(panel);
    tabs.append(h('button', { onclick: () => show(index) }, icon(ic), title));
  };
  tab('PowerShell', 'terminal', windows);
  tab('Zentral installieren', 'send', remoteSetup(creds, plans, () => { show(panels.indexOf(historyPanel)); refreshHistory(); }));
  tab('Weitere Methoden', 'gear', otherMethods(info, plans, tokenOut, refreshTokens));
  tab('Verlauf', 'list', historyPanel);
  show(0);
  return h('div', { class: 'rollout-page' }, pageHead('Maschine hinzufügen'), tabs, panels,
    fold('Aktive Installationscodes verwalten', tokenList));
}

function remoteSetup(creds, plans, installed) {
  const rollout = { hosts: [], sel: new Set() };
  const credOpts = () => creds.length ? creds.map((c) => h('option', { value: c.id }, `${c.name} (${c.username})`)) : [h('option', { value: 0 }, 'Zuerst Zugangsdaten anlegen')];
  const extraInput = h('textarea', { rows: 2, placeholder: 'PC-01\nPC-02' });
  const extra = field('Name oder IP-Adresse, eine Maschine pro Zeile', extraInput);
  const results = h('div');
  const renderHosts = () => {
    results.replaceChildren(rollout.hosts.length ? h('div', {},
      h('div', { class: 'toolbar' },
        h('button', { class: 'btn small', onclick: () => { rollout.hosts.filter((x) => !x.agent_id).forEach((x) => rollout.sel.add(x.name || x.ip)); renderHosts(); } }, 'Alle ohne Agent auswählen'),
        h('button', { class: 'btn small', onclick: () => { rollout.sel.clear(); renderHosts(); } }, 'Auswahl leeren'),
        h('span', { class: 'muted small' }, `${rollout.sel.size} von ${rollout.hosts.length} ausgewählt`)),
      table([
        ['', (x) => h('input', { type: 'checkbox', 'aria-label': x.name || x.ip, checked: rollout.sel.has(x.name || x.ip), onchange: (e) => { const k = x.name || x.ip; e.target.checked ? rollout.sel.add(k) : rollout.sel.delete(k); renderHosts(); } }), 'w-check'],
        ['Maschine', (x) => h('div', {}, x.name || x.ip, x.name && x.ip ? h('div', { class: 'muted small' }, x.ip) : null)],
        ['System', (x) => h('span', { class: 'small' }, x.os || '?')],
        ['Dienste', (x) => h('span', { class: 'small' }, [x.smb && 'SMB', x.winrm && 'WinRM', x.ssh && 'SSH'].filter(Boolean).join(', ') || (x.last_logon ? 'zuletzt ' + dt(x.last_logon) : ''))],
        ['Agent', (x) => x.agent_id ? h('a', { href: '#/agents/' + x.agent_id }, badge('success', 'vorhanden')) : badge('', 'fehlt')],
      ], rollout.hosts, { stack: true })) : h('div', { class: 'empty' }, 'Keine Maschinen gefunden.'));
  };
  const planSel = h('select', { name: 'plan_id' });
  const roleHint = h('div', { class: 'small muted hidden' });
  const fillPlans = (role) => {
    const list = plans.filter((p) => p.plan.kind !== 'vm');
    planSel.replaceChildren(h('option', { value: 0 }, '– keiner –'), ...list.map((p) => h('option', { value: p.plan.id }, p.plan.name)));
    if (role === 'hyperv') settings.open = true;
    roleHint.classList.toggle('hidden', role !== 'hyperv');
    roleHint.replaceChildren('Der Plan sichert nur den Host. VMs unter „Backup-Pläne“ hinzufügen.');
  };
  const deployCred = h('select', { name: 'cred_id' }, credOpts());
  const adCred = h('select', { name: 'cred_id' }, credOpts());
  const settings = fold('Optionen für Installation und Backup', h('div', { class: 'form-grid' },
      field('Methode', h('select', { name: 'method' }, h('option', { value: 'auto' }, 'Automatisch'), h('option', { value: 'smb' }, 'SMB + Dienststeuerung (wie PsExec)'), h('option', { value: 'winrm' }, 'WinRM'), h('option', { value: 'ssh' }, 'SSH (Linux)'))),
      field('Backup-Plan zuweisen', planSel),
      field('Gruppe', h('input', { name: 'group', placeholder: 'optional' }))));
  fillPlans('');
  const deployForm = h('form', { onsubmit: (e) => e.preventDefault() },
    h('div', { class: 'form-grid' },
      field('Rolle', h('select', { name: 'role', onchange: (e) => fillPlans(e.target.value) }, h('option', { value: '' }, 'PC oder Server (Image- oder Datei-Backup)'), h('option', { value: 'hyperv' }, 'Hyper-V-Host (VMs sichern)'))),
      field('Zugangsdaten', deployCred)),
    roleHint,
    settings,
    h('div', { class: 'actions' },
      h('button', { class: 'btn primary', onclick: (e) => { const f = deployInput(); if (f) checkDialog(f, e.currentTarget); } }, icon('shield'), 'Vorab prüfen'),
      h('button', { class: 'btn', onclick: () => {
        const f = deployInput();
        if (f) modal('Direkt installieren?', h('p', {}, 'Agent ohne Vorabprüfung auf diesen Maschinen installieren? ', f.targets.join(', ')),
          h('button', { class: 'btn primary', onclick: () => { closeModal(); deploy(f); } }, 'Installieren'));
      } }, 'Direkt installieren')),
    h('p', { class: 'small muted' }, 'Automatischer Neuversuch bei nicht erreichbaren Maschinen.'));
  const deployInput = () => {
    const f = formData(deployForm);
    f.targets = [...new Set([...rollout.sel, ...extraInput.value.split('\n').map((x) => x.trim()).filter(Boolean)])];
    if (!f.targets.length) { toast('Keine Maschinen ausgewählt', true); return null; }
    if (!Number(f.cred_id)) { toast('Zuerst Zugangsdaten anlegen', true); return null; }
    return f;
  };
  const deploy = async (f, targets = f.targets) => {
    try {
      const r = await api('POST', '/api/rollouts', { targets, method: f.method, cred_id: Number(f.cred_id), plan_id: Number(f.plan_id), group: f.group });
      if (r.queued !== targets.length) return toast(`${r.queued} von ${targets.length} Installationen eingeplant. Bitte Verlauf prüfen.`, true);
      rollout.sel.clear();
      extraInput.value = '';
      if (rollout.hosts.length) renderHosts();
      installed();
      toast('Installation gestartet');
    } catch (err) { toast(err.message, true); }
  };
  const checkDialog = async (f, btn) => {
    const label = btn.innerHTML; btn.disabled = true; btn.textContent = `Prüfe ${f.targets.length} Maschinen …`;
    let res;
    try { res = await api('POST', '/api/rollouts/check', { targets: f.targets, method: f.method, cred_id: Number(f.cred_id), role: f.role }); }
    catch (err) { toast(err.message, true); return; }
    finally { btn.disabled = false; btn.innerHTML = label; }
    const good = res.filter((r) => r.ok).map((r) => r.target);
    const body = h('div', { class: 'check-list' },
      h('p', {}, `${good.length} von ${res.length} Maschinen bereit.`),
      res.map((r) => h('details', { class: 'check-host' + (r.ok ? '' : ' bad'), open: !r.ok },
        h('summary', {}, badge(r.ok ? 'success' : 'failed', r.ok ? 'bereit' : 'Problem'), ' ', h('b', {}, r.target),
          r.method ? h('span', { class: 'muted small' }, ` · ${r.method.toUpperCase()}`) : null,
          r.agent_id ? h('span', { class: 'badge info sp' }, 'Agent schon vorhanden') : null),
        h('ul', { class: 'check-steps' }, r.steps.map((s) => h('li', { class: s.ok ? 'ok' : 'bad' },
          h('span', { class: 'mark' }, s.ok ? '✓' : '✗'), h('b', {}, s.name), ' ', h('span', { class: 'small' }, s.detail)))))));
    modal('Vorab-Prüfung', body, good.length ? h('button', { class: 'btn primary', onclick: () => { closeModal(); deploy(f, good); } }, icon('send'),
      good.length === res.length ? 'Alle installieren' : `${good.length} bereite installieren`) : null, true);
  };

  const searchBtn = (label, run) => h('button', { class: 'btn', onclick: async (e) => {
    const b = e.currentTarget; b.disabled = true; const t = b.textContent; b.textContent = 'Suche läuft …';
    try { rollout.hosts = await run() || []; rollout.sel.clear(); renderHosts(); } catch (err) { toast(err.message, true); }
    b.disabled = false; b.textContent = t;
  } }, label);
  const adForm = h('form', { onsubmit: (e) => e.preventDefault() }, h('div', { class: 'form-grid' },
    field('Domänencontroller', h('input', { name: 'server', placeholder: 'dc01.firma.local' })),
    field('Basis-DN (optional)', h('input', { name: 'base', placeholder: 'OU=Clients,DC=firma,DC=local' })),
    field('Zugangsdaten', adCred)),
    searchBtn('Im AD suchen', () => { const f = formData(adForm); return api('POST', '/api/discover/ldap', { server: f.server, base: f.base, cred_id: Number(f.cred_id) }); }));
  const scanForm = h('form', { onsubmit: (e) => e.preventDefault() }, h('div', { class: 'form-grid' },
    field('Netzwerk', h('input', { name: 'cidr', placeholder: '172.16.50.0/24' }))),
    searchBtn('Netzwerk durchsuchen', () => api('POST', '/api/discover/scan', { cidr: formData(scanForm).cidr })));

  const credentials = h('div');
  const accountList = h('div');
  const refreshCredentials = async () => {
    const updated = await api('GET', '/api/credentials');
    const fresh = updated.find((c) => !creds.some((old) => old.id === c.id));
    creds.splice(0, creds.length, ...updated);
    for (const select of [deployCred, adCred]) {
      const selected = select.value;
      select.replaceChildren(...credOpts());
      if (fresh) select.value = fresh.id;
      else if (creds.some((c) => String(c.id) === selected)) select.value = selected;
    }
    renderCredentials();
  };
  const renderCredentials = () => accountList.replaceChildren(table([
    ['Name', (c) => c.name], ['Benutzer', (c) => c.username], ['Art', (c) => c.kind],
    ['', (c) => h('button', { class: 'btn small danger-o', onclick: () =>
      modal('Zugangsdaten löschen', h('p', {}, `„${c.name}“ wirklich löschen?`), h('button', { class: 'btn danger', onclick: () => {
        closeModal();
        act(async () => { await api('DELETE', '/api/credentials/' + c.id); await refreshCredentials(); }, 'Gelöscht', () => {});
      } }, 'Löschen')) }, 'Löschen')],
  ], creds, { empty: 'Noch keine Zugangsdaten gespeichert.', stack: true }));
  renderCredentials();
  const credForm = h('form', { onsubmit: (e) => e.preventDefault() }, h('div', { class: 'form-grid' },
    field('Bezeichnung', h('input', { name: 'name', placeholder: 'Domänen-Admin' })),
    field('Art', h('select', { name: 'kind' }, h('option', { value: 'windows' }, 'Windows (SMB/WinRM/AD)'), h('option', { value: 'ssh' }, 'Linux (SSH)'))),
    field('Benutzer', h('input', { name: 'username', placeholder: 'FIRMA\\admin oder root' })),
    field('Passwort oder privater SSH-Schlüssel', h('input', { name: 'secret', type: 'password' }))),
    h('button', { class: 'btn', onclick: () => act(async () => {
      await api('POST', '/api/credentials', formData(credForm));
      credForm.reset();
      await refreshCredentials();
    }, 'Gespeichert', () => {}) }, icon('plus'), 'Zugangsdaten speichern'));

  credentials.append(accountList, h('h3', {}, 'Neue Zugangsdaten'), credForm);
  const accounts = fold('Zugangsdaten verwalten', credentials);
  accounts.open = !creds.length;
  return h('div', {},
    card('1. Maschinen auswählen', extra,
      fold('Im Active Directory suchen', adForm),
      fold('Im Netzwerk suchen', scanForm), results),
    card('2. Installation vorbereiten', accounts, deployForm));
}

function otherMethods(info, plans, tokenOut, refreshTokens) {
  const create = h('button', { type: 'submit', class: 'btn primary' }, icon('plus'), 'Installationscode erstellen');
  const form = h('form', { onsubmit: async (e) => {
    e.preventDefault();
    const f = formData(form);
    create.disabled = true;
    try {
      const r = await api('POST', '/api/tokens', { ...f, plan_id: Number(f.plan_id), uses: Number(f.uses) });
      tokenOut.dataset.hash = r.hash;
      tokenOut.replaceChildren(
        h('p', { class: 'muted small' }, 'Code und Befehle werden nur jetzt angezeigt. Vertraulich behandeln.'),
        h('h3', {}, 'Installationscode'), copyBox(r.token),
        h('h3', {}, 'Linux (x64)'), copyBox(r.commands.linux),
        h('h3', {}, 'Windows mit vorhandener Agent-Datei'), copyBox(r.commands.windows),
        h('h3', {}, 'GPO oder Intune'), h('p', { class: 'muted small' }, 'Den Beispielpfad durch den Pfad zur Agent-Datei ersetzen.'), copyBox(r.commands.gpo),
        ...(r.commands.windows_download ? [fold('Windows mit Download per PowerShell', copyBox(r.commands.windows_download))] : []));
      await refreshTokens();
    } catch (err) { toast(err.message, true); }
    finally { create.disabled = false; }
  } },
    field('Bezeichnung', h('input', { name: 'label', required: true, placeholder: 'z. B. Büro Nord' })),
    h('div', { class: 'form-grid' },
      field('Verwendungen', h('select', { name: 'uses' }, h('option', { value: 1 }, 'Eine Maschine'), h('option', { value: -1 }, 'Mehrere Maschinen (unbegrenzt)'))),
      field('Gültig in Tagen', h('input', { type: 'number', name: 'days', value: 1, min: 0, required: true }), '0 bedeutet unbegrenzt.')),
    fold('Gruppe und Backup-Plan (optional)', h('div', { class: 'form-grid' },
      field('Gruppe', h('input', { name: 'group' })), field('Backup-Plan', planPicker(plans)))),
    create, tokenOut);
  const binaries = h('div');
  const render = (items) => binaries.replaceChildren(table([
    ['Plattform', (b) => b.os_arch], ['Version', (b) => b.version || '–'], ['Größe', (b) => bytes(b.size)],
    ['SHA-256', (b) => h('span', { class: 'mono small', title: b.sha256 }, b.sha256.slice(0, 16) + '…')],
  ], items || [], { empty: 'Keine Agent-Programme gefunden.', stack: true }));
  render(info.binaries);
  return h('div', {}, card('Linux, GPO und Intune', form),
    fold('Agent-Programme auf dem Server',
      h('p', { class: 'small muted' }, info.server, ' · SHA-256 ', h('span', { class: 'mono' }, info.fingerprint)),
      binaries,
      h('button', { class: 'btn small', onclick: () => act(() => api('POST', '/api/agent-binaries/rescan'), 'Agent-Programme neu eingelesen') }, icon('refresh'), 'Neu einlesen')));
}

// ---------- Rettungssysteme ----------
// rescueUpload sends the ZIP/tar.gz of a build kit with upload progress.
function rescueUpload() {
  const file = h('input', { type: 'file', accept: '.zip,.gz,.tgz,application/zip,application/gzip' });
  const bar = h('div', { style: 'width:0%' });
  const status = h('div', { class: 'small muted', role: 'status' });
  const meter = h('div', { class: 'meter', hidden: true }, h('div', { class: 'progress' }, bar), status);
  const error = h('div', { class: 'small', role: 'alert' });
  const send = h('button', { class: 'btn primary', type: 'submit' }, icon('upload'), 'Datei hochladen');
  const submit = e => {
    e.preventDefault();
    error.textContent = '';
    const f = file.files[0];
    if (!f) { error.textContent = 'Die Datei aus dem Build-Paket auswählen.'; return; }
    const xhr = new XMLHttpRequest();
    xhr.open('POST', '/api/rescue/upload');
    xhr.setRequestHeader('X-Bastion', '1');
    xhr.setRequestHeader('Content-Type', 'application/octet-stream');
    meter.hidden = false; send.disabled = true; file.disabled = true;
    const started = Date.now();
    xhr.upload.onprogress = ev => {
      if (!ev.lengthComputable) return;
      const pct = 100 * ev.loaded / ev.total;
      bar.style.width = pct + '%';
      const rate = ev.loaded / Math.max(1, (Date.now() - started) / 1000);
      status.textContent = `${bytes(ev.loaded)} von ${bytes(ev.total)} · ${bytes(rate)}/s`;
      if (ev.loaded === ev.total) status.textContent = 'Wird geprüft und bereitgestellt …';
    };
    const done = () => { send.disabled = false; file.disabled = false; };
    xhr.onload = () => {
      done();
      if (xhr.status === 401) { window.dispatchEvent(new Event('bastion-logout')); return; }
      if (xhr.status !== 200) { meter.hidden = true; error.textContent = xhr.responseText.trim() || xhr.statusText; return; }
      const r = JSON.parse(xhr.responseText);
      toast(r.ok);
      window.dispatchEvent(new Event('bastion-refresh'));
    };
    xhr.onerror = () => { done(); meter.hidden = true; error.textContent = 'Upload abgebrochen (Verbindung getrennt).'; };
    bar.style.width = '0%';
    status.textContent = 'Upload läuft …';
    xhr.send(f);
  };
  return h('form', { onsubmit: submit },
    field('Datei aus dem Build-Paket', file, 'bastion-rescue-winpe-upload.zip oder bastion-rescue-linux-upload.tar.gz'),
    meter, error, send);
}

export async function pageRescue() {
  const r = await api('GET', '/api/rescue-status');
  const data = r.data_dir;
  const admin = can('admin');
  const mark = (name, available) => h('div', { class: 'rescue-check' },
    icon(available ? 'check' : 'x', available ? 'ok-t' : 'muted'), name,
    h('span', { class: 'small muted' }, available ? 'Vorhanden' : 'Fehlt'));

  function medium(kind, label, file, image, iso, built, current) {
    const win = kind === 'winpe';
    const outdated = (image || iso) && built?.agent && current && built.agent !== current;
    const symbol = win ? h('span', { class: 'rescue-window' }, Array.from({ length: 4 }, () => h('i'))) : icon('terminal');
    const build = () => confirmBox('WinPE neu erstellen?', 'Der Server erstellt Image und ISO mit dem aktuellen Agent. Die bisherigen Dateien bleiben bis zum Erfolg erhalten.',
      'Erstellen', async () => {
        const job = await api('POST', '/api/rescue/build');
        location.hash = '#/jobs/' + job.job_id;
      });
    const details = built ? [built.source === 'upload' ? 'Hochgeladen' : 'Server-Build',
      built.time && dt(built.time), built.agent && 'Agent ' + built.agent, built.drivers && 'Zusatztreiber'].filter(Boolean).join(' · ') : '';
    return h('section', { class: 'card rescue-medium' },
      h('div', { class: 'rescue-title' }, h('span', { class: 'rescue-icon ' + kind }, symbol),
        h('h2', {}, label),
        outdated ? badge('warn', 'Agent veraltet') : image && iso ? badge('ok', 'Vollständig') :
          image || iso ? badge('warn', 'Unvollständig') : badge('', 'Nicht eingerichtet')),
      h('div', { class: 'rescue-files' }, mark(file, image), mark('Boot-ISO', iso)),
      details ? h('div', { class: 'small muted' }, details) : null,
      outdated ? h('div', { class: 'small rescue-note' }, icon('alert'), 'Mit Agent ' + current + ' neu erstellen.') : null,
      h('div', { class: 'actions' },
        iso && can('operator') ? h('a', { class: 'btn primary', href: '/api/rescue/file/bastion-rescue-' + kind + '.iso',
          'aria-label': label + ' ISO herunterladen' }, icon('download'), 'ISO herunterladen') : null,
        admin ? h('a', { class: 'btn', href: '/api/rescue/kit/' + kind, title: 'Build-Paket für ' + label + ' herunterladen' },
          icon('folder'), 'Build-Paket') : null,
        win && r.can_build && admin ? h('button', { class: 'btn', onclick: build }, icon('refresh'), 'Auf Server erstellen') : null));
  }

  const upload = admin ? h('section', { class: 'card rescue-upload', hidden: true, id: 'rescue-upload' },
    h('h2', {}, 'Rettungssystem hochladen'), rescueUpload()) : null;
  const uploadButton = admin ? h('button', { class: 'btn primary', 'aria-controls': 'rescue-upload', 'aria-expanded': 'false',
    onclick: () => {
      upload.hidden = !upload.hidden;
      uploadButton.setAttribute('aria-expanded', String(!upload.hidden));
      if (!upload.hidden) upload.querySelector('input').focus();
    } }, icon('upload'), 'Hochladen') : null;
  const pxe = h('details', { class: 'card rescue-pxe' },
    h('summary', { class: 'rescue-title' }, h('span', { class: 'rescue-icon' }, icon('server')),
      h('span', {}, 'Netzwerkstart (PXE)'), badge(r.pxe_enabled ? 'ok' : '', r.pxe_enabled ? 'Aktiv' : 'Aus'),
      r.pxe_enabled && (!r.ipxe_efi || !r.ipxe_bios || !r.wimboot) ? badge('warn', 'Dateien fehlen') : null, icon('down')),
    h('div', { class: 'rescue-files' }, mark('iPXE · UEFI', r.ipxe_efi), mark('iPXE · BIOS', r.ipxe_bios), mark('wimboot', r.wimboot)),
    h('p', { class: 'small muted' }, 'Mit ', h('code', {}, 'rescue/pxe/fetch-ipxe.ps1'), ' die Dateien nach ',
      h('code', {}, data + (data.includes('\\') ? '\\' : '/') + 'pxe'), ' laden. PXE in den ',
      admin ? h('a', { href: '#/settings' }, 'Einstellungen') : 'Einstellungen', ' aktivieren. Der vorhandene DHCP-Server bleibt unverändert.'));
  return h('div', { class: 'rescue-page' },
    pageHead('Rettungssysteme', null, uploadButton), upload,
    h('div', { class: 'grid rescue-media' },
      medium('winpe', 'Windows (WinPE)', 'WinPE-Image', r.winpe, r.winpe_iso, r.built, r.agent_win),
      medium('linux', 'Linux', 'Kernel + Initramfs', r.linux, r.linux_iso, r.linux_built, r.agent_linux)),
    pxe,
    admin ? fold('Build-Paket verwenden',
      h('ol', { class: 'steps-list' },
        h('li', {}, 'Build-Paket herunterladen und auf einem anderen PC entpacken. Eine Verbindung zu Bastion ist dort nicht nötig.'),
        h('li', {}, 'Anleitung in LIESMICH.txt beachten. Unter Windows mit ADK und WinPE-Add-on ', h('code', {}, 'bauen.cmd'),
          ' als Administrator ausführen. Unter Debian oder Ubuntu mit Internet ', h('code', {}, 'sudo bash bauen.sh'), ' ausführen.'),
        h('li', {}, 'Das erzeugte Archiv über „Hochladen“ bereitstellen. Bastion prüft die Zuordnung zum Server.')),
      r.can_build ? h('p', {}, r.drivers ? 'Zusatztreiber werden eingebunden aus ' : 'Optionale Treiber für den Server-Build ablegen unter ',
        h('code', {}, data + '\\rescue\\drivers')) : null) : null,
    fold('Manuell erstellen',
      h('p', { class: 'small' }, 'Windows-PC mit Windows ADK und WinPE-Add-on (PowerShell als Administrator):'),
      copyBox(`.\\rescue\\winpe\\build.ps1 -Server ${r.server} -Fingerprint ${r.fingerprint} -Agent .\\dist\\windows-amd64\\bastion-agent.exe -Out "${data}\\rescue"`),
      h('p', { class: 'small' }, 'Debian/Ubuntu als root:'),
      copyBox(`sudo ./rescue/linux/build.sh --server ${r.server} --fingerprint ${r.fingerprint} --agent ./dist/linux-amd64/bastion-agent --out ${data}/rescue`)),
    fold('Image wiederherstellen',
      h('p', { class: 'small' }, 'Für einen USB-Stick die Boot-ISO z. B. mit Rufus schreiben.'),
      h('ol', { class: 'steps-list' },
        h('li', {}, '„Maschinen“ öffnen → Maschine wählen → beim gewünschten Image „Wiederherstellen“ auswählen.'),
        h('li', {}, h('b', {}, 'Im laufenden Betrieb: '), 'Die Maschine startet von selbst in die Wiederherstellung, die Festplatte wird passend partitioniert (auch kleiner als vorher), das Image zurückgespielt und das System startfähig gemacht.'),
        h('li', {}, h('b', {}, 'Maschine startet nicht mehr: '), 'Vom USB-Stick/ISO oder per PXE starten. Im Menü mit einem Bastion-Administrator anmelden und das Backup auswählen – oder den Code aus der Weboberfläche eingeben.'),
        h('li', {}, 'Fortschritt mit Tempo und Restzeit erscheint live im Auftrag.'))));
}

// ---------- Einstellungen ----------
function certificatePanel(cert, s) {
  const endpoint = '/api/settings/web-certificate';
  const details = (c) => h('dl', { class: 'cert-details' },
    [['DNS-Name', c.host], ['Aussteller', c.issuer], ['Gültig bis', dt(c.expires)],
      ['Weitere Namen (SAN)', c.names.filter(n => n !== c.host).join(', ') || '–'],
      ['Zwischenzertifikate', c.intermediates], ['SHA-256', h('code', {}, c.fingerprint)]]
      .map(([k, v]) => [h('dt', {}, k), h('dd', {}, v)]));
  const host = h('input', { required: true, value: cert.host || '', placeholder: 'backup.firma.local', autocomplete: 'off' });
  const file = h('input', { required: true, type: 'file', accept: '.pfx,.p12,application/x-pkcs12' });
  const password = h('input', { type: 'password', autocomplete: 'new-password' });
  const error = h('div', { class: 'small', role: 'alert' });
  const check = h('button', { type: 'submit', class: 'btn primary' }, icon('shield'), 'Zertifikat prüfen');
  const submit = async e => {
    e.preventDefault();
    error.textContent = '';
    check.disabled = true;
    try {
      if (location.protocol !== 'https:') throw new Error('Öffne Bastion über HTTPS, um ein Zertifikat zu importieren.');
      const f = file.files[0];
      if (!f || f.size > 1048576) throw new Error('Eine PFX- oder P12-Datei bis 1 MiB auswählen.');
      const pfx = await new Promise((resolve, reject) => {
        const reader = new FileReader();
        reader.onload = () => resolve(reader.result.split(',')[1]);
        reader.onerror = () => reject(new Error('Datei konnte nicht gelesen werden.'));
        reader.readAsDataURL(f);
      });
      const payload = { host: host.value, password: password.value, pfx };
      const preview = await api('POST', endpoint, { ...payload, preview: true });
      password.value = '';
      modal('Webzertifikat aktivieren?', h('div', {}, details(preview),
        h('p', {}, 'Neue HTTPS-Verbindungen zu diesem DNS-Namen verwenden sofort das Zertifikat.'),
        cert.host ? h('p', { class: 'callout warn' }, 'Das bisherige Webzertifikat für ' + cert.host + ' wird ersetzt.') : null),
        h('button', { class: 'btn primary', onclick: () => {
          closeModal();
          act(() => api('POST', endpoint, payload), 'Webzertifikat aktiviert');
        } }, 'Aktivieren'));
    } catch (e) { error.textContent = e.message; }
    finally { check.disabled = false; }
  };
  const url = cert.host ? 'https://' + cert.host + (location.port ? ':' + location.port : '') : '';
  return h('div', {},
    card('Zertifikat der Weboberfläche', cert.host ? [
      h('a', { href: url, target: '_blank', rel: 'noopener' }, url),
      cert.expires * 1000 < Date.now() + 30 * 86400000 ? h('p', { class: 'callout warn' }, cert.expires * 1000 <= Date.now() ? 'Zertifikat abgelaufen' : 'Zertifikat läuft in weniger als 30 Tagen ab.') : null,
      details(cert), h('button', { class: 'btn danger-o small', onclick: () => confirmBox('Webzertifikat entfernen?',
        'Bastion verwendet danach wieder das Standardzertifikat. Der Browser kann eine Warnung anzeigen.', 'Entfernen', () => api('DELETE', endpoint), true) }, 'Zertifikat entfernen'),
    ] : h('p', { class: 'muted' }, 'Standardzertifikat aktiv.')),
    card(cert.host ? 'Zertifikat ersetzen' : 'Domänenzertifikat importieren',
      h('form', { onsubmit: submit }, field('DNS-Name der Weboberfläche', host, 'Der Name muss auf diesen Server zeigen und im Zertifikat enthalten sein.'),
        h('div', { class: 'form-grid' }, field('PFX- oder P12-Datei', file, 'Mit privatem Schlüssel und ggf. Zwischenzertifikaten, maximal 1 MiB'),
          field('PFX-Passwort', password, 'Wird nur zum Öffnen der Datei verwendet.')),
        error, check),
      h('p', { class: 'small muted' }, 'Das neue Zertifikat gilt für den DNS-Namen. Clients müssen der Zertifizierungsstelle vertrauen. Über IP bleibt das bisherige Zertifikat aktiv.')),
    fold('Bestehendes Agent-Zertifikat', h('p', {}, s.effective_public_url), h('code', { class: 'cert-pin' }, s.fingerprint)));
}

let settingsSection = 0;
export async function pageSettings() {
  if (!can('admin')) return h('div', {}, pageHead('Einstellungen'), card('Eigenes Passwort', passwordForm()));
  const [s, users, audit, d, dr, cert] = await Promise.all([api('GET', '/api/settings'), api('GET', '/api/users'), api('GET', '/api/audit'), api('GET', '/api/dashboard'), api('GET', '/api/server-backup'), api('GET', '/api/settings/web-certificate')]);
  const f = (name, label, attrs, hint) => field(label, h('input', { name, value: s[name] || '', ...attrs }), hint);
  const sw = (name, checked, label) => h('label', { class: 'check' }, h('input', { type: 'checkbox', name, checked }), label);
  const savePanel = (title, ...content) => {
    const form = h('form', { onsubmit: e => {
      e.preventDefault();
      const values = {};
      for (const input of form.querySelectorAll('[name]')) {
        if (input.name === 'smtp_pass' && !input.value) continue;
        values[input.name] = input.type === 'checkbox' ? (input.checked ? '1' : '0') : input.value;
      }
      act(() => api('PUT', '/api/settings', values), 'Einstellungen gespeichert', () => {
        if (form.elements.smtp_pass?.value) {
          form.elements.smtp_pass.value = '';
          form.elements.smtp_pass.placeholder = '(gespeichert)';
        }
      });
    } }, ...content, h('div', { class: 'actions settings-save' },
      h('button', { class: 'btn primary', type: 'submit' }, icon('check'), 'Speichern')));
    return card(title, form);
  };
  const grid = (...children) => h('div', { class: 'form-grid' }, children);
  const title = text => h('h3', {}, text);
  const server = savePanel('Server und Agents',
    f('public_url', 'Server-Adresse für Agents', { placeholder: s.effective_public_url }, 'Diese Adresse wird auch vom Rettungssystem verwendet.'),
    title('Verteilung'), grid(
      f('rollout_retry_minutes', 'Erneut versuchen nach (Min.)', { type: 'number', min: 0, placeholder: '15' }),
      f('rollout_retry_hours', 'Wiederholen für (Std.)', { type: 'number', min: 0, placeholder: '24' }, '0 = nicht wiederholen')),
    title('Nach einem Server-Update'),
    sw('auto_update_agents', s.auto_update_agents === '1', 'Agents automatisch aktualisieren'),
    sw('auto_rescue_build', s.auto_rescue_build !== '0', 'Vorhandenes WinPE-Rettungssystem neu bauen (Windows)'),
    title('Active Directory'), f('ldap_fingerprints', 'Vertraute Zertifikate der Domänencontroller', { placeholder: 'SHA-256-Fingerabdrücke' }, 'Mehrere Fingerabdrücke durch Leerzeichen trennen.'),
    h('p', { class: 'small muted' }, 'Datenverzeichnis: ', h('code', {}, s.data_dir)));
  const backup = savePanel('Backups und Aufträge', grid(
    f('max_parallel_backups', 'Gleichzeitige Backups', { type: 'number', min: 1, placeholder: '10' }),
    f('bandwidth_kbps', 'Bandbreite pro Maschine (KB/s)', { type: 'number', min: 0, placeholder: '0' }, '0 = unbegrenzt')),
    title('Zeitlimits'), grid(
    f('job_stall_minutes', 'Ohne Rückmeldung (Min.)', { type: 'number', min: 0, placeholder: '30' }, '0 = kein Agent-Zeitlimit'),
    f('queue_expire_hours', 'Wartende Backups verwerfen nach (Std.)', { type: 'number', min: 0, placeholder: '24' }, '0 = nie'),
    f('skip_offline_days', 'Offline-Maschinen überspringen nach (Tagen)', { type: 'number', min: 0, placeholder: '30' }, 'Für Gruppen und alle Maschinen, 0 = nie')),
    title('Verbindungsabbrüche'), f('backup_retries', 'Automatische Backup-Wiederholungen', { type: 'number', min: 0, max: 3, placeholder: '1' },
      '0 = aus. Bis zu drei neue Versuche nach 5, 10 und 15 Minuten Wartezeit. Nur für Backups ohne gespeicherten Snapshot.'),
    title('Wiederherstellung prüfen'), grid(
    f('verify_time', 'Uhrzeit', { placeholder: '04:30' }, 'Jeweils das neueste Backup pro Maschine'),
    f('verify_days', 'Intervall (Tage)', { type: 'number', min: 0, placeholder: '7' }, '0 = aus')));
  const retention = savePanel('Bereinigung und Aufbewahrung', grid(
    f('gc_time', 'Tägliche Bereinigung um', { placeholder: '03:30' }),
    f('scrub_time', 'Tägliche Integritätsprüfung um', { placeholder: 'HH:MM' }, 'Leer = aus'),
    f('keep_jobs_days', 'Aufträge aufbewahren (Tage)', { type: 'number', min: 0, placeholder: '180' }, '0 = unbegrenzt'),
    f('keep_audit_days', 'Protokoll und Wiederherstellungen aufbewahren (Tage)', { type: 'number', min: 0, placeholder: '730' }, '0 = unbegrenzt')));
  const mail = savePanel('Benachrichtigungen', grid(
    f('smtp_host', 'SMTP-Server'), f('smtp_port', 'Port', { placeholder: '587' }), f('smtp_user', 'Benutzer'),
    f('smtp_pass', 'Passwort', { type: 'password', autocomplete: 'new-password', placeholder: s.smtp_pass_set ? '(gespeichert)' : '' }),
    f('smtp_from', 'Absender'), f('notify_to', 'Empfänger (durch Komma getrennt)'),
    f('notify_stale_days', 'Warnen nach Tagen ohne Backup', { type: 'number', min: 0, placeholder: '3' })),
    sw('notify_failure', s.notify_failure !== '0', 'Bei fehlgeschlagenen Aufträgen benachrichtigen'),
    h('button', { type: 'button', class: 'btn small', onclick: () => act(() => api('POST', '/api/settings/test-mail'), 'Test-E-Mail gesendet', () => {}) }, 'Gespeicherte Einstellungen testen'),
    title('Monitoring'), f('monitor_token', 'Monitoring-Token', { type: 'password', autocomplete: 'new-password', placeholder: 'Leer = aus' }, 'Mindestens 16 Zeichen für GET /api/monitor mit Authorization: Bearer monitor:<Token>'));
  const pxe = savePanel('Netzwerkstart (PXE)', f('pxe_ip', 'IP-Adresse für PXE', {}, 'Leer = automatisch'),
    sw('pxe_enabled', s.pxe_enabled === '1', 'PXE-Dienste aktivieren (Serverneustart erforderlich)'),
    sw('pxe_dhcp', s.pxe_dhcp !== '0', 'proxyDHCP beantworten'));
  const userForm = h('form', { onsubmit: (e) => e.preventDefault() }, h('div', { class: 'form-grid' },
    field('Benutzer', h('input', { name: 'name' })),
    field('Passwort (min. 10 Zeichen)', h('input', { name: 'password', type: 'password' })),
    field('Rolle', h('select', { name: 'role' }, h('option', { value: 'viewer' }, 'Nur lesen'), h('option', { value: 'operator' }, 'Operator (sichern, Dateien wiederherstellen)'), h('option', { value: 'admin' }, 'Administrator')))),
    h('button', { class: 'btn', onclick: () => act(() => api('POST', '/api/users', formData(userForm)), 'Benutzer angelegt') }, icon('plus'), 'Anlegen'));
  const drForm = h('form', { onsubmit: (e) => e.preventDefault() }, h('div', { class: 'form-grid' },
    field('Passwort der Server-Sicherung', h('input', { name: 'passphrase', type: 'password', autocomplete: 'new-password', placeholder: dr.passphrase_set ? '(gespeichert – nur zum Ändern ausfüllen)' : 'mindestens 12 Zeichen' }),
      'Wird zum Wiederherstellen gebraucht – getrennt vom Server aufbewahren!'),
    field('Täglich um', h('input', { name: 'time', value: dr.time, placeholder: '02:15' }))));
  const last = dr.last;
  const drCard = card('Server-Sicherung (Notfall-Wiederherstellung)',
    h('p', { class: 'small' }, 'Sichert Datenbank, Schlüssel und Zertifikat dieses Servers verschlüsselt in jeden Speicherort. Ohne diese Daten sind die Backups bei einem Ausfall des Servers nicht lesbar.'),
    !dr.passphrase_set ? h('div', { class: 'callout bad' }, icon('alert'), 'Noch nicht eingerichtet: Passwort festlegen, damit die Server-Sicherung täglich läuft.')
      : last ? h('div', { class: 'callout ' + (last.ok && last.offsite ? 'ok' : last.ok ? 'warn' : 'bad') }, icon(last.ok ? 'check' : 'alert'), `${dt(last.time)}: ${last.message}`)
        : h('div', { class: 'callout warn' }, icon('alert'), 'Noch keine Server-Sicherung gelaufen.'),
    drForm,
    h('div', { class: 'actions' },
      h('button', { class: 'btn primary', onclick: () => { const x = formData(drForm); act(() => api('PUT', '/api/server-backup', x), 'Gespeichert'); } }, icon('check'), 'Speichern'),
      dr.passphrase_set ? h('button', { class: 'btn', onclick: () => act(() => api('POST', '/api/server-backup/run'), 'Server-Sicherung geschrieben') }, icon('play'), 'Jetzt sichern') : null,
      dr.passphrase_set ? h('a', { class: 'btn', href: '/api/server-backup/download' }, icon('download'), 'Herunterladen') : null),
    fold('Wiederherstellen auf einem neuen Server',
    h('p', { class: 'small' }, 'bastion-server.exe auf den neuen Server kopieren, dann (als Administrator):'),
    copyBox(`bastion-server.exe restore -from "\\\\NAS\\Backups\\Bastion" -data C:\\BastionData`),
    copyBox('bastion-server.exe -install-service -data C:\\BastionData'),
    h('p', { class: 'small muted' }, '-from: Ordner eines Speicherorts (die neueste Sicherung wird gewählt) oder eine .bsb-Datei. Neuere Backups aus den Speicherorten werden beim ersten Start automatisch übernommen. Den neuen Server unter derselben Adresse (IP/Name) betreiben, dann verbinden sich alle Agents von selbst.')));
  const sections = [
    ['Server und Agents', server],
    ['Webzertifikat', certificatePanel(cert, s)],
    ['Backups und Aufträge', backup],
    ['Benachrichtigungen', mail],
    ['Netzwerkstart', pxe],
    ['Server-Sicherung', drCard],
    ['Benutzer', card('Benutzer',
        table([['Name', (u) => u.name], ['Rolle', (u) => u.role], ['', (u) => u.name !== state.me.name ? h('button', { class: 'btn small danger-o', onclick: () => confirmBox('Benutzer löschen', `„${u.name}“ wirklich löschen?`, 'Löschen', () => api('DELETE', '/api/users/' + u.id), true) }, icon('trash'), 'Löschen') : h('span', { class: 'muted small' }, 'Sie'), 'right']], users),
        h('h3', {}, 'Neuer Benutzer'), userForm, h('h3', {}, 'Eigenes Passwort'), passwordForm())],
    ['Wartung', h('div', {}, retention, card('Manuelle Wartung',
        h('p', {}, d.repo?.message || 'Noch keine Bereinigung gelaufen.'),
        d.repo?.time ? h('p', { class: 'small muted' }, 'Stand ' + dt(d.repo.time)) : null,
        d.scrub ? h('p', {}, 'Integritätsprüfung: ', d.scrub.message, ' (' + dt(d.scrub.time) + ')') : null,
        h('div', { class: 'actions' },
          h('button', { class: 'btn', onclick: () => act(() => api('POST', '/api/maintenance/gc'), 'Bereinigung gestartet', () => {}) }, icon('trash'), 'Jetzt bereinigen'),
          h('button', { class: 'btn', onclick: () => act(() => api('POST', '/api/maintenance/scrub'), 'Prüfung gestartet', () => {}) }, icon('shield'), 'Integrität prüfen')),
        h('p', { class: 'small muted' }, 'Die Bereinigung löscht Daten, die zu keinem Backup mehr gehören – je Speicherort. Die Integritätsprüfung entschlüsselt und prüft alle gespeicherten Blöcke.')))],
    ['Protokoll', card('Protokoll der Verwaltung', table([
      ['Zeit', (a) => dt(a.time)], ['Benutzer', (a) => a.user], ['Aktion', (a) => h('code', {}, a.action)], ['Details', (a) => h('span', { class: 'small' }, a.detail)]], audit.slice(0, 100)))],
  ];
  const tabs = h('div', { class: 'settings-nav', role: 'group', 'aria-label': 'Einstellungsbereiche' });
  const search = h('input', { type: 'search', 'aria-label': 'Einstellungen suchen', placeholder: 'Einstellung suchen' });
  const found = h('small', { role: 'status', hidden: true });
  // Only index static labels. Avoid indexing values, certificate data and audit logs.
  const labels = sections.map(([title, panel]) => [title, ...[...panel.querySelectorAll('h2, h3, label.field > span, label.check')]
    .map(node => node.textContent)].join(' ').toLowerCase());
  const icons = ['server', 'shield', 'calendar', 'send', 'monitor', 'life', 'gear', 'refresh', 'list'];
  const switchSection = (index) => {
    settingsSection = index;
    sections.forEach(([, panel], i) => {
      panel.classList.toggle('hidden', i !== index);
      tabs.children[i].classList.toggle('active', i === index);
      tabs.children[i].setAttribute('aria-pressed', String(i === index));
    });
  };
  sections.forEach(([label], i) => tabs.append(h('button', { onclick: () => switchSection(i) }, icon(icons[i]), label)));
  search.oninput = () => {
    const term = search.value.toLowerCase().trim();
    const matches = [];
    labels.forEach((text, i) => {
      tabs.children[i].hidden = !text.includes(term);
      if (text.includes(term)) matches.push(i);
    });
    found.hidden = !term;
    found.textContent = matches.length ? matches.length + ' passende Bereiche' : 'Kein passender Bereich';
    if (matches.length && !matches.includes(settingsSection)) switchSection(matches[0]);
  };
  search.onkeydown = e => { if (e.key === 'Enter') tabs.querySelector('button.active:not([hidden])')?.focus(); };
  switchSection(settingsSection);
  return h('div', {}, pageHead('Einstellungen', null,
      !dr.passphrase_set ? h('button', { class: 'btn small', onclick: () => {
        search.value = ''; search.oninput();
        switchSection(sections.findIndex(([,panel]) => panel === drCard));
      } }, icon('alert'), 'Server-Sicherung einrichten') : null),
    h('div', { class: 'settings-layout' }, h('div', { class: 'settings-picker' }, search, found, tabs),
      h('div', { class: 'settings-content' }, sections.map(([, panel]) => panel))));
}

function passwordForm() {
  const form = h('form', { onsubmit: (e) => e.preventDefault() }, h('div', { class: 'form-grid' },
    field('Altes Passwort', h('input', { name: 'old', type: 'password' })),
    field('Neues Passwort', h('input', { name: 'new', type: 'password' }))),
    h('button', { class: 'btn', onclick: () => act(() => api('POST', '/api/password', formData(form)), 'Passwort geändert', () => form.reset()) }, 'Ändern'));
  return form;
}
