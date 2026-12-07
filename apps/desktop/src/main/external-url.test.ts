import { describe, expect, it } from 'vitest';
import { allowedExternalUrl } from './external-url';

describe('allowedExternalUrl', () => {
  it('allows https links and returns them normalized', () => {
    expect(allowedExternalUrl('https://example.com/docs?q=1')).toBe('https://example.com/docs?q=1');
    expect(allowedExternalUrl('HTTPS://EXAMPLE.COM')).toBe('https://example.com/');
    expect(allowedExternalUrl(' https://example.com')).toBe('https://example.com/');
  });

  it('rejects every other scheme', () => {
    for (const url of [
      'http://example.com',
      'mailto:someone@example.com',
      'file:///etc/passwd',
      'javascript:alert(1)',
      'data:text/html,<script>alert(1)</script>',
      'smb://host/share',
      'vscode://file/tmp',
    ]) {
      expect(allowedExternalUrl(url), url).toBeNull();
    }
  });

  it('rejects strings that are not absolute URLs', () => {
    expect(allowedExternalUrl('')).toBeNull();
    expect(allowedExternalUrl('example.com')).toBeNull();
    expect(allowedExternalUrl('//example.com')).toBeNull();
  });
});
