/** URL schemes the app may hand to the OS (`shell.openExternal`). Plain http is not allowed. */
const ALLOWED_EXTERNAL_PROTOCOLS: ReadonlySet<string> = new Set(['https:']);

/**
 * Returns the normalized URL if it parses and uses an allowed scheme, else null. Callers open
 * the returned string, not the raw input, so the OS sees exactly what was checked.
 */
export function allowedExternalUrl(url: string): string | null {
  if (!URL.canParse(url)) {
    return null;
  }
  const parsed = new URL(url);
  return ALLOWED_EXTERNAL_PROTOCOLS.has(parsed.protocol) ? parsed.href : null;
}
