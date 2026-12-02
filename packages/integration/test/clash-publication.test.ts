import { mkdir, mkdtemp, readdir, rm, stat, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createRuntimePaths, createStateStore, MioBridgeCore } from '@miobridge/core';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { createTestApp } from './support/app.js';

const clash = `proxies:
  - { name: edge, type: socks5, server: proxy.example, port: 1080 }
proxy-groups:
  - name: select
    type: select
    proxies: [edge, DIRECT]
`;

const convert = vi.fn(async () => clash);
let baseDir: string;
let dataDir: string;
let app: ReturnType<typeof createTestApp>['app'];

beforeEach(async () => {
  baseDir = await mkdtemp(join(tmpdir(), 'miobridge-clash-api-'));
  const paths = createRuntimePaths({ platformBaseDir: baseDir, env: {} });
  dataDir = paths.dataDir;
  await mkdir(dataDir);
  const core = new MioBridgeCore({
    paths, state: createStateStore({ paths, env: {} }), logger: console, metadata: { version: 'test' },
    local: { isAvailable: async () => true, extractNodeUrls: async () => ['trojan://test@proxy.example:443#edge'] },
    remote: { collectRemoteNodeSources: async () => ({ sources: [], errors: [] }) },
    mihomo: { checkHealth: async () => true, getVersion: async () => ({ version: 'test' }), convertToClashByContent: convert },
  });
  app = createTestApp(core, dataDir).app;
  await app.ready();
});

afterEach(async () => {
  await app.close();
  await rm(baseDir, { recursive: true, force: true });
});

it('ignores legacy files on upgrade and reports the published Clash proxy list', async () => {
  await writeFile(join(dataDir, 'raw.txt'), 'first\nsecond\nthird\n');
  await writeFile(join(dataDir, 'subscription.txt'), 'b2xk');
  const missing = (await app.inject('/api/status')).json().data;
  expect(missing.clashExists).toBe(false);
  expect(missing).not.toHaveProperty('nodesCount');
  const missingMetrics = (await app.inject('/api/metrics')).json().data.snapshot;
  expect(missingMetrics.proxies).toBe(0);
  expect(missingMetrics.artifacts).toEqual({ clash: { exists: false } });
  for (const path of ['/raw.txt', '/subscription.txt', '/api/file/raw', '/api/file/subscription', '/clash.yaml', '/api/file/clash']) {
    expect((await app.inject(path)).statusCode, path).toBe(404);
  }

  const file = join(dataDir, 'clash.yaml');
  await writeFile(file, clash);
  const { mtime, size } = await stat(file);
  const status = (await app.inject('/api/status')).json().data;
  expect(status).toMatchObject({ clashExists: true, nodesCount: 1, clashLastUpdated: mtime.toISOString(), clashSize: size });
  for (const field of ['rawExists', 'rawSize', 'rawLastUpdated', 'subscriptionExists', 'subscriptionSize', 'subscriptionLastUpdated']) {
    expect(status).not.toHaveProperty(field);
  }
  const metrics = (await app.inject('/api/metrics')).json().data.snapshot;
  expect(metrics.proxies).toBe(1);
  expect(metrics.artifacts).toEqual({ clash: { exists: true, ageSeconds: expect.any(Number), size } });
});

it('distinguishes an empty proxy list from an unreadable count', async () => {
  const file = join(dataDir, 'clash.yaml');
  await writeFile(file, 'proxies: []\n');
  expect((await app.inject('/api/status')).json().data).toMatchObject({ clashExists: true, nodesCount: 0 });

  await writeFile(file, 'proxies: [\n');
  const response = await app.inject('/api/status');
  expect(response.statusCode).toBe(200);
  expect(response.json().data.clashExists).toBe(true);
  expect(response.json().data).not.toHaveProperty('nodesCount');
});

it('only returns Clash artifact metrics from samples recorded before upgrade', async () => {
  const timestamp = new Date().toISOString();
  const sample = {
    timestamp, version: 'previous', uptime: 10, enabledNodes: 1, onlineNodes: 1, sources: 3, proxies: 3,
    mihomoAvailable: true,
    artifacts: { raw: { exists: true, size: 40 }, subscription: { exists: true, size: 55 }, clash: { exists: true, size: 80 } },
  };
  await mkdir(join(baseDir, 'metrics'), { recursive: true });
  await writeFile(join(baseDir, 'metrics', `${timestamp.slice(0, 10)}.jsonl`), `${JSON.stringify(sample)}\n`);
  const response = await app.inject('/api/metrics');
  expect(response.statusCode).toBe(200);
  const historical = response.json().data.history.find((entry: { version: string }) => entry.version === 'previous');
  expect(historical).toMatchObject({ timestamp, proxies: 3 });
  expect(historical.artifacts).toEqual({ clash: sample.artifacts.clash });
});

it('serves the last published Clash through both URLs after a failed update', async () => {
  const published = await app.inject({ method: 'POST', url: '/api/update' });
  expect(published.statusCode).toBe(200);
  expect(published.json()).toMatchObject({ success: true, data: { clashGenerated: true, nodesCount: 1 } });
  expect(await readdir(dataDir)).toEqual(['clash.yaml']);

  convert.mockRejectedValueOnce(new Error('conversion failed'));
  const failed = await app.inject({ method: 'POST', url: '/api/update' });
  expect(failed.statusCode).toBe(500);
  expect(failed.json()).toMatchObject({ success: false, error: expect.stringContaining('conversion failed') });
  for (const path of ['/clash.yaml', '/api/file/clash']) {
    const response = await app.inject(path);
    expect(response.statusCode, path).toBe(200);
    expect(response.headers['content-type']).toContain('yaml');
    expect(response.body).toBe(clash);
  }
});
