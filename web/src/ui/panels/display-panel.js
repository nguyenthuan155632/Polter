// The display popover: the host's displays (switch, open in a new tab, remove or add a
// virtual one), the windows that can be shared on their own (macOS hosts) with how they are
// sized on touch screens, or the row that has one chosen at the computer (GNOME and KDE on
// Wayland), the fit/actual size choice and the resolution controls.
import { byId, make } from '../../core/dom.js';
import { hostRequest } from '../../core/http.js';
import { modeChangeCounter, mountMacModeControls, mountWindowsModeControls } from '../../display/mode-controls.js';
import { matchTargetFor } from '../../display/resolution.js';
import { t } from '../../i18n/translate.js';
import { addVirtualRow, displayReshaped, displayRow, fetchWindows, listFingerprint, pickWindowRow, sizeLine, windowRow } from './display-rows.js';
import { choiceRow } from './fields.js';

/** Wait before telling a Windows user that the driver may ask for approval. */
const DRIVER_HINT_DELAY_MS = 1000;

const BROKEN_LINKS = new Set(['failed', 'disconnected', 'closed']);

export function mountDisplayPanel(popover, deps) {
  const { viewport, touchUi, getHost, setHost, getDisplay, setDisplay, getPrefs, getSession } = deps;
  const { getSelectionGeneration: ticket, isSelectionCurrent: holds, showToast, getWindow } = deps;
  const button = byId('display-button');
  let addingVirtual = false;
  // Brings the open popover up to date with a display changed by an earlier popover's controls.
  let refreshOpen = null;

  /** Stores a display that the mode controls changed; answers whether to reconnect. */
  function adoptDisplay(updated, applied) {
    const host = getHost();
    if (host?.displays) {
      setHost({ ...host, displays: host.displays.map((display) => (display.id === updated.id ? updated : display)) });
    }
    setDisplay(updated);
    deps.refreshBadges();
    if (!touchUi && getPrefs()) viewport.setViewMode(getPrefs().view);
    const session = getSession();
    return applied && (updated.reconnectRequired || !session?.id || BROKEN_LINKS.has(session?.pc?.connectionState));
  }

  async function removeVirtual(display, removeButton, report) {
    const asked = ticket();
    try {
      await hostRequest(`/api/displays/${encodeURIComponent(display.id)}`, 'DELETE');
      if (!holds(asked)) return;
      popover.close();
      if (getDisplay()?.id !== display.id) return;
      const host = await hostRequest('/api/status');
      if (!holds(asked)) return;
      setHost(host);
      const next = host.displays.find((item) => item.primary) || host.displays[0];
      if (next) {
        await deps.selectDisplay(next, true);
      } else {
        history.replaceState(null, '', '/');
        await deps.load();
      }
    } catch (error) {
      removeButton.disabled = false;
      report(error.message);
    }
  }

  async function addVirtual(platform, report) {
    addingVirtual = true;
    const asked = deps.beginSelection();
    popover.close();
    const driverHint =
      platform === 'windows' && showToast
        ? setTimeout(() => holds(asked) && showToast(t('displays.driverHint'), 8000), DRIVER_HINT_DELAY_MS)
        : null;
    try {
      const created = await hostRequest('/api/displays', 'POST', matchTargetFor(platform));
      if (holds(asked)) await deps.selectDisplay(created, true, asked);
    } catch (error) {
      if (!holds(asked)) return;
      if (showToast) showToast(error.message, 5000);
      else report(error.message);
    } finally {
      addingVirtual = false;
      clearTimeout(driverHint);
      const shown = popover.body.querySelector('.screen-add');
      if (shown) shown.disabled = false;
    }
  }

  // How a shared window is sized on this touch screen; changing it refits the shown window.
  function windowTextChoice() {
    const box = make('div', null, 'window-text');
    const choice = choiceRow(
      t('windows.text'),
      [['sharp', t('windows.sharp')], ['large', t('windows.large')]],
      deps.getWindowText(),
      (picked) => deps.setWindowText(picked),
    );
    box.append(choice.row, make('p', t('windows.textNote'), 'sub'));
    // Only where the host can make a virtual display for it.
    const room = deps.getWindowRoom?.();
    if (typeof room === 'boolean') {
      const roomChoice = choiceRow(
        t('windows.room'),
        [['on', t('windows.roomOn')], ['off', t('windows.roomOff')]],
        room ? 'on' : 'off',
        (picked) => deps.setWindowRoom(picked === 'on'),
      );
      const saver = deps.getPrefs?.()?.dataSaver === true;
      box.append(roomChoice.row, make('p', t(saver ? 'windows.roomSaver' : 'windows.roomNote'), 'sub'));
    }
    return box;
  }

  // Shown while the shared window is on a virtual display: where it is, and the way back.
  function roomNotice() {
    if (getWindow()?.virtualDisplay !== true || !deps.bringWindowBack) return [];
    const back = make('button', t('windows.bringBack'));
    back.type = 'button';
    back.onclick = () => {
      popover.close();
      deps.bringWindowBack();
    };
    const row = make('div', null, 'field window-in-room');
    row.append(make('span', t('windows.inRoom')), back);
    return [row];
  }

  // The "Windows" section: read afresh at every opening, the shared window marked.
  async function showWindows(box) {
    const heading = make('div', t('windows.heading'), 'pop-heading');
    const tail = touchUi && deps.getWindowText ? [windowTextChoice()] : [];
    const head = [heading, ...roomNotice()];
    box.replaceChildren(...head, make('p', t('windows.loading'), 'sub'), ...tail);
    const asked = ticket();
    let windows;
    try {
      windows = await fetchWindows();
    } catch (error) {
      if (box.isConnected) box.replaceChildren(...head, make('p', error.message, 'sub display-error'), ...tail);
      return;
    }
    if (!holds(asked) || !box.isConnected) return;
    const current = getWindow()?.id;
    const rows = windows.map((shared) =>
      windowRow(shared, shared.id === current, () => {
        if (shared.id === getWindow()?.id) return;
        popover.close();
        deps.selectWindow(shared);
      }),
    );
    box.replaceChildren(...head, ...(rows.length ? rows : [make('p', t('windows.none'), 'sub')]), ...tail);
  }

  // Hosts where the window is chosen at the computer list none: one row starts that choice,
  // below the window shared now when it was chosen that way. The row waits while the host
  // does, also in a popover opened meanwhile; a refusal is shown by the picker.
  function showPicker(box) {
    const heading = make('div', t('windows.heading'), 'pop-heading');
    const shared = getWindow();
    const current = shared?.picked ? [windowRow(shared, true, () => {})] : [];
    const waiting = () => Boolean(deps.isPickingWindow?.());
    const follow = async (picked) => {
      const shown = await picked;
      if (!box.isConnected) return;
      if (shown) popover.close();
      else render();
    };
    function render() {
      const row = pickWindowRow(waiting(), () => {
        if (waiting()) return;
        const picked = deps.pickWindow();
        render();
        follow(picked);
      });
      box.replaceChildren(heading, ...current, row);
    }
    render();
    // A call while a choice waits joins it.
    if (waiting()) follow(deps.pickWindow());
  }

  async function fill(body) {
    const snapshot = getHost();
    const list = make('div', null, 'display-list');
    body.append(list);
    const clearError = () => list.querySelectorAll('.display-error').forEach((node) => node.remove());
    const report = (message) => {
      clearError();
      list.append(make('p', message, 'sub display-error'));
    };

    const showList = (host) => {
      // While a window is shared no display is current: picking one shows all of it again.
      const current = getWindow() ? null : getDisplay()?.id;
      const rows = (host.displays || []).map((display) =>
        displayRow(display, display.id === current, {
          onPick: () => {
            if (display.id === getDisplay()?.id && !getWindow()) return;
            popover.close();
            deps.selectDisplay(display, true);
          },
          onRemove: (removeButton) => {
            clearError();
            removeButton.disabled = true;
            removeVirtual(display, removeButton, report);
          },
        }),
      );
      const offerVirtual = host.virtualDisplays !== false && !(host.displays || []).some((display) => display.isVirtual);
      if (offerVirtual) {
        rows.push(
          addVirtualRow(addingVirtual, (add) => {
            if (addingVirtual) return;
            clearError();
            add.disabled = true;
            addVirtual(host.platform, report);
          }),
        );
      }
      list.replaceChildren(make('div', t('displays.heading'), 'pop-heading first'), ...rows);
    };
    const showActiveSize = (display) => {
      const meta = list.querySelector('.screen-row.active .screen-size');
      if (meta) meta.textContent = sizeLine(display);
    };

    // The cached host status is shown at once; a fresh one follows below.
    showList(snapshot);
    if (snapshot.windowSharing === true) {
      const windowBox = make('div', null, 'window-list');
      body.append(windowBox);
      if (snapshot.windowPicker === true && deps.pickWindow) showPicker(windowBox);
      else showWindows(windowBox);
    }

    const withModes = !deps.phoneUi && snapshot.displayModes !== false;
    let modeBox = null;
    let detachModes = () => {};
    const modesBusy = () => Boolean(modeBox?.querySelector('fieldset:disabled'));
    const showModes = (host) => {
      if (!modeBox) return;
      detachModes();
      modeBox.replaceChildren();
      const asked = ticket();
      const changed = (updated, applied) => {
        if (!holds(asked) || getDisplay()?.id !== updated.id) return;
        const reconnect = adoptDisplay(updated, applied);
        if (list.isConnected) showActiveSize(updated);
        else if (applied) refreshOpen?.(updated);
        if (reconnect) return deps.connect();
      };
      detachModes =
        host.platform === 'windows'
          ? mountWindowsModeControls(modeBox, getDisplay(), changed, () => getSession()?.id)
          : mountMacModeControls(modeBox, getDisplay().id, changed, host);
    };
    refreshOpen = (updated) => {
      if (!list.isConnected || getDisplay()?.id !== updated.id) return;
      showActiveSize(updated);
      if (!modesBusy()) showModes(getHost());
    };
    popover.untilRetired(() => {
      detachModes();
      refreshOpen = null;
    });

    if (!touchUi || withModes) {
      const controls = make('div', null, 'display-controls');
      body.append(make('div', null, 'pop-rule'), controls);
      if (!touchUi) {
        const scale = choiceRow(
          t('displays.scale'),
          [['fit', t('displays.fit')], ['actual', t('displays.actual')]],
          viewport.viewMode,
          (mode) => {
            const prefs = getPrefs();
            if (!prefs) return;
            prefs.view = mode;
            deps.save();
            viewport.setViewMode(mode);
          },
        );
        controls.append(scale.row);
      }
      if (withModes) {
        modeBox = make('div', null, 'mode-host');
        controls.append(modeBox);
        showModes(snapshot);
      }
    }

    // Fetches the host status again and redraws what changed, unless the user acted meanwhile.
    const asked = ticket();
    const fingerprint = listFingerprint(snapshot);
    const modeChanges = modeChangeCounter();
    let fresh;
    try {
      fresh = await hostRequest('/api/status');
      if (!holds(asked) || !list.isConnected) return;
      if (modeChanges !== modeChangeCounter() || modesBusy()) return;
      setHost(fresh);
    } catch (error) {
      if (list.isConnected) list.append(make('p', error.message, 'sub'));
      return;
    }
    const shown = getDisplay();
    if (!shown) return;
    const latest = (fresh.displays || []).find((display) => display.id === shown.id);
    const reshaped = Boolean(latest) && displayReshaped(shown, latest);
    if (reshaped) {
      setDisplay(latest);
      deps.refreshBadges();
      if (!touchUi) viewport.setViewMode(getPrefs().view);
    }
    if (listFingerprint(fresh) !== fingerprint) showList(fresh);
    if (reshaped) showModes(fresh);
  }

  button.onclick = () => {
    if (popover.open(t('bar.display'), button)) fill(popover.body);
  };
}
