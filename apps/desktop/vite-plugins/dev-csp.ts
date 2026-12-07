import { createHash } from 'node:crypto';
import type { Plugin } from 'vite';

/** Matches the script-src directive of a CSP (up to the next `;` or the end). */
const SCRIPT_SRC_RE = /(script-src\s[^;"]*)/;
/** Inline <script> elements: no src attribute, non-empty body. */
const INLINE_SCRIPT_RE = /<script\b(?![^>]*\ssrc=)[^>]*>([\s\S]*?)<\/script>/gi;

/**
 * Adds a `'sha256-…'` source to the CSP `script-src` of `html` for every inline script in it.
 * Throws if inline scripts exist but the page has no script-src to extend, so a broken dev CSP
 * fails loudly instead of silently.
 */
export function allowInlineScriptsByHash(html: string): string {
  const hashes = new Set<string>();
  for (const m of html.matchAll(INLINE_SCRIPT_RE)) {
    const body = m[1] ?? '';
    if (body.trim() === '') continue;
    hashes.add(`'sha256-${createHash('sha256').update(body, 'utf8').digest('base64')}'`);
  }
  if (hashes.size === 0) return html;
  if (!SCRIPT_SRC_RE.test(html)) {
    throw new Error('dev-csp: inline scripts found but index.html has no CSP script-src');
  }
  return html.replace(SCRIPT_SRC_RE, (directive) => `${directive} ${[...hashes].join(' ')}`);
}

/**
 * Dev server only (`apply: 'serve'`): @vitejs/plugin-react injects its Fast Refresh preamble
 * as an inline `<script type="module">` after Vite's own HTML processing, so the strict
 * `script-src 'self'` in index.html would block it. This allows exactly those inline scripts
 * by hash; it runs last so it sees every injected tag. Production builds keep the CSP as is.
 */
export function devCspPlugin(): Plugin {
  return {
    name: 'forge:dev-csp',
    apply: 'serve',
    transformIndexHtml: {
      order: 'post',
      handler: (html) => allowInlineScriptsByHash(html),
    },
  };
}
