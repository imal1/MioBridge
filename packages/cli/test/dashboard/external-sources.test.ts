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
    const artifact = () => readFile(join(paths.dataDir, 'clash.yaml'), 'utf8');
    const published = await artifact();
    const names = ['本机 Local', 'Same', 'Same 2'];
    const clash = YAML.parse(published);
    expect(clash.proxies.map((p: { name: string }) => p.name)).toEqual(names);
    expect(clash['proxy-groups'][0].proxies).toEqual(names);
    expect((await app.inject({ url, headers })).body).not.toContain('feed-secret');
    feed.mockResolvedValueOnce(first);
    const reduced = await core.updateSubscription();
    expect(reduced).toMatchObject({ success: true, nodesCount: 2, warnings: expect.arrayContaining([expect.stringContaining('突降阈值')]) });
    expect(YAML.parse(await artifact()).proxies.map((p: { name: string }) => p.name)).toEqual(names.slice(0, 2));
    const beforeDisable = await core.preflightSubscription();
    expect((await app.inject({ method: 'PATCH', url: `${url}/${id}`, headers, payload: { enabled: false } })).json().data.source.status).toBe('disabled');
    expect((await core.updateSubscription({ snapshot: beforeDisable.snapshot! })).nodesCount).toBe(1);
    expect(YAML.parse(await artifact()).proxies).toMatchObject([{ name: '本机 Local', server: 'managed.example' }]);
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
    const published = await readFile(join(paths.dataDir, 'clash.yaml'), 'utf8');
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
    expect(await readFile(join(paths.dataDir, 'clash.yaml'), 'utf8')).toBe(published);
  } finally { scheduler?.close(); await rm(root, { recursive: true, force: true }); }
});

it('refreshes a pasted source through the admin API independently of publication and masks node links', async () => {
  const root = await mkdtemp(join(tmpdir(), 'mio-source-lines-'));
  const fetch = vi.fn(async () => '');
  const composition = createNodeCore({ env: { MIOBRIDGE_CONFIG_DIR: root, PATH: '' }, fetchExternalSubscription: fetch,
    probeExternalLines: async lines => new Map(lines.map(line => [line.id, 'reachable'])) });
  const app = createDashboardApp({ auth: composition.core.auth, root, fallbackToIndex: false, reservedPaths: ['/api'],
    dependencies: createNodeDashboardDependencies(composition) });
  try {
    const headers = { authorization: `Bearer ${(await composition.core.auth.ensure()).admin_token}` };
    const path = '/api/subscription-sources';
    const create = await app.inject({ method: 'POST', url: path, headers, payload: { name: 'Batch', kind: 'paste', content: 'trojan://paste-secret@node.example:443#HK' } });
    expect(create.statusCode).toBe(201);
    const { id } = create.json().data.source;
    const url = `${path}/${id}`;
    expect((await app.inject({ method: 'POST', url: `${url}/refresh` })).statusCode).toBe(401);
    expect((await app.inject({ url: `${url}/lines` })).statusCode).toBe(401);
    const refresh = await app.inject({ method: 'POST', url: `${url}/refresh`, headers });
    expect(refresh.statusCode).toBe(200);
    expect(refresh.json().data.lines).toMatchObject([{ name: 'HK', health: 'reachable' }]);
    const lookup = await app.inject({ url: `${url}/lines`, headers });
    expect(lookup.json().data.lines).toEqual(refresh.json().data.lines);
    expect([create.body, refresh.body, lookup.body].join('')).not.toContain('paste-secret');
    expect(await app.inject({ url: `${path}/missing/lines`, headers })).toMatchObject({ statusCode: 404 });
    await expect(readFile(join(composition.paths.dataDir, 'clash.yaml'))).rejects.toMatchObject({ code: 'ENOENT' });
    expect(fetch).not.toHaveBeenCalled();
  } finally { await app.close(); await rm(root, { recursive: true, force: true }); }
});

it.each(['remove', 'rotate'] as const)('migrates published lines without IDs on the first explicit %s refresh', async change => {
  const root = await mkdtemp(join(tmpdir(), 'mio-source-upgrade-'));
  const original = 'trojan://one-old@one.example:443#One\ntrojan://two-old@two.example:443#Two';
  const feed = vi.fn(async () => original);
  const open = () => createNodeCore({ env: { MIOBRIDGE_CONFIG_DIR: root, PATH: '' }, fetchExternalSubscription: feed,
    probeExternalLines: async lines => new Map(lines.map(line => [line.id, 'reachable'])),
    local: { isAvailable: async () => false, extractNodeUrls: async () => [] },
    remote: { collectRemoteNodeSources: async () => ({ sources: [], errors: [] }) } });
  try {
    const old = open();
    await writeFile(old.paths.templateFile, 'proxy-groups: [{name: Select, type: select, proxies: [__MIOBRIDGE_NODES__]}]\nrules: ["MATCH,Select"]\n');
    const source = await old.core.externalSources.create({ name: 'old feed', url: 'https://feed.example/sub' });
    await old.core.updateSubscription();
    expect(await old.core.externalSources.catalog()).toEqual([]);
    const restarted = open();
    feed.mockResolvedValue(change === 'remove' ? 'proxies: []' : original.replace('one-old', 'one-new').replace('two-old', 'two-new'));
    await restarted.core.externalSources.refresh(source.id);
    if (change === 'rotate') feed.mockRejectedValue(new Error('timeout'));
    const fresh = open();
    const report = await fresh.core.preflightSubscription();
    expect(report).toMatchObject({ ready: true, nodesEstimated: change === 'remove' ? 0 : 2 });
    const result = await fresh.core.updateSubscription({ snapshot: report.snapshot! });
    expect(result).toMatchObject({ success: true, diff: { added: [], removed: [] } });
    const output = YAML.parse(await readFile(join(old.paths.dataDir, 'clash.yaml'), 'utf8'));
    expect(output.proxies.map((line: { password: string }) => line.password)).toEqual(change === 'remove' ? [] : ['one-new', 'two-new']);
  } finally { await rm(root, { recursive: true, force: true }); }
});

it('preserves saved group membership and overrides when an explicit refresh is only partially parseable', async () => {
  const root = await mkdtemp(join(tmpdir(), 'mio-source-partial-'));
  const good = 'trojan://one@one.example:443#One';
  const feed = vi.fn(async () => good + '\ntrojan://two@two.example:443#Two');
  const { paths, core } = createNodeCore({ env: { MIOBRIDGE_CONFIG_DIR: root, PATH: '' }, fetchExternalSubscription: feed,
    probeExternalLines: async lines => new Map(lines.map(line => [line.id, 'reachable'])),
    local: { isAvailable: async () => false, extractNodeUrls: async () => [] },
    remote: { collectRemoteNodeSources: async () => ({ sources: [], errors: [] }) } });
  try {
    await writeFile(paths.templateFile, 'proxy-groups: [{name: Select, type: select, proxies: [__MIOBRIDGE_NODES__]}]\nrules: ["MATCH,Select"]\n');
    const source = await core.externalSources.create({ name: 'test', url: 'https://feed.example/sub' });
    const first = await core.externalSources.refresh(source.id);
    const second = first!.lines.find(line => line.name === 'Two')!;
    const { draft } = await core.templateEditor.read();
    draft.overrides[second.id] = true;
    draft.groups[0]!.members = [second.id];
    await core.templateEditor.save(draft);
    const userPath = join(root, 'template.user.yaml');
    const saved = await readFile(userPath, 'utf8');
    feed.mockResolvedValue(good + '\nunsupported://two@two.example:443#Two');
    const failed = await core.externalSources.refresh(source.id);
    expect(failed?.source).toMatchObject({ status: 'failed', skippedCount: 1, error: expect.stringContaining('协议') });
    expect(failed?.lines).toEqual(first?.lines);
    expect(await core.externalSources.confirmedRemovedLineIds()).toEqual([]);
    expect(await readFile(userPath, 'utf8')).toEqual(saved);
  } finally { await rm(root, { recursive: true, force: true }); }
});

it('keeps selected lines across endpoint moves and reports the actual published count when some or all disappear', async () => {
  const root = await mkdtemp(join(tmpdir(), 'mio-selected-lines-'));
  const links = Array.from({ length: 6 }, (_, i) => `trojan://fixture-key@node${i}.example:443#Line${i}`);
  const fetch = vi.fn(async () => links.join('\n'));
  const composition = createNodeCore({ env: { MIOBRIDGE_CONFIG_DIR: root, PATH: '' }, fetchExternalSubscription: fetch,
    probeExternalLines: async lines => new Map(lines.map(line => [line.id, 'untested'])),
    local: { isAvailable: async () => false, extractNodeUrls: async () => [] },
    remote: { collectRemoteNodeSources: async () => ({ sources: [], errors: [] }) } });
  const { core, paths } = composition;
  const jobs = new SubscriptionJobService(composition);
  try {
    await writeFile(paths.templateFile, 'proxy-groups: [{name: Select, type: select, proxies: [__MIOBRIDGE_NODES__]}]\nrules: ["MATCH,Select"]\n');
    const source = await core.externalSources.create({ name: 'feed', url: 'https://feed.example/sub' });
    const catalog = await core.externalSources.refresh(source.id);
    const { draft } = await core.templateEditor.read();
    await core.templateEditor.save({ ...draft, overrides: Object.fromEntries(catalog!.lines.map(line => [line.id, true])) });
    const moved = links.map((url, i) => i < 2 ? url : url.replace('.example:443', '.new.example:8443'));
    for (const count of [6, 2, 0]) {
      fetch.mockResolvedValue(count ? moved.slice(0, count).join('\n') : 'proxies: []');
      const { jobId } = await jobs.start();
      const job = await vi.waitFor(async () => {
        const job = await jobs.get(jobId);
        expect(job?.step).toBe('done');
        return job!;
      });
      expect(job).toMatchObject({ nodesGenerated: count, clashGenerated: true, status: count === 6 ? expect.stringMatching(/^(partial|succeeded)$/) : 'partial' });
      const artifact = YAML.parse(await readFile(join(paths.dataDir, 'clash.yaml'), 'utf8'));
      expect(artifact.proxies).toHaveLength(count);
      if (count === 6) expect(artifact.proxies[2]).toMatchObject({ server: 'node2.new.example', port: 8443 });
      else expect(job.warnings.join(' ')).toContain(`已选 6 条线路，本次匹配 ${count} 条`);
    }
  } finally { jobs.close(); await rm(root, { recursive: true, force: true }); }
});
