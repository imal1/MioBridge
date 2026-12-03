import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { createNodeCore } from '../../src/composition.js';
import { createDashboardApp, normalizeBasePath } from '../../src/dashboard/server/nodeServer.js';
import { createNodeDashboardDependencies } from '../../src/dashboard/server/nodeDependencies.js';

const roots: string[] = [];
afterEach(async () => {
  await Promise.all(roots.splice(0).map(root => rm(root, { recursive: true, force: true })));
});

const SAMPLE_HTML = [
  '<!DOCTYPE html>',
  '<html lang="zh-CN">',
  '  <head>',
  '    <meta charset="UTF-8" />',
  '    <link rel="icon" type="image/svg+xml" href="/favicon.svg" />',
  '    <script type="module" crossorigin src="/assets/index-CIxIAm5j.js"></script>',
  '    <link rel="stylesheet" crossorigin href="/assets/index-Cydf_XX8.css">',
  '  </head>',
  '  <body><div id="root"></div></body>',
  '</html>',
].join('\n');

async function createSubpathFixture() {
  const root = await mkdtemp(join(tmpdir(), 'miobridge-subpath-'));
  roots.push(root);
  await writeFile(join(root, 'index.html'), SAMPLE_HTML);
  const composition = createNodeCore({ env: { MIOBRIDGE_CONFIG_DIR: root } });
  const { auth } = composition.core;
  const { admin_token } = await auth.ensure();
  const app = createDashboardApp({
    auth,
    root,
    fallbackToIndex: true,
    reservedPaths: ['/api'],
    dependencies: createNodeDashboardDependencies(composition),
  });
  return { app, admin_token };
}

describe('normalizeBasePath', () => {
  it('normalizes valid prefixes and trims trailing slashes', () => {
    expect(normalizeBasePath('/miobridge')).toBe('/miobridge');
    expect(normalizeBasePath('/miobridge/')).toBe('/miobridge');
    expect(normalizeBasePath(' /tools/miobridge/// ')).toBe('/tools/miobridge');
    expect(normalizeBasePath('/miobridge, /other')).toBe('/miobridge');
    expect(normalizeBasePath(['/miobridge/', '/ignored'])).toBe('/miobridge');
  });

  it('returns empty string for root, missing, or unsafe values', () => {
    expect(normalizeBasePath(undefined)).toBe('');
    expect(normalizeBasePath('')).toBe('');
    expect(normalizeBasePath('/')).toBe('');
    expect(normalizeBasePath('//evil.com')).toBe('');
    expect(normalizeBasePath('/miobridge/../etc')).toBe('');
    expect(normalizeBasePath('/miobridge//nested')).toBe('');
    expect(normalizeBasePath('/miobridge"><script>alert(1)</script>')).toBe('');
    expect(normalizeBasePath('miobridge')).toBe('');
  });
});

describe('subpath reverse proxy integration', () => {
  it.each(['127.0.0.1', '::1', '::ffff:127.0.0.1'])(
    'rewrites HTML and scopes auth cookies for trusted local proxy %s',
    async peer => {
      const { app, admin_token } = await createSubpathFixture();
      try {
        for (const url of ['/', '/manage']) {
          const page = await app.inject({
            method: 'GET',
            url,
            remoteAddress: peer,
            headers: { 'x-forwarded-prefix': '/miobridge' },
          });
          expect(page.statusCode).toBe(200);
          expect(page.headers['vary']).toBe('X-Forwarded-Prefix');
          expect(page.body).toContain('<meta name="miobridge-base" content="/miobridge" />');
          expect(page.body).toContain('href="/miobridge/favicon.svg"');
          expect(page.body).toContain('src="/miobridge/assets/index-CIxIAm5j.js"');
          expect(page.body).toContain('href="/miobridge/assets/index-Cydf_XX8.css"');
        }

        const login = await app.inject({
          method: 'POST',
          url: '/api/auth/login',
          remoteAddress: peer,
          headers: { 'x-forwarded-prefix': '/miobridge/' },
          payload: { token: admin_token },
        });
        expect(login.statusCode).toBe(200);
        const setCookie = String(login.headers['set-cookie']);
        expect(setCookie).toContain('Path=/miobridge;');
        const sessionCookie = setCookie.split(';')[0]!;

        const logout = await app.inject({
          method: 'POST',
          url: '/api/auth/logout',
          remoteAddress: peer,
          headers: { 'x-forwarded-prefix': '/miobridge', cookie: sessionCookie },
        });
        expect(logout.statusCode).toBe(200);
        const cleared = logout.headers['set-cookie'];
        expect(Array.isArray(cleared)).toBe(true);
        expect(cleared).toHaveLength(2);
        expect((cleared as string[]).some(entry => entry.includes('Path=/miobridge;') && entry.includes('Max-Age=0'))).toBe(true);
        expect((cleared as string[]).some(entry => entry.includes('Path=/;') && entry.includes('Max-Age=0'))).toBe(true);
      } finally {
        await app.close();
      }
    },
  );

  it('ignores invalid X-Forwarded-Prefix values from local proxy', async () => {
    const { app, admin_token } = await createSubpathFixture();
    try {
      for (const badPrefix of ['//evil.com', '/miobridge"><script>alert(1)</script>', '/a/../b']) {
        const page = await app.inject({
          method: 'GET',
          url: '/',
          remoteAddress: '127.0.0.1',
          headers: { 'x-forwarded-prefix': badPrefix },
        });
        expect(page.statusCode).toBe(200);
        expect(page.body).toBe(SAMPLE_HTML);
        expect(page.body).not.toContain('miobridge-base');

        const login = await app.inject({
          method: 'POST',
          url: '/api/auth/login',
          remoteAddress: '127.0.0.1',
          headers: { 'x-forwarded-prefix': badPrefix },
          payload: { token: admin_token },
        });
        expect(login.statusCode).toBe(200);
        expect(String(login.headers['set-cookie'])).toContain('Path=/;');
      }
    } finally {
      await app.close();
    }
  });

  it('ignores X-Forwarded-Prefix from non-local remote peers', async () => {
    const { app, admin_token } = await createSubpathFixture();
    try {
      const page = await app.inject({
        method: 'GET',
        url: '/',
        remoteAddress: '192.0.2.10',
        headers: { 'x-forwarded-prefix': '/miobridge' },
      });
      expect(page.statusCode).toBe(200);
      expect(page.body).toBe(SAMPLE_HTML);

      const login = await app.inject({
        method: 'POST',
        url: '/api/auth/login',
        remoteAddress: '192.0.2.10',
        headers: { 'x-forwarded-prefix': '/miobridge' },
        payload: { token: admin_token },
      });
      expect(login.statusCode).toBe(200);
      expect(String(login.headers['set-cookie'])).toContain('Path=/;');
    } finally {
      await app.close();
    }
  });
});
