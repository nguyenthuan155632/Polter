// The host update button of the control bar and its popover.
import { byId, make } from '../../core/dom.js';
import { hostRequest } from '../../core/http.js';
import { t } from '../../i18n/translate.js';

/** States in which the host is working on the installation. */
const WORKING_STATES = ['downloading', 'verifying', 'installing'];
/** States that keep the button on screen even when no version is named. */
const NOTABLE_STATES = ['available', 'error', ...WORKING_STATES];
/** Fill of the button's ring while the progress is not known. */
const RING_PLACEHOLDER = 30;

const percentOf = (update) => Math.round(Math.min(1, Math.max(0, Number(update?.progress) || 0)) * 100);

function progressBar(update) {
  const percent = percentOf(update);
  const fill = make('div', null, 'upgrade-bar');
  if (update.state === 'downloading') fill.style.width = `${percent}%`;
  else fill.classList.add('indeterminate');
  const track = make('div', null, 'upgrade-track');
  track.append(fill);
  const box = make('div', null, 'upgrade-progress');
  box.append(track, make('div', t(`upgrade.${update.state}`, { version: update.available, pct: percent }), 'upgrade-state'));
  return box;
}

function updateCard(update, onInstall) {
  const working = WORKING_STATES.includes(update.state);
  const head = make('div', null, 'upgrade-head');
  head.append(
    make('span', t('upgrade.heading'), 'upgrade-title'),
    make('span', update.available ? `v${update.available}` : '', 'upgrade-tag'),
  );
  const card = make('div', null, 'upgrade-card');
  card.append(head);
  if (update.notes) card.append(make('div', update.notes, 'upgrade-notes'));
  if (working) card.append(progressBar(update));
  if (update.state === 'error') card.append(make('div', update.error || t('upgrade.failed'), 'upgrade-error'));
  if (!working) {
    const install = make('button', t('upgrade.install'), 'upgrade-go');
    install.onclick = () => {
      install.disabled = true;
      onInstall();
    };
    card.append(install);
  }
  return card;
}

export function createUpdatePanel({ popover, onHostUpdate }) {
  const button = byId('update-button');
  let update = null;

  // Starts the installation; the host's answer, or the failure, becomes the next state.
  async function install() {
    const asked = update;
    try {
      const { update: next } = await hostRequest('/api/update/install', 'POST');
      onHostUpdate(next);
    } catch (error) {
      onHostUpdate({ ...asked, state: 'error', error: error.message });
    }
  }

  const fillPopover = () => popover.body.replaceChildren(updateCard(update, install));

  /** Shows the host's update state on the button, and in the popover when it is open. */
  function refresh(next) {
    update = next;
    const state = update?.state || 'available';
    button.hidden = !(update && (update.available || NOTABLE_STATES.includes(state)));
    button.dataset.state = state;
    button.style.setProperty('--update-progress', state === 'downloading' ? percentOf(update) : RING_PLACEHOLDER);
    button.title = t('upgrade.buttonHint', { version: update?.available || '' });
    if (!popover.isShowing(button)) return;
    if (update) fillPopover();
    else popover.close();
  }

  button.onclick = () => {
    if (update && popover.open(t('upgrade.heading'), button)) fillPopover();
  };

  return { refresh };
}
