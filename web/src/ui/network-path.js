// Display text of the host-reported network path ('direct' or 'relay:<region>').

/** 'Direct', 'DERP (<region>)', 'DERP', or '' for an empty or unknown path. */
export function describeNetworkPath(path) {
  if (!path) return '';
  if (path === 'direct') return 'Direct';
  if (path.startsWith('relay:')) {
    const region = path.slice(6).trim();
    return region ? 'DERP (' + region + ')' : 'DERP';
  }
  return '';
}
