// The host update button of the control bar and its popover.
import { byId, make } from '../../core/dom.js';
import { hostRequest } from '../../core/http.js';
import { t } from '../../i18n/translate.js';

const BUSY_STATES = ['downloading', 'verifying', 'installing'];

export function createUpdatePanel({ popover, onHostUpdate }) {
  let update = null;
  const button = byId('update-button');
  const isBusy = () => BUSY_STATES.includes(update?.state);

  /** Shows the host's update state on the button, and in the popover when it is open. */
  function refresh(next) {
    update = next;
    const state = update?.state || 'available';
    button.hidden = !update || !(update.available || ['available', 'downloading', 'verifying', 'installing', 'error'].includes(state));
    button.dataset.state = state;
    const pct = Math.round(Math.min(1, Math.max(0, Number(update?.progress) || 0)) * 100);
    button.style.setProperty('--update-progress', state === 'downloading' ? pct : 30);
    button.title = t('update.buttonTitle', { version: update?.available || '' });
    if (popover.isOpen() && popover.trigger() === button) {
      if (update) render();
      else popover.close();
    }
  }

  function render() {
    if (!update) return;
    const content = popover.content;
    content.replaceChildren();
    const card = make('div', null, 'update-card');
    const header = make('div', null, 'update-head');
    header.append(make('span', t('update.panelTitle'), 'update-title'),
      make('span', update.available ? `v${update.available}` : '', 'update-version'));
    card.append(header);
    if (update.notes) card.append(make('div', update.notes, 'update-notes'));
    if (isBusy()) {
      const wrap = make('div', null, 'update-progress');
      const track = make('div', null, 'update-track');
      const fill = make('div', null, 'update-fill');
      const pct = Math.round(Math.min(1, Math.max(0, Number(update.progress) || 0)) * 100);
      if (update.state === 'downloading') fill.style.width = `${pct}%`;
      else fill.classList.add('indeterminate');
      track.append(fill);
      wrap.append(track, make('div', t('update.' + update.state, { version: update.available, pct }), 'update-status'));
      card.append(wrap);
    }
    if (update.state === 'error') card.append(make('div', update.error || t('update.failed'), 'update-error'));
    if (!isBusy()) {
      const install = make('button', t('update.action'), 'update-install');
      install.onclick = async () => {
        install.disabled = true;
        try {
          const result = await hostRequest('/api/update/install', 'POST');
          onHostUpdate(result.update);
        } catch (error) {
          onHostUpdate({ ...update, state: 'error', error: error.message });
        }
      };
      card.append(install);
    }
    content.append(card);
  }

  button.onclick = () => {
    if (update && popover.open(t('update.panelTitle'), button)) render();
  };

  return { refresh };
}
