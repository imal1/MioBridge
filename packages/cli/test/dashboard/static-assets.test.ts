import { describe, expect, it } from 'vitest';
import { mkdtemp, writeFile, mkdir } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { rm } from 'node:fs/promises';
import { afterEach } from 'vitest';
import {
  createDashboardTestRequest,
  createDashboardTestResponse,
} from '../../src/dashboard/server/http.js';
import { serveStatic } from '../../src/dashboard/server/staticServer.js';

const roots: string[] = [];
afterEach(async () => Promise.all(roots.splice(0).map(root => rm(root, { recursive: true, force: true }))));

async function createStaticRoot(files: Record<string, string>): Promise<string> {
  const root = await mkdtemp(join(tmpdir(), 'miobridge-static-test-'));
  roots.push(root);
  for (const [relPath, content] of Object.entries(files)) {
    const fullPath = join(root, relPath);
    await mkdir(join(fullPath, '..'), { recursive: true });
    await writeFile(fullPath, content);
  }
  return root;
}

describe('static server', () => {
  it('serves a real file with strict no-cache and Nginx bypass headers for HTML', async () => {
    const root = await createStaticRoot({ 'index.html': '<html></html>' });
    const req = createDashboardTestRequest({ path: '/index.html' });
    const res = createDashboardTestResponse();
    const handled = await serveStatic(req, res, { root, reservedPaths: [] });
    expect(handled).toBe(true);
    expect(res.body).toContain('<html>');
    expect(res.headers['content-type']).toBe('text/html; charset=utf-8');
    expect(res.headers['cache-control']).toBe('no-cache, no-store, must-revalidate');
    expect(res.headers['pragma']).toBe('no-cache');
    expect(res.headers['expires']).toBe('0');
    expect(res.headers['x-accel-expires']).toBe('0');
  });

  it('never marks index.html immutable even when a parent directory name contains a hash', async () => {
    const base = await mkdtemp(join(tmpdir(), 'miobridge-deadbeef.1-'));
    roots.push(base);
    const root = join(base, 'artifact');
    await mkdir(root, { recursive: true });
    await writeFile(join(root, 'index.html'), '<html>fresh</html>');
    const req = createDashboardTestRequest({ path: '/' });
    const res = createDashboardTestResponse();
    const handled = await serveStatic(req, res, { root, reservedPaths: [] });
    expect(handled).toBe(true);
    expect(res.headers['cache-control']).toBe('no-cache, no-store, must-revalidate');
    expect(res.headers['x-accel-expires']).toBe('0');
  });

  it('returns immutable cache headers for Vite base64url hashed assets', async () => {
    const root = await createStaticRoot({
      'assets/index-CIxIAm5j.js': 'console.log(1)',
      'assets/plus--HTSb-kx.js': 'console.log(2)',
      'assets/index-Cydf_XX8.css': 'body {}',
    });
    for (const path of ['/assets/index-CIxIAm5j.js', '/assets/plus--HTSb-kx.js', '/assets/index-Cydf_XX8.css']) {
      const req = createDashboardTestRequest({ path });
      const res = createDashboardTestResponse();
      const handled = await serveStatic(req, res, { root, reservedPaths: [] });
      expect(handled).toBe(true);
      expect(res.headers['cache-control']).toBe('public, max-age=31536000, immutable');
      expect(res.headers['x-accel-expires']).toBeUndefined();
    }
  });

  it('returns correct MIME for JS', async () => {
    const root = await createStaticRoot({ 'assets/index-abc12345.js': 'console.log(1)' });
    const req = createDashboardTestRequest({ path: '/assets/index-abc12345.js' });
    const res = createDashboardTestResponse();
    const handled = await serveStatic(req, res, { root, reservedPaths: [] });
    expect(handled).toBe(true);
    expect(res.headers['content-type']).toBe('text/javascript; charset=utf-8');
    expect(res.headers['cache-control']).toBe('public, max-age=31536000, immutable');
  });

  it('returns correct MIME for CSS', async () => {
    const root = await createStaticRoot({ 'style.css': 'body { }' });
    const req = createDashboardTestRequest({ path: '/style.css' });
    const res = createDashboardTestResponse();
    const handled = await serveStatic(req, res, { root, reservedPaths: [] });
    expect(handled).toBe(true);
    expect(res.headers['content-type']).toBe('text/css; charset=utf-8');
  });

  it('denies traversal via ..', async () => {
    const root = await createStaticRoot({ 'index.html': 'ok' });
    const req = createDashboardTestRequest({ path: '/../etc/passwd' });
    const res = createDashboardTestResponse();
    const handled = await serveStatic(req, res, { root, reservedPaths: [] });
    expect(handled).toBe(true);
    expect(res.statusCode).toBe(403);
  });

  it('denies null-byte injection', async () => {
    const root = await createStaticRoot({ 'index.html': 'ok' });
    const req = createDashboardTestRequest({ path: '/index.html%00.bak' });
    const res = createDashboardTestResponse();
    const handled = await serveStatic(req, res, { root, reservedPaths: [] });
    // Non-existent file but not a traversal; returns false to let router handle
    expect(handled).toBe(false);
  });

  it('reserved paths are not served', async () => {
    const root = await createStaticRoot({ 'api/status': 'bad' });
    const req = createDashboardTestRequest({ path: '/api/status' });
    const res = createDashboardTestResponse();
    const handled = await serveStatic(req, res, { root, reservedPaths: ['/api'] });
    expect(handled).toBe(false);
  });

  it('SPA fallback serves index.html', async () => {
    const root = await createStaticRoot({ 'index.html': '<html>SPA</html>' });
    const req = createDashboardTestRequest({ path: '/deep/nested/page' });
    const res = createDashboardTestResponse();
    const handled = await serveStatic(req, res, { root, reservedPaths: [], fallbackToIndex: true });
    expect(handled).toBe(true);
    expect(res.body).toContain('SPA');
  });

  it('returns false for missing file without fallback', async () => {
    const root = await createStaticRoot({});
    const req = createDashboardTestRequest({ path: '/missing' });
    const res = createDashboardTestResponse();
    const handled = await serveStatic(req, res, { root, reservedPaths: [] });
    expect(handled).toBe(false);
  });

  it('injects base meta and rewrites asset/favicon URLs in HTML when basePath is set', async () => {
    const html = [
      '<!DOCTYPE html>',
      '<html lang="zh-CN">',
      '  <head>',
      '    <meta charset="UTF-8" />',
      '    <link rel="icon" type="image/svg+xml" href="/favicon.svg" />',
      '    <script type="module" crossorigin src="/assets/index-vVlGE4rw.js"></script>',
      '    <link rel="modulepreload" crossorigin href="/assets/vendor-BRSlMogU.js">',
      '    <link rel="stylesheet" crossorigin href="/assets/index-Cydf_XX8.css">',
      '  </head>',
      '  <body><div id="root"></div></body>',
      '</html>',
    ].join('\n');
    const root = await createStaticRoot({ 'index.html': html });
    const req = createDashboardTestRequest({ path: '/' });
    const res = createDashboardTestResponse();
    const handled = await serveStatic(req, res, { root, reservedPaths: [], basePath: '/miobridge' });
    expect(handled).toBe(true);
    expect(res.headers['vary']).toBe('X-Forwarded-Prefix');
    expect(res.body).toContain('<head><meta name="miobridge-base" content="/miobridge" />');
    expect(res.body).toContain('href="/miobridge/favicon.svg"');
    expect(res.body).toContain('src="/miobridge/assets/index-vVlGE4rw.js"');
    expect(res.body).toContain('href="/miobridge/assets/vendor-BRSlMogU.js"');
    expect(res.body).toContain('href="/miobridge/assets/index-Cydf_XX8.css"');
  });

  it('serves HTML verbatim when basePath is empty', async () => {
    const html = '<!DOCTYPE html><html><head><link rel="icon" href="/favicon.svg" /><script src="/assets/app-12345678.js"></script></head><body></body></html>';
    const root = await createStaticRoot({ 'index.html': html });
    const req = createDashboardTestRequest({ path: '/index.html' });
    const res = createDashboardTestResponse();
    const handled = await serveStatic(req, res, { root, reservedPaths: [], basePath: '' });
    expect(handled).toBe(true);
    expect(res.body).toBe(html);
    expect(res.headers['vary']).toBe('X-Forwarded-Prefix');
  });

  it('rewrites SPA fallback index.html when basePath is set', async () => {
    const html = '<!DOCTYPE html><html><head><link rel="icon" href="/favicon.svg" /><script src="/assets/index-CIxIAm5j.js"></script></head><body>SPA</body></html>';
    const root = await createStaticRoot({ 'index.html': html });
    const req = createDashboardTestRequest({ path: '/manage' });
    const res = createDashboardTestResponse();
    const handled = await serveStatic(req, res, { root, reservedPaths: [], fallbackToIndex: true, basePath: '/miobridge' });
    expect(handled).toBe(true);
    expect(res.body).toContain('<meta name="miobridge-base" content="/miobridge" />');
    expect(res.body).toContain('href="/miobridge/favicon.svg"');
    expect(res.body).toContain('src="/miobridge/assets/index-CIxIAm5j.js"');
  });
});
