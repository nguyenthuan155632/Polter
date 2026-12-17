// Display text of the host-reported network path ('direct' or 'relay:<region>').

const RELAY_PREFIX = 'relay:';

/** True when the stream runs through a relay instead of a direct connection. */
export const isRelayPath = (path) => typeof path === 'string' && path.startsWith(RELAY_PREFIX);

/** 'Direct', 'DERP (<region>)', 'DERP', or '' for an empty or unknown path. */
export function describeNetworkPath(path) {
  if (path === 'direct') return 'Direct';
  if (!isRelayPath(path)) return '';
  const region = path.slice(RELAY_PREFIX.length).trim();
  return region ? `DERP (${region})` : 'DERP';
}
