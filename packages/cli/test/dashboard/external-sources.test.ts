import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import YAML from 'yaml';
import { expect, it, vi } from 'vitest';
import { SubscriptionJobService } from '../../src/operations/subscriptionJobs.js';
import { createNodeCore } from '../../src/composition.js';
import { createDashboardApp } from '../../src/dashboard/server/nodeServer.js';
import { createNodeDashboardDependencies } from '../../src/dashboard/server/nodeDependencies.js';

it('authenticates source CRUD and publishes a mixed subscription through the real job API and local template', async () => {
  const root = await mkdtemp(join(tmpdir(), 'mio-source-api-'));
  const logs: unknown[] = [];
  const log = (...args: unknown[]) => { logs.push(args); };
  const managed = 'vless://id@managed.example:443#Local';
  const upstream = 'https://test:feed-secret@feed.example/feed-secret?k=feed-secret';
  const first = 'trojan://password@external.example:443#Same';
  const second = 'trojan://password@other.example:443#Same';
  const feed = vi.fn(async (_url: string) => Buffer.from([managed.replace('#Local', '#Other'), first, second].join('\n')).toString('base64'));
  const composition = createNodeCore({ env: { MIOBRIDGE_CONFIG_DIR: root, PATH: '' }, fetchExternalSubscription: feed,
    logger: { debug: log, info: log, warn: log, error: log }, local: { isAvailable: async () => true, extractNodeUrls: async () => [managed] },
    remote: { collectRemoteNodeSources: async () => ({ sources: [], errors: [] }) } });
  const { core, paths } = composition;
  const deps = createNodeDashboardDependencies(composition);
  const app = createDashboardApp({ auth: core.auth, root, fallbackToIndex: false, reservedPaths: ['/api'], dependencies: deps });
  try {
    await writeFile(paths.templateFile, 'proxy-groups:\n  - {name: Select, type: select, proxies: [__MIOBRIDGE_NODES__]}\nrules: [MATCH, DIRECT]\n');
    const headers = { authorization: `Bearer ${(await core.auth.ensure()).admin_token}` };
    const url = '/api/subscription-sources';
    for (const method of ['GET', 'POST', 'PATCH', 'DELETE'] as const) {
      expect((await app.inject({ method, url: ['PATCH', 'DELETE'].includes(method) ? `${url}/example` : url })).statusCode).toBe(401);
    }
    const create = (payload: Record<string, unknown>) => app.inject({ method: 'POST', url, headers, payload });
    expect((await create({ name: 'feed', url: 'file:///private' })).statusCode).toBe(400);
    expect((await create({ name: 'feed', url: upstream, unexpected: true })).statusCode).toBe(400);
    const created = await create({ name: 'feed', url: upstream });
    expect(created.statusCode).toBe(201);
    expect(created.body).not.toContain('feed-secret');
    const { id } = created.json().data.source;
    expect((await app.inject({ method: 'PATCH', url: `${url}/${id}`, headers, payload: { name: 'new name' } })).json().data.source).toMatchObject({ name: 'new name', maskedUrl: 'https://feed.example/…' });
    const preflight = await app.inject({ method: 'POST', url: '/api/subscription-jobs/preflight', headers });
    expect(preflight.json().data).toMatchObject({ ready: true, nodesEstimated: 3 });
    expect(preflight.json().data.snapshot).toBeUndefined();
    expect(preflight.body).not.toContain('feed-secret');
    const start = await app.inject({ method: 'POST', url: '/api/subscription-jobs', headers });
    expect(start.statusCode).toBe(202);
    const job = await vi.waitFor(async () => {
      const response = await app.inject({ url: `/api/subscription-jobs/${start.json().data.jobId}`, headers });
      const job = response.json().data;
      expect(job.step).toBe('done');
      return job;
    });
    expect(job).toMatchObject({ nodesGenerated: 3, externalSources: [{ id, status: 'success', nodeCount: 3 }] });
    expect(JSON.stringify(job)).not.toContain('feed-secret');
    expect(feed).toHaveBeenCalledTimes(2);
    const artifact = (name: string) => readFile(join(paths.dataDir, name), 'utf8');
    const raw = await artifact('raw.txt');
    expect(Buffer.from(await artifact('subscription.txt'), 'base64').toString()).toBe(raw);
    const names = raw.split('\n').map(line => decodeURIComponent(new URL(line).hash.slice(1)));
    expect(names).toEqual(['本机 Local', 'Same', 'Same 2']);
    const clash = YAML.parse(await artifact('clash.yaml'));
    expect(clash.proxies.map((p: { name: string }) => p.name)).toEqual(names);
    expect(clash['proxy-groups'][0].proxies).toEqual(names);
    expect((await app.inject({ url, headers })).body).not.toContain('feed-secret');
    feed.mockResolvedValueOnce(first);
    await expect(core.updateSubscription()).rejects.toThrow('发布已阻止');
    expect(await artifact('raw.txt')).toBe(raw);
    const beforeDisable = await core.preflightSubscription();
    expect((await app.inject({ method: 'PATCH', url: `${url}/${id}`, headers, payload: { enabled: false } })).json().data.source.status).toBe('disabled');
    expect((await core.updateSubscription({ snapshot: beforeDisable.snapshot! })).nodesCount).toBe(1);
    expect(await artifact('raw.txt')).toBe(managed);
    expect((await app.inject({ method: 'DELETE', url: `${url}/${id}`, headers })).json().data).toEqual({ id });
    expect((await app.inject({ method: 'DELETE', url: `${url}/${id}`, headers })).statusCode).toBe(404);
    expect((await app.inject({ url, headers })).json().data.sources).toEqual([]);
    expect(JSON.stringify(logs)).not.toContain('feed-secret');
  } finally { await app.close(); await rm(root, { recursive: true, force: true }); }
});

it('uses persistent cached sources in a scheduled job after restart and preserves publication on total failure', async () => {
  const root = await mkdtemp(join(tmpdir(), 'mio-source-schedule-'));
  const url = 'https://feed.example/feed-secret';
  const managed = 'trojan://secret@proxy.example:443#scheduled';
  const fetchContent = vi.fn(async () => managed);
  const open = () => createNodeCore({ env: { MIOBRIDGE_CONFIG_DIR: root, PATH: '' }, fetchExternalSubscription: fetchContent,
    local: { isAvailable: async () => false, extractNodeUrls: async () => [] }, remote: { collectRemoteNodeSources: async () => ({ sources: [], errors: [] }) },
    mihomo: { checkHealth: async () => true, getVersion: async () => ({ version: 'test' }), convertToClashByContent: async () => 'proxies: [{ name: scheduled }]' } });
  let scheduler: SubscriptionJobService | undefined;
  try {
    const { core, paths } = open();
    const source = await core.externalSources.create({ name: 'feed', url });
    await core.updateSubscription();
    await core.setConfigValues([{ path: 'subscription.enabled', value: true }, { path: 'subscription.cron', value: '* * * * *' }]);
    fetchContent.mockRejectedValue(new Error(url));
    const restarted = open();
    scheduler = new SubscriptionJobService(restarted, () => new Date('2026-01-01T01:00:00Z'));
    const job = await vi.waitFor(async () => {
      const [job] = await scheduler!.list();
      expect(job?.status).toBe('partial');
      return job!;
    });
    expect(job.idempotencyKey).toMatch(/^schedule:/);
    expect(job.externalSources).toMatchObject([{ id: source.id, status: 'cached', usedCache: true, nodeCount: 1 }]);
    expect(job.nodesGenerated).toBe(1);
    expect(JSON.stringify(job)).not.toContain('feed-secret');
    expect(fetchContent).toHaveBeenCalledTimes(2);
    await restarted.core.externalSources.remove(source.id);
    await restarted.core.externalSources.create({ name: 'first read fails', url });
    await expect(restarted.core.updateSubscription({ force: true })).rejects.toThrow('没有找到有效的代理URL');
    expect(await readFile(join(paths.dataDir, 'raw.txt'), 'utf8')).toBe(managed);
  } finally { scheduler?.close(); await rm(root, { recursive: true, force: true }); }
});
