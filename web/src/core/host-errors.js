// Messages for host requests that did not succeed.

/** Error codes whose message the viewer words itself. */
const CODE_MESSAGES = {
  'vdd-not-installed':
    'Virtual Display Driver is not installed. Click Add Virtual Display in the Polter panel on Windows to install it in one click.',
  'reverse-control': 'Another device is already controlling this host.',
};

/** Message for a failed host request, from its error text, error code and HTTP status. */
export function describeHostError(raw, code, status) {
  if (Object.hasOwn(CODE_MESSAGES, code)) return CODE_MESSAGES[code];
  const message = typeof raw === 'string' ? raw.trim() : '';
  if (message) return message;
  return status ? `Request failed (${status}).` : 'File upload failed.';
}

/** Message for a host response whose body is not JSON. */
export const describeUnexpectedResponse = (status) => `Host returned an unexpected response (${status}).`;
