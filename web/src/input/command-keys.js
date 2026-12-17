// Command key shortcuts from a Mac keyboard for a host whose shortcuts use Ctrl (Linux and
// Windows): Cmd+C becomes Ctrl+C and so on, while a deliberate Super chord (Cmd+1, Cmd+arrow)
// and a lone tap of Cmd still reach the host as the Super (Windows) key.
import { CONTROL, META } from './keycodes.js';

/** Host platforms whose editing shortcuts use Ctrl rather than Command. */
const CTRL_SHORTCUT_HOSTS = new Set(['linux', 'windows']);

/** Whether a host of this `platform` (from `/api/status`) uses Ctrl for its shortcuts. */
export const usesCtrlShortcuts = (platform) => CTRL_SHORTCUT_HOSTS.has(platform);

/** Keys that turn a held Command key into Ctrl: the usual editing and window shortcuts. */
const CTRL_SHORTCUT_CODES = new Set([
  'KeyA', 'KeyB', 'KeyC', 'KeyD', 'KeyE', 'KeyF', 'KeyG', 'KeyI', 'KeyK', 'KeyL', 'KeyN',
  'KeyO', 'KeyP', 'KeyQ', 'KeyR', 'KeyS', 'KeyT', 'KeyU', 'KeyV', 'KeyW', 'KeyX', 'KeyY',
  'KeyZ', 'Equal', 'Minus', 'Digit0', 'Slash', 'Enter', 'Backspace',
]);

const isMeta = (code) => code === 'MetaLeft' || code === 'MetaRight';

/** The modifier byte with Command counted as Ctrl. */
export const commandAsControl = (flags) => (flags & META ? (flags & ~META) | CONTROL : flags);

/**
 * Translates hardware key events. `translate(action, code, flags)` answers the key events to
 * send instead, as [action, code, flags] triples; with `enabled()` false it passes every
 * event through unchanged.
 */
export class CommandKeys {
  #enabled;
  /** The Command key held: its code, and 'pending' (no other key yet), 'ctrl' or 'super'. */
  #held = null;
  #mode = null;

  constructor(enabled) {
    this.#enabled = enabled;
  }

  /** Whether Command currently stands for Ctrl. */
  get asControl() {
    return this.#mode === 'ctrl';
  }

  reset() {
    this.#held = null;
    this.#mode = null;
  }

  translate(action, code, flags) {
    const down = action !== 'up';
    if (isMeta(code)) return this.#command(code, down, flags);
    if (!this.#held) return [[action, code, flags]];
    if (this.#mode === 'pending' && down) {
      if (CTRL_SHORTCUT_CODES.has(code)) {
        this.#mode = 'ctrl';
        return [['down', 'ControlLeft', commandAsControl(flags)], [action, code, commandAsControl(flags)]];
      }
      this.#mode = 'super';
      return [['down', this.#held, flags | META], [action, code, flags]];
    }
    return [[action, code, this.#mode === 'ctrl' ? commandAsControl(flags) : flags]];
  }

  #command(code, down, flags) {
    if (down) {
      if (this.#held) return [];
      if (!this.#enabled()) return [['down', code, flags]];
      this.#held = code;
      this.#mode = 'pending';
      return [];
    }
    if (this.#held !== code) return this.#held ? [] : [['up', code, flags]];
    const mode = this.#mode;
    this.reset();
    if (mode === 'ctrl') return [['up', 'ControlLeft', flags & ~META]];
    if (mode === 'super') return [['up', code, flags]];
    // A tap of Command alone: Super, for the desktop's overview.
    return [['down', code, flags | META], ['up', code, flags]];
  }
}
