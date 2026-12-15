// JSON requests to the host's /api routes.
import { describeHostError, describeUnexpectedResponse } from '../i18n/translate.js';

const STATUS_PATH = '/api/status';

/**
 * Sends a JSON request to the host and resolves to the parsed body.
 *
 * The first GET /api/status is answered from window.__polterInitialStatus, which the
 * host inlines into index.html, or from the request index.html started early
 * (window.__polterStatusFetch). Non-2xx answers reject with an Error that carries
 * `status`, `code` and `authRequired` from the host's error body.
 */
export async function hostRequest(path, method = 'GET', body) {
  const isStatusRead = method === 'GET' && path === STATUS_PATH && body === undefined;
  if (isStatusRead && window.__polterInitialStatus) {
    const inlined = window.__polterInitialStatus;
    window.__polterInitialStatus = null;
    return inlined;
  }
  let response;
  if (isStatusRead && window.__polterStatusFetch) {
    const early = window.__polterStatusFetch;
    window.__polterStatusFetch = null;
    response = await early;
  } else {
    response = await fetch(path, {
      method,
      cache: 'no-store',
      headers: body === undefined ? {} : { 'Content-Type': 'application/json' },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
  }
  const text = await response.text();
  let data;
  try {
    data = text ? JSON.parse(text) : {};
  } catch {
    throw new Error(describeUnexpectedResponse(response.status));
  }
  if (!response.ok) {
    const failure = new Error(describeHostError(data.error, data.code, response.status));
    failure.status = response.status;
    failure.code = data.code;
    failure.authRequired = Boolean(data.authRequired);
    throw failure;
  }
  return data;
}
