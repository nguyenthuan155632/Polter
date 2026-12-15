// The control bar popovers: display, stream and host update.
import { attachDisplayPanel } from './display-panel.js';
import { createPopover } from './popover.js';
import { attachStreamPanel } from './stream-panel.js';
import { createUpdatePanel } from './update-panel.js';

export function installPopovers({
  panel,
  toolbar,
  stage,
  viewport,
  touchUi,
  phoneUi = false,
  input,
  getHost,
  setHost,
  getDisplay,
  setDisplay,
  getPrefs,
  getSession,
  save,
  streamProfile,
  normalizeCodecName,
  selectDisplay,
  beginSelection,
  getSelectionGeneration,
  isSelectionCurrent,
  connect,
  load,
  refreshBadges,
  refreshHud,
  scheduleHide,
  clearHideTimer,
  onHostUpdate,
  onCodecChange,
  showToast,
}) {
  const popover = createPopover({
    panel,
    toolbar,
    stage,
    input,
    canOpen: () => Boolean(getPrefs() && getDisplay()),
    scheduleHide,
    clearHideTimer,
  });
  const updatePanel = createUpdatePanel({ popover, onHostUpdate });
  attachDisplayPanel({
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
  });
  const streamPanel = attachStreamPanel({
    popover,
    input,
    getHost,
    getPrefs,
    getSession,
    save,
    streamProfile,
    normalizeCodecName,
    connect,
    refreshBadges,
    refreshHud,
    onCodecChange,
    showToast,
  });

  return {
    closePanel: popover.close,
    refreshUpdate: updatePanel.refresh,
    setDataSaver: streamPanel.setDataSaver,
  };
}
