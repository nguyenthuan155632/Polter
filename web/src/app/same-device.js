// What a viewer opened on the host computer itself does instead of showing its own screen.

/** Path of the hub page, which a Linux host serves to this computer only. */
export const HUB_PATH = '/hub';

/**
 * `{ go: path }` to move to the hub page (a Linux host reached over loopback), else
 * `{ say: key }`, the phrase to show: a Mac points at its menu, a Linux host has none.
 */
export function sameDeviceStep(status) {
  if (status?.platform !== 'linux') return { say: 'start.sameDevice' };
  return status.localSettings === true ? { go: HUB_PATH } : { say: 'start.sameDeviceHere' };
}
