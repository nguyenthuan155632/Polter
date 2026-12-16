// The control bar popovers share one dialog: display, stream and host update fill it in turn.
import { mountDisplayPanel } from './display-panel.js';
import { Popover } from './popover.js';
import { mountStreamPanel } from './stream-panel.js';
import { createUpdatePanel } from './update-panel.js';

/**
 * Wires the popover buttons of the control bar. `deps` carries the dialog and bar elements,
 * the viewer state accessors and the actions the panels trigger.
 */
export function installPopovers(deps) {
  const { panel, toolbar, stage, input, getPrefs, getDisplay, scheduleHide, clearHideTimer } = deps;
  const popover = new Popover({
    panel,
    toolbar,
    stage,
    input,
    canOpen: () => Boolean(getPrefs() && getDisplay()),
    scheduleHide,
    clearHideTimer,
  });
  const update = createUpdatePanel({ popover, onHostUpdate: deps.onHostUpdate });
  mountDisplayPanel(popover, deps);
  const stream = mountStreamPanel(popover, deps);
  return {
    closePanel: popover.close,
    refreshUpdate: update.refresh,
    setDataSaver: stream.setDataSaver,
  };
}
