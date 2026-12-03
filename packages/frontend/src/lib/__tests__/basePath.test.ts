// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { getBasePath, normalizeBasePath, withBasePath } from '../basePath';

function setBaseMeta(content: string | null) {
  document.head.querySelectorAll('meta[name="miobridge-base"]').forEach(node => node.remove());
  if (content !== null) {
    const meta = document.createElement('meta');
    meta.name = 'miobridge-base';
    meta.content = content;
    document.head.appendChild(meta);
  }
}

afterEach(() => {
  vi.unstubAllGlobals();
  setBaseMeta(null);
});

describe('basePath helpers', () => {
  it('returns empty string at root or when meta tag is absent or root', () => {
    expect(getBasePath()).toBe('');
    expect(withBasePath('/')).toBe('/');
    expect(withBasePath('/api/status')).toBe('/api/status');
    expect(withBasePath('health')).toBe('/health');

    setBaseMeta('/');
    expect(getBasePath()).toBe('');
    setBaseMeta('   ');
    expect(getBasePath()).toBe('');
  });

  it('normalizes subpath prefixes with and without trailing slashes', () => {
    setBaseMeta('/miobridge');
    expect(getBasePath()).toBe('/miobridge');
    expect(withBasePath('/')).toBe('/miobridge/');
    expect(withBasePath('/api/status')).toBe('/miobridge/api/status');
    expect(withBasePath('/health')).toBe('/miobridge/health');
    expect(withBasePath('/subscription')).toBe('/miobridge/subscription');
    expect(withBasePath('/api/config/export')).toBe('/miobridge/api/config/export');
    expect(withBasePath('api/status')).toBe('/miobridge/api/status');

    setBaseMeta('/miobridge/');
    expect(getBasePath()).toBe('/miobridge');

    setBaseMeta('/nested/miobridge///');
    expect(getBasePath()).toBe('/nested/miobridge');
    expect(withBasePath('/api/status')).toBe('/nested/miobridge/api/status');
  });

  it('avoids double-prefixing paths that already carry the base path', () => {
    setBaseMeta('/miobridge');
    expect(withBasePath('/miobridge')).toBe('/miobridge');
    expect(withBasePath('/miobridge/')).toBe('/miobridge/');
    expect(withBasePath('/miobridge/api/status')).toBe('/miobridge/api/status');
    expect(withBasePath('/miobridge-other/api')).toBe('/miobridge/miobridge-other/api');
  });

  it('rejects unsafe meta values', () => {
    for (const invalid of ['//evil.com', '/a/../b', '/a//b', 'miobridge', '/miobridge"><script>']) {
      expect(normalizeBasePath(invalid)).toBe('');
      setBaseMeta(invalid);
      expect(getBasePath()).toBe('');
    }
  });

  it('handles non-DOM environments safely', () => {
    vi.stubGlobal('document', undefined);
    expect(getBasePath()).toBe('');
    expect(withBasePath('/api/status')).toBe('/api/status');
  });
});
