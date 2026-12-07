import { createHash } from 'node:crypto';
import { describe, expect, it } from 'vitest';
import { allowInlineScriptsByHash, devCspPlugin } from './dev-csp';

const CSP =
  "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'self'; script-src 'self'; object-src 'none'\" />";
const sha = (s: string): string => createHash('sha256').update(s, 'utf8').digest('base64');

describe('allowInlineScriptsByHash', () => {
  it('adds the hash of each inline script to script-src only', () => {
    const preamble =
      'import { injectIntoGlobalHook } from "/@react-refresh";\ninjectIntoGlobalHook(window);';
    const html = `<head>${CSP}<script type="module">${preamble}</script><script type="module" src="/@vite/client"></script></head>`;
    const out = allowInlineScriptsByHash(html);
    expect(out).toContain(`script-src 'self' 'sha256-${sha(preamble)}';`);
    expect(out).toContain("default-src 'self';");
    expect(out).not.toContain('unsafe-inline');
  });

  it('leaves pages without inline scripts unchanged', () => {
    const html = `<head>${CSP}<script type="module" src="/src/main.tsx"></script></head>`;
    expect(allowInlineScriptsByHash(html)).toBe(html);
  });

  it('fails loudly when there is no script-src to extend', () => {
    expect(() => allowInlineScriptsByHash('<script>1</script>')).toThrow(/no CSP script-src/);
  });
});

describe('devCspPlugin', () => {
  it('applies to the dev server only', () => {
    expect(devCspPlugin().apply).toBe('serve');
  });
});
