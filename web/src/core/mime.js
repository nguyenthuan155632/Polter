// Helpers for clipboard and file payloads.

/** File extension for a MIME type: 'jpg' for JPEG, the plain subtype when it is alphanumeric, else 'png'. */
export function extensionForMime(type) {
  const subtype = /^[^/]*\/([^/;+]*)/.exec(String(type || '').toLowerCase())?.[1] ?? '';
  if (!/^[a-z0-9]+$/.test(subtype)) return 'png';
  return subtype === 'jpeg' ? 'jpg' : subtype;
}

/** True when an HTML fragment embeds media (images, SVG, canvas, video, objects or data: images). */
export const htmlHasMedia = (html) => /<(?:img|svg|picture|canvas|video|object)\b|data:image\//i.test(html);
