// Verwaltung › Rettungssysteme: Boot-Medien, Build-Paket und Upload für WinPE, PXE.
import { h, api, state, note, field, check, block, fold, actions, grid, button, confirm, copyBox, form, openJob, toast } from './ui.js';
import { bytes, newer, when } from './logic.js';

function medium(kind, title, r) {
  const win = kind === 'winpe';
  const image = r[kind];
  const iso = r[kind + '_iso'];
  const built = win ? r.built : r.linux_built;
  const agent = win ? r.agent_win : r.agent_linux;
  const other = (image || iso) && built?.agent && agent && built.agent !== agent;
  // Ab dieser Fassung holt es sich beim Start die aktuelle vom Server
  const renews = built?.agent && !newer('0.8.0+rc11', built.agent);
  const old = other && !renews && !newer(built.agent, agent);
  const rows = [['Boot-ISO', iso ? 'Vorhanden' : 'Fehlt']];
  if (built?.time) rows.push(['Erstellt', when(built.time) + (built.source === 'upload' ? ', hochgeladen' : '')]);
  if (built?.agent) rows.push(['Agent', built.agent + (old ? ` (aktuell: ${agent})` : other && !newer(built.agent, agent) ? `, holt beim Start ${agent}` : other ? ` (neuer als der Server: ${agent})` : '')]);
  if (!win && iso) rows.push(['Server-Adresse', r.linux_server]);
  if (built?.drivers) rows.push(['Treiber', 'Zusatztreiber enthalten']);
  return h('section', { class: 'block' },
    h('h3', {}, title, old ? state('warn', 'Agent veraltet') : image && iso ? state('ok', 'Bereit') : image || iso ? state('warn', 'Unvollständig') : state('off', 'Nicht eingerichtet')),
    h('dl', {}, rows.map(([k, v]) => h('div', {}, h('dt', {}, k), h('dd', {}, v)))),
    actions(iso ? h('a', { class: 'button', href: `/api/rescue/file/bastion-rescue-${kind}.iso`, download: true }, 'ISO herunterladen') : null,
      win ? h('a', { class: 'button', href: '/api/rescue/kit/winpe', download: true }, 'Build-Paket herunterladen') : null,
      win && r.can_build ? button('Auf dem Server erstellen', () => confirm('WinPE neu erstellen', 'Der Server erstellt Image und ISO mit dem aktuellen Agent. Die bisherigen Dateien bleiben bis zum Erfolg erhalten.', 'Erstellen',
        async () => openJob((await api('rescue/build', 'POST')).job_id))) : null));
}

function upload(reload) {
  const file = h('input', { type: 'file', name: 'file', required: true, accept: '.zip' });
  const fill = h('div');
  const status = h('small');
  const meter = h('div', { hidden: true, class: 'form' }, h('div', { class: 'bar' }, fill), status);
  return block('WinPE hochladen', form([
    field('Archiv aus dem Build-Paket', file, 'bastion-rescue-winpe-upload.zip'), meter,
  ], 'Hochladen', () => new Promise((resolve, reject) => {
    const x = new XMLHttpRequest();
    x.open('POST', '/api/rescue/upload');
    x.setRequestHeader('X-Bastion', '1');
    x.setRequestHeader('Content-Type', 'application/octet-stream');
    const fail = (text) => { meter.hidden = true; reject(new Error(text)); };
    x.upload.onprogress = (e) => {
      if (!e.lengthComputable) return;
      fill.style.width = 100 * e.loaded / e.total + '%';
      status.textContent = e.loaded === e.total ? 'Wird geprüft …' : `${bytes(e.loaded)} von ${bytes(e.total)}`;
    };
    x.onload = () => {
      if (x.status !== 200) return fail(x.responseText.trim() || 'API-Fehler ' + x.status);
      let answer;
      try { answer = JSON.parse(x.responseText); } catch { return fail('Unerwartete Antwort des Servers. Bitte prüfen, ob das Archiv übernommen wurde.'); }
      toast(answer.ok);
      resolve();
      reload();
    };
    x.onerror = () => fail('Verbindung getrennt. Das Archiv wurde nicht übernommen.');
    meter.hidden = false;
    fill.style.width = '0';
    status.textContent = 'Upload läuft …';
    x.send(file.files[0]);
  }), { left: true }),
  fold('So entsteht das Archiv', h('ol', {},
    h('li', {}, 'Build-Paket herunterladen und auf einem Windows-PC entpacken. Er braucht keine Verbindung zum Backup-Server.'),
    h('li', {}, h('code', {}, 'bauen.cmd'), ' als Administrator ausführen.'),
    h('li', {}, 'Das erzeugte Archiv hier hochladen. Der Server nimmt nur Archive aus seinem eigenen Build-Paket an.'))));
}

function pxe(r, settings, reload) {
  const { on, ip, errors } = r.pxe;
  const loads = 'http://' + (ip || 'SERVER') + ':8080/pxe/boot.ipxe';
  return h('section', { class: 'block' },
    h('h3', {}, 'Netzwerkstart (PXE)', !on ? state('off', 'Aus') : errors.length ? state('bad', 'Gestört') : state('ok', 'Läuft auf ' + ip)),
    h('p', {}, 'Rechner starten das Rettungssystem für Windows und Linux über das Netz, ohne USB-Stick.'),
    errors.length ? note('bad', errors.map((e) => h('div', {}, e))) : null,
    form([
      check(h('input', { type: 'checkbox', name: 'pxe_enabled', checked: settings.pxe_enabled === '1' }), 'Netzwerkstart einschalten'),
      h('small', {}, 'Rechner, die zuerst vom Netz starten, landen dann bei jedem Start im Rettungssystem.'),
      fold('Erweitert',
        grid(field('IP-Adresse', h('input', { name: 'pxe_ip', value: settings.pxe_ip || '', placeholder: 'Automatisch' }), 'Adresse des Backup-Servers im Netz der Rechner.')),
        check(h('input', { type: 'checkbox', name: 'pxe_dhcp', checked: settings.pxe_dhcp !== '0' }), 'Rechnern den Startserver nennen (proxyDHCP)'),
        h('p', {}, 'Der vorhandene DHCP-Server bleibt unverändert. Soll er den Startserver selbst nennen, proxyDHCP ausschalten und dort eintragen:'),
        h('dl', {}, [['Option 66', ip || 'Adresse dieses Servers'], ['Option 67, UEFI', 'shimx64.efi'], ['Option 67, altes BIOS', 'undionly.kpxe'], ['Option 67, Benutzerklasse iPXE', loads]]
          .map(([k, v]) => h('div', {}, h('dt', {}, k), h('dd', {}, v))))),
    ], 'Speichern', async (v) => {
      await api('settings', 'PUT', { pxe_enabled: v.pxe_enabled ? '1' : '0', pxe_dhcp: v.pxe_dhcp ? '1' : '0', pxe_ip: v.pxe_ip.trim() });
      toast('Gespeichert');
      reload();
    }, { left: true }));
}

export async function rescuePage(el) {
  const load = async () => {
    const [r, settings] = await Promise.all([api('rescue-status'), api('settings')]);
    const out = r.data_dir + (r.data_dir.includes('\\') ? '\\' : '/') + 'rescue';
    el.replaceChildren(
      h('div', { class: 'media' }, medium('linux', 'Windows und Linux', r), medium('winpe', 'Nur Windows (WinPE)', r)),
      pxe(r, settings, load),
      upload(load),
      block('WinPE ohne Build-Paket erstellen',
        r.can_build ? h('p', {}, (r.drivers ? 'Zusatztreiber werden eingebunden aus ' : 'Zusatztreiber für WinPE ablegen in '), h('code', {}, out + '\\drivers')) : null,
        fold('Befehl (Windows mit ADK)', copyBox(`.\\rescue\\winpe\\build.ps1 -Server ${r.server} -Fingerprint ${r.fingerprint} -Agent .\\dist\\windows-amd64\\bastion-agent.exe -Out "${out}"`))));
  };
  await load();
}
