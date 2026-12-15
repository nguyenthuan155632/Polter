// The display popover: the host's displays (switch, open in a new tab, remove a virtual
// display, add one), the fit/actual size choice and the resolution controls.
import { byId, make } from '../../core/dom.js';
import { hostRequest } from '../../core/http.js';
import { modeChangeCounter, mountMacModeControls, mountWindowsModeControls } from '../../display/mode-controls.js';
import { matchTargetFor } from '../../display/resolution.js';
import { t } from '../../i18n/translate.js';
import { segmentedField } from './fields.js';

const scaleText = (display) => Number((display.pixelWidth / display.width).toFixed(2)) + '×';
const sizeLine = (display) => `${display.width} × ${display.height} · ${scaleText(display)}`;

export function attachDisplayPanel({
  popover,
  viewport,
  touchUi,
  phoneUi,
  getHost,
  setHost,
  getDisplay,
  setDisplay,
  getPrefs,
  getSession,
  save,
  selectDisplay,
  beginSelection,
  getSelectionGeneration,
  isSelectionCurrent,
  connect,
  load,
  refreshBadges,
  showToast,
}) {
  const { content, slots } = popover;
  let creatingVirtualDisplay = false;

  byId('display-button').onclick = async () => {
    if (!popover.open(t('toolbar.display'), byId('display-button'))) return;
    const listBox = make('div', null, 'display-list');
    content.append(listBox);

    const hostSnapshot = getHost();
    const clearDisplayError = () => listBox.querySelectorAll('.display-error').forEach((node) => node.remove());
    const showDisplayError = (message) => {
      clearDisplayError();
      listBox.append(make('p', message, 'sub display-error'));
    };

    const renderDisplayList = (hostData) => {
      const nodes = [make('div', t('panel.displays'), 'section-label first')];
      const activeDisplay = getDisplay();
      for (const display of hostData.displays || []) {
        const isCurrent = display.id === activeDisplay?.id;
        const row = make('div', null, 'display-row' + (isCurrent ? ' active' : ''));
        const main = make('button', null, 'display-row-main');
        main.type = 'button';
        main.disabled = isCurrent;
        main.setAttribute('aria-pressed', isCurrent ? 'true' : 'false');
        const check = make('span', isCurrent ? '✓' : '', 'display-row-check');
        check.setAttribute('aria-hidden', 'true');
        const info = make('span', null, 'display-row-info');
        info.append(
          make('span', display.name, 'display-row-name'),
          make('span', sizeLine(display), 'display-row-meta'),
        );
        main.append(check, info);
        main.onclick = () => {
          if (display.id === getDisplay()?.id) return;
          popover.close();
          selectDisplay(display, true);
        };

        const actions = make('div', null, 'display-row-actions');
        const link = make('a', '↗', 'display-row-icon');
        link.href = '/display/' + encodeURIComponent(display.id);
        link.target = '_blank';
        link.rel = 'noopener';
        link.title = t('panel.openNewTab');
        link.setAttribute('aria-label', t('panel.openNamedNewTab', { name: display.name }));
        actions.append(link);

        if (display.isVirtual) {
          const remove = make('button', '×', 'display-row-icon danger');
          remove.type = 'button';
          remove.title = t('panel.removeVirtual');
          remove.setAttribute('aria-label', t('panel.removeVirtual'));
          remove.onclick = async () => {
            clearDisplayError();
            remove.disabled = true;
            const removalGeneration = getSelectionGeneration();
            try {
              await hostRequest('/api/displays/' + encodeURIComponent(display.id), 'DELETE');
              if (!isSelectionCurrent(removalGeneration)) return;
              popover.close();
              if (getDisplay()?.id === display.id) {
                const refreshed = await hostRequest('/api/status');
                if (!isSelectionCurrent(removalGeneration)) return;
                setHost(refreshed);
                const fallback = refreshed.displays.find((item) => item.primary) || refreshed.displays[0];
                if (fallback) {
                  await selectDisplay(fallback, true);
                } else {
                  history.replaceState(null, '', '/');
                  await load();
                }
              }
            } catch (error) {
              remove.disabled = false;
              showDisplayError(error.message);
            }
          };
          actions.append(remove);
        }
        row.append(main, actions);
        nodes.push(row);
      }

      if (hostData.virtualDisplays !== false && !(hostData.displays || []).some((display) => display.isVirtual)) {
        const add = make('button', t('panel.addVirtualRow'), 'add-virtual-row');
        add.type = 'button';
        add.title = t('panel.addVirtualTitle');
        add.disabled = creatingVirtualDisplay;
        add.onclick = async () => {
          if (creatingVirtualDisplay) return;
          clearDisplayError();
          creatingVirtualDisplay = true;
          add.disabled = true;
          const creationGeneration = beginSelection();
          popover.close();
          const driverHintTimer =
            hostData.platform === 'windows' && showToast
              ? setTimeout(() => {
                  if (isSelectionCurrent(creationGeneration)) showToast(t('panel.addingVirtualDriver'), 8000);
                }, 1000)
              : null;
          try {
            const created = await hostRequest('/api/displays', 'POST', matchTargetFor(hostData.platform));
            if (!isSelectionCurrent(creationGeneration)) return;
            await selectDisplay(created, true, creationGeneration);
          } catch (error) {
            if (!isSelectionCurrent(creationGeneration)) return;
            if (showToast) showToast(error.message, 5000);
            else showDisplayError(error.message);
          } finally {
            creatingVirtualDisplay = false;
            if (driverHintTimer) clearTimeout(driverHintTimer);
            const activeAdd = content.querySelector('.add-virtual-row');
            if (activeAdd) activeAdd.disabled = false;
          }
        };
        nodes.push(add);
      }
      listBox.replaceChildren(...nodes);
    };

    // The cached host status is shown at once; a fresh one follows below.
    renderDisplayList(hostSnapshot);

    const showModes = !phoneUi && hostSnapshot.displayModes !== false;
    let modeHost = null;
    const updateActiveRow = (updated) => {
      const activeMeta = listBox.querySelector('.display-row.active .display-row-meta');
      if (activeMeta) activeMeta.textContent = sizeLine(updated);
    };
    const renderModeControls = (hostData) => {
      if (!modeHost || !showModes) return;
      slots.disposeModes();
      modeHost.replaceChildren();
      const generation = getSelectionGeneration();
      const modeChanged = (updated, applied) => {
        if (!isSelectionCurrent(generation) || getDisplay()?.id !== updated.id) return;
        const currentHost = getHost();
        if (currentHost?.displays) {
          setHost({
            ...currentHost,
            displays: currentHost.displays.map((display) => (display.id === updated.id ? updated : display)),
          });
        }
        setDisplay(updated);
        refreshBadges();
        if (!touchUi && getPrefs()) viewport.setViewMode(getPrefs().view);
        if (listBox.isConnected) {
          updateActiveRow(updated);
        } else if (applied) {
          slots.syncDisplay?.(updated);
        }
        const connState = getSession()?.pc?.connectionState;
        if (applied && (updated.reconnectRequired || !getSession()?.id || connState === 'failed' || connState === 'disconnected' || connState === 'closed')) {
          return connect();
        }
      };
      if (hostData.platform === 'windows') {
        slots.disposeModes = mountWindowsModeControls(modeHost, getDisplay(), modeChanged, () => getSession()?.id);
      } else {
        slots.disposeModes = mountMacModeControls(modeHost, getDisplay().id, modeChanged, hostData);
      }
    };
    slots.syncDisplay = (updated) => {
      if (!listBox.isConnected || getDisplay()?.id !== updated.id) return;
      updateActiveRow(updated);
      if (!modeHost?.querySelector('fieldset:disabled')) renderModeControls(getHost());
    };
    if (!touchUi || showModes) {
      content.append(make('div', null, 'popover-divider'));

      const controlsBox = make('div', null, 'display-controls');
      content.append(controlsBox);
      if (!touchUi) {
        segmentedField(
          controlsBox,
          t('panel.scale'),
          [
            ['fit', t('panel.fit')],
            ['actual', t('panel.actual')],
          ],
          viewport.viewMode,
          (mode) => {
            const prefs = getPrefs();
            if (!prefs) return;
            prefs.view = mode;
            save();
            viewport.setViewMode(mode);
          },
        );
      }
      if (showModes) {
        modeHost = make('div', null, 'mode-host');
        controlsBox.append(modeHost);
        renderModeControls(hostSnapshot);
      }
    }
    const generation = getSelectionGeneration();
    const listSignature = (host) =>
      JSON.stringify([
        host.virtualDisplays !== false,
        (host.displays || []).map((display) => [
          display.id, display.name, display.width, display.height, display.pixelWidth, display.pixelHeight,
          Boolean(display.isVirtual), Boolean(display.canRestore),
        ]),
      ]);
    const initialSignature = listSignature(hostSnapshot);

    const modeChangesAtStart = modeChangeCounter();
    let latestHost;
    try {
      latestHost = await hostRequest('/api/status');
      if (!isSelectionCurrent(generation) || !listBox.isConnected) return;
      if (modeChangesAtStart !== modeChangeCounter() || modeHost?.querySelector('fieldset:disabled')) return;
      setHost(latestHost);
    } catch (error) {
      if (listBox.isConnected) listBox.append(make('p', error.message, 'sub'));
      return;
    }
    const previousDisplay = getDisplay();
    if (!previousDisplay) return;
    const latestDisplay = (latestHost.displays || []).find((display) => display.id === previousDisplay.id);
    const displayChanged =
      latestDisplay &&
      (latestDisplay.width !== previousDisplay.width ||
        latestDisplay.height !== previousDisplay.height ||
        latestDisplay.pixelWidth !== previousDisplay.pixelWidth ||
        latestDisplay.pixelHeight !== previousDisplay.pixelHeight ||
        Boolean(latestDisplay.canRestore) !== Boolean(previousDisplay.canRestore) ||
        Boolean(latestDisplay.isVirtual) !== Boolean(previousDisplay.isVirtual));
    if (displayChanged) {
      setDisplay(latestDisplay);
      refreshBadges();
      if (!touchUi) viewport.setViewMode(getPrefs().view);
    }
    if (listSignature(latestHost) !== initialSignature) {
      renderDisplayList(latestHost);
    }
    if (displayChanged) {
      renderModeControls(latestHost);
    }
  };
}
