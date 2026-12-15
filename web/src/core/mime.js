// Helpers for clipboard and file payloads.

/** File extension for a MIME type: 'jpg' for JPEG, the plain subtype when it is alphanumeric, else 'png'. */
export function extensionForMime(type) {
  const subtype = String(type || '').toLowerCase().split('/')[1]?.split(';')[0]?.split('+')[0] || '';
  if (subtype === 'jpeg') return 'jpg';
  if (/^[a-z0-9]+$/.test(subtype)) return subtype;
  return 'png';
}

/** True when an HTML fragment embeds media (images, SVG, canvas, video, objects or data: images). */
export const htmlHasMedia = (html) => /<(?:img|svg|picture|canvas|video|object)\b|data:image\//i.test(html);
