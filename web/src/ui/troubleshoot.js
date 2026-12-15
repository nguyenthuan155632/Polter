// Text copied by the "Copy diagnostics" button of the connection screen.

/** Replaces the value of every token=... parameter with <redacted>. */
export const redactTokens = (value) =>
  String(value ?? '').replace(/\btoken=[^\s&'"`,;)\]]+/gi, 'token=<redacted>');

/**
 * Builds the troubleshooting text (Chinese for zh-Hans and zh-Hant, else English) from the
 * failure description `diag` ({ context, error }) and the current state. Tokens are redacted.
 */
export function composeTroubleshootPrompt({
  diag,
  rtcSummary = null,
  language,
  userAgent,
  href,
  host,
  prefs,
  session,
  connStates,
}) {
  const isChinese = language === 'zh-Hans' || language === 'zh-Hant';
  const platform = `Web Viewer (${userAgent})`;
  const version = host?.update?.current || host?.version || 'unknown';
  const context = redactTokens(diag.context || 'Web Viewer');
  const error = redactTokens(diag.error || 'Unknown error');
  const { ice, conn } = connStates;
  const statusParts = [
    `url=${redactTokens(href)}`,
    `hostPlatform=${host?.platform || 'unknown'}`,
    `ice=${session?.pc?.iceConnectionState || ice}`,
    `conn=${session?.pc?.connectionState || conn}`,
  ];
  if (prefs) statusParts.push(`codec=${prefs.codec}, fps=${prefs.fps}, mode=${prefs.dataSaver ? 'dataSaver' : 'auto'}`);
  if (host?.networkPath) statusParts.push(`path=${host.networkPath}`);
  if (rtcSummary) statusParts.push(rtcSummary);
  const status = redactTokens(statusParts.join(', '));
  if (isChinese) {
    return `排查以下问题：\n平台: ${platform}\n版本: ${version}\n场景: ${context}\n错误: ${error}\n状态: ${status}`;
  }
  return `Troubleshoot this issue:\nPlatform: ${platform}\nVersion: ${version}\nContext: ${context}\nError: ${error}\nStatus: ${status}`;
}
