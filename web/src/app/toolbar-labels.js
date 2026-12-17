// Control bar texts that follow the view: the display's name (or the shared window's app),
// the stream summary and the dot that marks a resolution different from this screen's.
import { byId, setButtonLabel } from '../core/dom.js';
import { matchTargetFor } from '../display/resolution.js';
import { t } from '../i18n/translate.js';
import { modeOf, sameSize } from './view.js';

export function createToolbarLabels(view, { phoneUi }) {
  return {
    displayName() {
      if (!view.display) return;
      setButtonLabel('display-button', view.window?.app || view.display.name);
      byId('display-button').title = t('bar.displayHint');
    },

    badges() {
      const { host, display, prefs } = view;
      if (!display || !prefs) return;
      const fitsScreen = Boolean(view.window) || sameSize(modeOf(display, host?.platform), matchTargetFor(host?.platform));
      byId('display-mismatch-dot').hidden = phoneUi || fitsScreen;
      setButtonLabel('stream-button', prefs.dataSaver ? t('stream.saver') : `${prefs.fps} fps`);
      byId('stream-button').title = t('bar.streamHint');
    },
  };
}
