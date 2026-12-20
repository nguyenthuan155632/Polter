// The hub page, opened on the host computer itself (a Linux host has no window of its own):
// the links to share with their QR codes, the Direct Network switch, who is connected, the
// displays, the other computers of the tailnet, and what the host reports as not working.
import { copyText, make } from '../core/dom.js';
import { hostRequest } from '../core/http.js';
import { currentLanguage, startLanguageTracking, t } from '../i18n/translate.js';
import { wakeSection } from '../ui/panels/wake-list.js';
import { composeTroubleshootPrompt } from '../ui/troubleshoot.js';
import { approvalOf, displayLine, loginSwitch, portFrom, problemsOf, qrSource, shareLinks, sortedPeers } from './hub-model.js';

const REFRESH_MS = 4000;
const root = document.getElementById('hub');
let status = null;
let autostart = null;
let busy = false;

const note = make('p', null, 'hub-note');
note.setAttribute('role', 'status');
let noteTimer = 0;
function showNote(text, ms = 4000) {
  note.textContent = text;
  clearTimeout(noteTimer);
  noteTimer = setTimeout(() => (note.textContent = ''), ms);
}

function section(heading, ...children) {
  const box = make('section', null, 'hub-section');
  if (heading) box.append(make('h2', heading));
  box.append(...children.filter(Boolean));
  return box;
}

function button(text, onclick, className) {
  const node = make('button', text, className);
  node.type = 'button';
  node.onclick = onclick;
  return node;
}

function copyButton(text, label = t('hub.copyLink'), done = t('hub.copied')) {
  const node = button(label, async () => {
    if (!(await copyText(text))) return;
    node.textContent = done;
    setTimeout(() => (node.textContent = label), 1500);
  });
  return node;
}

// QR pictures by link, kept across refreshes so they are not drawn again.
const qrImages = new Map();
function qrImage(url) {
  if (!qrImages.has(url)) {
    const image = make('img', null, 'hub-qr');
    image.alt = '';
    image.src = qrSource(url);
    qrImages.set(url, image);
  }
  return qrImages.get(url);
}

/** A link to share: its QR code, the address and a copy button. */
function shareCard(title, url) {
  const card = make('div', null, 'hub-card');
  const qr = qrImage(url);
  const text = make('div', null, 'hub-card-text');
  text.append(make('strong', title), make('code', url), copyButton(url));
  card.append(qr, text);
  return card;
}

async function change(path, wanted) {
  if (busy) return;
  busy = true;
  try {
    await hostRequest(path, 'POST', wanted);
  } catch (error) {
    showNote(error.message, 6000);
  } finally {
    busy = false;
  }
  await refresh();
}

const changeDirect = (wanted) => change('/api/direct', wanted);

function directControls(links) {
  const row = make('div', null, 'hub-row');
  const toggle = make('input');
  toggle.type = 'checkbox';
  toggle.checked = links.directOn;
  toggle.onchange = () => changeDirect({ enabled: toggle.checked });
  const label = make('label', null, 'hub-switch');
  label.append(toggle, make('span', t('hub.direct')));
  row.append(label);
  if (links.directOn) {
    const port = make('input', null, 'hub-port');
    port.inputMode = 'numeric';
    port.value = links.port ?? '';
    port.setAttribute('aria-label', t('hub.port'));
    port.title = t('hub.port');
    const apply = button(t('hub.apply'), () => {
      const wanted = portFrom(port.value);
      if (wanted === null) showNote(t('hub.portInvalid'), 6000);
      else changeDirect({ port: wanted });
    });
    row.append(port, apply, button(t('hub.newToken'), () => changeDirect({ rotateToken: true }), 'hub-quiet'));
  }
  return row;
}

function shareSection(links) {
  const cards = make('div', null, 'hub-cards');
  if (links.tailscale) cards.append(shareCard('Tailscale', links.tailscale));
  for (const row of links.direct) cards.append(shareCard(`${t('hub.direct')} · ${row.label}`, row.url));
  const notes = [];
  if (!links.tailscale) notes.push(make('p', links.tailscaleProblem || t('hub.connecting'), links.tailscaleProblem ? 'hub-warn' : 'sub'));
  if (links.directError) notes.push(make('p', links.directError, 'hub-warn'));
  if (links.noInterface) notes.push(make('p', t('hub.noInterface'), 'hub-warn'));
  if (!links.directOn) notes.push(make('p', t('hub.directNote'), 'sub'));
  return section(t('hub.title'), make('p', t('hub.scanOrCopy'), 'sub'), cards, ...notes, directControls(links));
}

function devicesSection(peers) {
  const list = make('div', null, 'hub-list');
  for (const peer of peers) {
    const row = make('div', null, 'hub-peer');
    const open = make('a', t('hub.open'), 'hub-open');
    open.href = peer.url;
    open.target = '_blank';
    open.rel = 'noopener';
    row.append(make('span', peer.name), make('span', t(peer.online ? 'hub.online' : 'hub.offline'), 'sub'), open);
    list.append(row);
  }
  if (!peers.length) list.append(make('p', t('hub.noDevices'), 'sub'));
  const wake = wakeSection(status?.wakeablePeers, { getHost: () => status, showToast: showNote });
  return section(t('hub.devices'), list, wake);
}

function footer(problems) {
  const state = loginSwitch(status, autostart);
  const login = make('input');
  login.type = 'checkbox';
  login.checked = state.checked;
  login.disabled = !state.changeable;
  login.onchange = () => change('/api/autostart', { enabled: login.checked });
  const label = make('label', null, 'hub-switch');
  label.append(login, make('span', t('hub.launchAtLogin')));
  if (state.reason) label.title = state.reason;
  const brief = composeTroubleshootPrompt({
    diag: { context: 'Hub', error: problems.map(([, text]) => text).join(' | ') || status.networkError || 'none' },
    language: currentLanguage(),
    userAgent: navigator.userAgent,
    href: location.href,
    host: status,
    connStates: { ice: 'none', conn: 'none' },
  });
  const row = make('div', null, 'hub-row');
  row.append(label, copyButton(brief, t('help.copy'), t('help.copied')));
  if (!autostart || state.changeable) return row;
  const box = make('div');
  box.append(row, make('p', t('hub.loginNoService'), 'sub'));
  return box;
}

function render(peers) {
  const links = shareLinks(status);
  const problems = problemsOf(status);
  const head = make('header', null, 'hub-head');
  const count = Number(status.connections) || 0;
  head.append(make('h1', status.name || 'Polter'), make('span', count ? t('hub.connected', { count }) : t('hub.ready'), 'hub-chip'));
  const parts = [head];
  const approval = approvalOf(status);
  if (problems.length || approval) {
    const list = make('ul', null, 'hub-problems');
    if (approval) list.append(make('li', t(approval)));
    for (const [, text] of problems) list.append(make('li', text));
    parts.push(section(t('hub.problems'), list));
  }
  parts.push(shareSection(links));
  const displays = make('ul', null, 'hub-plain');
  for (const display of status.displays ?? []) displays.append(make('li', displayLine(display)));
  parts.push(section(t('displays.heading'), displays), devicesSection(peers), footer(problems), note);
  root.replaceChildren(...parts);
}

async function refresh() {
  // Typing a port is not interrupted by the next refresh.
  if (root.contains(document.activeElement) && document.activeElement.matches('input:not([type])')) return;
  try {
    status = await hostRequest('/api/status');
    const [peers, login] = await Promise.all([
      hostRequest('/api/peers').then((answer) => answer.peers, () => []),
      hostRequest('/api/autostart').catch(() => null),
    ]);
    autostart = login;
    render(sortedPeers(peers));
  } catch (error) {
    root.replaceChildren(make('p', error.message, 'hub-warn'), note);
  }
}

startLanguageTracking();
refresh();
setInterval(() => busy || refresh(), REFRESH_MS);
