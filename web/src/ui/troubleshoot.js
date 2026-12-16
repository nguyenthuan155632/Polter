// Text copied by the "Copy diagnostics" button of the connection screen.

const TOKEN_PARAMETER = /\btoken=[^\s&'"`,;)\]]+/gi;

/** Replaces the value of every token=... parameter with <redacted>. */
export function redactTokens(value) {
  return String(value ?? '').replace(TOKEN_PARAMETER, 'token=<redacted>');
}

// Opening line and field labels of the report; Chinese readers get Chinese labels.
const WORDING = {
  chinese: { opening: '排查以下问题：', platform: '平台', version: '版本', context: '场景', error: '错误', status: '状态' },
  english: {
    opening: 'Troubleshoot this issue:',
    platform: 'Platform',
    version: 'Version',
    context: 'Context',
    error: 'Error',
    status: 'Status',
  },
};
const CHINESE_LANGUAGES = new Set(['zh-Hans', 'zh-Hant']);

// One comma-separated line with the address, both ends' connection states and the stream settings.
function statusLine({ href, host, prefs, session, connStates, rtcSummary }) {
  const peer = session?.pc;
  const facts = [
    `url=${redactTokens(href)}`,
    `hostPlatform=${host?.platform || 'unknown'}`,
    `ice=${peer?.iceConnectionState || connStates.ice}`,
    `conn=${peer?.connectionState || connStates.conn}`,
    prefs && `codec=${prefs.codec}, fps=${prefs.fps}, mode=${prefs.dataSaver ? 'dataSaver' : 'auto'}`,
    host?.networkPath && `path=${host.networkPath}`,
    rtcSummary,
  ];
  return redactTokens(facts.filter(Boolean).join(', '));
}

/**
 * Builds the troubleshooting text (Chinese for zh-Hans and zh-Hant, else English) from the
 * failure description `diag` ({ context, error }) and the current state. Tokens are redacted.
 */
export function composeTroubleshootPrompt({ diag, rtcSummary = null, language, userAgent, href, host, prefs, session, connStates }) {
  const words = CHINESE_LANGUAGES.has(language) ? WORDING.chinese : WORDING.english;
  const fields = {
    platform: `Web Viewer (${userAgent})`,
    version: host?.update?.current || host?.version || 'unknown',
    context: redactTokens(diag.context || 'Web Viewer'),
    error: redactTokens(diag.error || 'Unknown error'),
    status: statusLine({ href, host, prefs, session, connStates, rtcSummary }),
  };
  const lines = Object.entries(fields).map(([field, value]) => `${words[field]}: ${value}`);
  return [words.opening, ...lines].join('\n');
}
