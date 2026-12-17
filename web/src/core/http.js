// JSON requests to the host's /api routes.
import { describeHostError, describeUnexpectedResponse } from './host-errors.js';

const STATUS_ROUTE = '/api/status';

// Takes a value that index.html left on `window` for one-time use.
function takeOnce(slot) {
  const value = window[slot];
  if (!value) return null;
  window[slot] = null;
  return value;
}

async function parseBody(response) {
  const raw = await response.text();
  if (!raw) return {};
  try {
    return JSON.parse(raw);
  } catch {
    throw new Error(describeUnexpectedResponse(response.status));
  }
}

/**
 * Sends a JSON request to the host and resolves to the parsed body.
 *
 * The first GET /api/status is answered from window.__polterInitialStatus, which the
 * host inlines into index.html, or from the request index.html started early
 * (window.__polterStatusFetch). Non-2xx answers reject with an Error that carries
 * `status`, `code` and `authRequired` from the host's error body.
 */
export async function hostRequest(path, method = 'GET', body) {
  const hasBody = body !== undefined;
  const plainStatusRead = !hasBody && method === 'GET' && path === STATUS_ROUTE;
  if (plainStatusRead) {
    const inlined = takeOnce('__polterInitialStatus');
    if (inlined) return inlined;
  }
  const response = await ((plainStatusRead && takeOnce('__polterStatusFetch')) || fetch(path, {
    method,
    cache: 'no-store',
    headers: hasBody ? { 'Content-Type': 'application/json' } : {},
    body: hasBody ? JSON.stringify(body) : undefined,
  }));
  const payload = await parseBody(response);
  if (response.ok) return payload;
  throw Object.assign(new Error(describeHostError(payload.error, payload.code, response.status)), {
    status: response.status,
    code: payload.code,
    authRequired: Boolean(payload.authRequired),
  });
}

/**
 * Fetches a picture from the host (same origin, like every host request) and resolves to its
 * Blob. Rejects with an Error carrying `status` for a non-2xx answer; `signal` cancels it.
 */
export async function hostImage(path, signal) {
  const response = await fetch(path, { cache: 'no-store', signal });
  if (!response.ok) throw Object.assign(new Error(describeUnexpectedResponse(response.status)), { status: response.status });
  return response.blob();
}
