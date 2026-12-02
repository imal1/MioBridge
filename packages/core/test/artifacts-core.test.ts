import { mkdtemp, mkdir, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  ArtifactService, ExternalSourceService, FileStateStore, MioBridgeCore, createRuntimePaths, createStateStore,
  type CoreLogger, type RemoteSourceCollector,
} from '../src/index.js';

const logger: CoreLogger = { debug() {}, info() {}, warn() {}, error() {} };
const roots: string[] = [];
afterEach(async () => Promise.all(roots.splice(0).map(root => rm(root, { recursive: true, force: true }))));

async function setup() {
  const root = await mkdtemp(join(tmpdir(), 'miobridge-core-artifacts-')); roots.push(root);
  const config = { staticDir: join(root, 'www'), logDir: join(root, 'log'), backupDir: join(root, 'backup'), clashFilename: 'clash.yaml' };
  return { root, config };
}

describe('ArtifactService', () => {
  it('writes exact raw/Base64/Clash bytes, preserves source order, and creates a deterministic backup', async () => {
    const { config } = await setup();
    const local = 'vless://id@local.example:443#local';
    const remote = 'trojan://secret@remote.example:443#remote';
    const service = new ArtifactService({
      config, logger, now: () => new Date('2026-07-12T10:11:12.000Z'),
      local: { isAvailable: async () => true, extractNodeUrls: async () => [`\u001b[32m${local}\u001b[0m`] },
      remote: { collectRemoteNodeSources: async () => ({ sources: [{ url: remote, kernel: 'xray', nodeId: 'r1', location: '香港' }], errors: ['partial'] }) },
      clash: { checkHealth: async () => true, convertToClashByContent: async content => `proxies:\n${content}\n` },
    });
    const result = await service.updateSubscription();
    const raw = await readFile(join(config.staticDir, 'raw.txt'), 'utf8');
    const encoded = await readFile(join(config.staticDir, 'subscription.txt'), 'utf8');
    expect(raw).toBe(`${local}\n${remote}`);
    expect(Buffer.from(encoded, 'base64').toString('utf8')).toBe(raw);
    expect(await readFile(join(config.staticDir, 'clash.yaml'), 'utf8')).toContain('proxies:');
    expect(result.backupCreated).toBe(join(config.backupDir, 'subscription_2026-07-12T10-11-12.txt'));
    expect(await readFile(result.backupCreated, 'utf8')).toBe(encoded);
    expect(result.warnings).toEqual(['节点: partial']);
  });

  it('keeps raw artifacts on Clash failure and never replaces old files on total source failure', async () => {
    const { config } = await setup();
    const usable = 'vless://id@usable.example:443#usable';
    const failingClash = new ArtifactService({ config, logger,
      local: { isAvailable: async () => true, extractNodeUrls: async () => [usable] },
      remote: { collectRemoteNodeSources: async () => ({ sources: [], errors: [] }) },
      clash: { checkHealth: async () => false, convertToClashByContent: async () => '' },
    });
    expect((await failingClash.updateSubscription()).clashGenerated).toBe(false);
    expect(await readFile(join(config.staticDir, 'raw.txt'), 'utf8')).toBe(usable);
    await writeFile(join(config.staticDir, 'raw.txt'), 'old-raw');
    await writeFile(join(config.staticDir, 'subscription.txt'), 'old-subscription');
    const failedRemote: RemoteSourceCollector = { collectRemoteNodeSources: async () => { throw new Error('remote failed'); } };
    const totalFailure = new ArtifactService({ config, logger,
      local: { isAvailable: async () => true, extractNodeUrls: async () => { throw new Error('local failed'); } },
      remote: failedRemote, clash: { checkHealth: async () => true, convertToClashByContent: async () => '' },
    });
    await expect(totalFailure.updateSubscription()).rejects.toThrow('没有找到有效的代理URL');
    expect(await readFile(join(config.staticDir, 'raw.txt'), 'utf8')).toBe('old-raw');
    expect(await readFile(join(config.staticDir, 'subscription.txt'), 'utf8')).toBe('old-subscription');
  });

  it('writes the Clash config even when mihomo is unavailable, flagging it as unvalidated', async () => {
    const { config } = await setup();
    const usable = 'vless://id@usable.example:443#usable';
    const service = new ArtifactService({ config, logger,
      local: { isAvailable: async () => true, extractNodeUrls: async () => [usable] },
      remote: { collectRemoteNodeSources: async () => ({ sources: [], errors: [] }) },
      clash: { checkHealth: async () => false, convertToClashByContent: async content => `proxies:\n${content}\n` },
    });
    const result = await service.updateSubscription();
    // mihomo 只做可选校验；缺席时仍生成并写盘，只带一条「未校验」警告。
    expect(result.clashGenerated).toBe(true);
    expect(result.warnings ?? []).toContain('mihomo 不可用：已生成 Clash 配置但跳过校验');
    expect(await readFile(join(config.staticDir, 'clash.yaml'), 'utf8')).toContain('proxies:');
  });

  it('publishes every unique kernel source from multiple managed nodes into all three artifacts', async () => {
    const { config } = await setup();
    const sources = ['node-a', 'node-b'].flatMap((nodeId, nodeIndex) =>
      (['sing-box', 'xray', 'v2ray'] as const).map((kernel, kernelIndex) => ({
        url: `vless://${nodeIndex}${kernelIndex}@${kernel}.example:443#${nodeId}-${kernel}`,
        kernel,
        nodeId,
        location: nodeIndex === 0 ? '香港' : '日本',
      })),
    );
    let clashInput = '';
    const service = new ArtifactService({
      config, logger,
      local: { isAvailable: async () => false, extractNodeUrls: async () => [] },
      remote: { collectRemoteNodeSources: async () => ({ sources, errors: [] }) },
      clash: {
        checkHealth: async () => true,
        convertToClashByContent: async content => { clashInput = content; return `proxies:\n${content}\n`; },
      },
    });

    const result = await service.updateSubscription();
    const raw = await readFile(join(config.staticDir, 'raw.txt'), 'utf8');
    const encoded = await readFile(join(config.staticDir, 'subscription.txt'), 'utf8');
    expect(result.nodesCount).toBe(6);
    expect(raw.split('\n')).toHaveLength(6);
    expect(Buffer.from(encoded, 'base64').toString('utf8')).toBe(raw);
    for (const source of sources) {
      expect(raw).toContain(source.url);
      expect(decodeURIComponent(clashInput)).toContain(source.nodeId);
      expect(decodeURIComponent(clashInput)).toContain(source.kernel);
    }
    expect(await readFile(join(config.staticDir, 'clash.yaml'), 'utf8')).toContain('proxies:');
  });

  it('keeps the hy2 alias when aggregating multiple local config outputs', async () => {
    const { config } = await setup();
    const hy2 = 'hy2://secret@hy.example:443#hy2';
    const trojan = 'trojan://secret@trojan.example:443#trojan';
    let clashInput = '';
    const service = new ArtifactService({
      config, logger,
      local: { isAvailable: async () => true, extractNodeUrls: async () => [hy2, trojan] },
      remote: { collectRemoteNodeSources: async () => ({ sources: [], errors: [] }) },
      clash: { checkHealth: async () => true, convertToClashByContent: async content => { clashInput = content; return `proxies:\n${content}\n`; } },
    });

    expect((await service.updateSubscription()).nodesCount).toBe(2);
    expect(clashInput.split('\n')).toHaveLength(2);
    expect(clashInput).toContain('hy2://');
  });

  it('never publishes loopback or unspecified proxy endpoints', async () => {
    const { config } = await setup();
    const usable = 'hysteria2://secret@public.example:443#usable';
    const loopback = 'hysteria2://secret@127.0.0.1:443#loopback';
    const unspecified = 'trojan://secret@0.0.0.0:443#unspecified';
    const service = new ArtifactService({
      config, logger,
      local: { isAvailable: async () => true, extractNodeUrls: async () => [usable, loopback] },
      remote: { collectRemoteNodeSources: async () => ({
        sources: [{ url: unspecified, kernel: 'sing-box', nodeId: 'bad-agent', location: '本机' }], errors: [],
      }) },
      clash: { checkHealth: async () => true, convertToClashByContent: async content => `proxies:\n${content}\n` },
    });

    const result = await service.updateSubscription();
    expect(result.nodesCount).toBe(1);
    expect(await readFile(join(config.staticDir, 'raw.txt'), 'utf8')).toBe(usable);
    expect(result.warnings).toEqual([
      '节点 local 内核 sing-box 返回了不可路由的回环或监听地址，已跳过',
      '节点 bad-agent 内核 sing-box 返回了不可路由的回环或监听地址，已跳过',
    ]);
  });
});

async function externalFixture() {
  const { root, config } = await setup();
  const paths = createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: root } });
  const feed = Array.from({ length: 4 }, (_, i) => `trojan://pass@feed${i}.example:443#node${i}`).join('\n');
  const fetch = vi.fn(async () => feed);
  const managed = ['vless://id@managed.example:443#managed'];
  const convert = vi.fn(async (content: string) => `proxies:\n${content}`);
  const open = () => {
    const state = new FileStateStore(paths);
    const external = new ExternalSourceService(state, fetch);
    const artifacts = new ArtifactService({ config, logger, state, external,
      local: { isAvailable: async () => true, extractNodeUrls: async () => managed },
      remote: { collectRemoteNodeSources: async () => ({ sources: [], errors: [] }) },
      clash: { checkHealth: async () => true, convertToClashByContent: convert },
    });
    return { artifacts, external, state };
  };
  const files = () => Promise.all(['raw.txt', 'subscription.txt', 'clash.yaml'].map(name => readFile(join(config.staticDir, name), 'utf8')));
  return { open, fetch, managed, convert, feed, files };
}

it('protects the published count across URL rotation and rejects a forced stale snapshot', async () => {
  const { open, fetch, files } = await externalFixture();
  const { artifacts, external } = open();
  const { id } = await external.create({ name: 'feed', url: 'https://feed.example/first' });
  await artifacts.updateSubscription();
  const before = await files();
  const stale = await artifacts.preflight();
  await external.update(id, { url: 'https://feed.example/second' });
  fetch.mockRejectedValue(new Error('upstream timeout'));
  await expect(artifacts.updateSubscription()).rejects.toMatchObject({ previous: 5, current: 1 });
  await expect(artifacts.updateSubscription({ force: true, snapshot: stale.snapshot! })).rejects.toThrow('来源已变更');
  expect(await files()).toEqual(before);
  expect((await artifacts.updateSubscription({ force: true })).nodesCount).toBe(1);
  expect((await artifacts.updateSubscription()).nodesCount).toBe(1);
});

it('recovers the last publication from revision-only metadata and keeps its baseline on a URL edit', async () => {
  const { open, fetch, files } = await externalFixture();
  const { artifacts, external, state } = open();
  const { id } = await external.create({ name: 'feed', url: 'https://feed.example/legacy' });
  await artifacts.updateSubscription();
  const before = await files();
  const key = 'external-subscriptions/sources.json';
  const [{ acceptedUrls, ...record }] = JSON.parse((await state.get(key))!);
  await state.set(key, JSON.stringify([{ ...record, urls: ['trojan://pass@rejected.example:443#rejected'] }]));
  const published = JSON.parse((await state.get('artifact-state/sources.json'))!);
  for (const source of published) delete source.externalSourceId;
  await state.set('artifact-state/sources.json', JSON.stringify(published));
  fetch.mockRejectedValue(new Error('upstream timeout'));
  const recovered = await open().artifacts.preflight();
  expect(recovered.externalSources).toMatchObject([{ status: 'cached', nodeCount: acceptedUrls.length }]);
  expect(recovered.snapshot!.sources.map(source => source.url).join('\n')).toBe(before[0]);
  await external.update(id, { url: 'https://feed.example/rotated' });
  await expect(artifacts.updateSubscription()).rejects.toMatchObject({ previous: 5, current: 1 });
  await external.remove(id);
  expect((await artifacts.updateSubscription()).nodesCount).toBe(1);
});

it('rejects a revision change during conversion even if every external link was deduplicated', async () => {
  const { open, fetch, managed, files } = await externalFixture();
  const { artifacts, external } = open();
  await artifacts.updateSubscription();
  const before = await files();
  const { id } = await external.create({ name: 'feed', url: 'https://feed.example/original' });
  fetch.mockResolvedValue(managed[0]!);
  await expect(artifacts.updateSubscription({ force: true, onProgress: async step => {
    if (step === 'validate') await external.update(id, { url: 'https://feed.example/rotated' });
  } })).rejects.toThrow('来源已变更');
  expect(await files()).toEqual(before);
  fetch.mockRejectedValue(new Error('upstream timeout'));
  expect((await external.collect()).sources).toEqual([]);
});

it.each(['drop', 'conversion'] as const)('uses the accepted feed after %s rejection, restart and timeout', async reason => {
  const { open, files, fetch, convert, feed } = await externalFixture();
  const { artifacts, external } = open();
  await external.create({ name: 'feed', url: 'https://feed.example/subscription' });
  await artifacts.updateSubscription();
  const before = await files();
  const acceptedAt = (await external.list())[0]!.lastSuccessAt;
  expect(acceptedAt).toBeTruthy();
  fetch.mockResolvedValue(reason === 'drop' ? feed.split('\n')[0]! : feed.replaceAll('feed', 'changed'));
  if (reason === 'conversion') convert.mockRejectedValueOnce(new Error('invalid Clash'));
  const preflight = await artifacts.preflight();
  await expect(artifacts.updateSubscription({ snapshot: preflight.snapshot! })).rejects.toThrow(reason === 'drop' ? '发布已阻止' : '校验失败');
  expect(await files()).toEqual(before);
  fetch.mockRejectedValue(new Error('upstream timeout'));
  const restarted = open();
  const result = await restarted.artifacts.updateSubscription();
  expect(result.externalSources).toMatchObject([{ status: 'cached', nodeCount: 4, lastSuccessAt: acceptedAt }]);
  expect(await files()).toEqual(before);
});

it('retains a managed WireGuard link and blocks a mixed replacement even when forced', async () => {
  const { open, managed, files } = await externalFixture();
  const { artifacts, external } = open();
  const wireguard = 'wireguard://private@wg.example:51820#tunnel';
  managed.push(wireguard);
  await artifacts.updateSubscription();
  const before = await files();
  expect(before[0]).toContain(wireguard);
  expect(Buffer.from(before[1]!, 'base64').toString()).toBe(before[0]);
  await external.create({ name: 'feed', url: 'https://feed.example/subscription' });
  const preflight = await artifacts.preflight();
  expect(preflight.ready).toBe(false);
  expect(preflight.blockingErrors.join()).toMatch(/local.*wireguard/i);
  expect(preflight.blockingErrors.join()).not.toContain('private@');
  await expect(artifacts.updateSubscription({ snapshot: preflight.snapshot!, force: true })).rejects.toThrow(/wireguard/i);
  expect(await files()).toEqual(before);
});

describe('MioBridgeCore', () => {
  it('composes injected metadata, config, state, generation, and status without framework globals', async () => {
    const { root } = await setup();
    const paths = createRuntimePaths({ platformBaseDir: root, env: {} });
    await mkdir(paths.dataDir, { recursive: true });
    const mihomo = {
      checkHealth: async () => true, getVersion: async () => ({ version: '1.2.3' }),
      convertToClashByContent: async () => 'proxies:\n  - name: usable\n',
    };
    const core = new MioBridgeCore({ paths, state: createStateStore({ paths }), logger,
      metadata: { version: '9.8.7', gitCommit: 'abc123', buildTime: '2026-07-12T00:00:00Z' },
      local: { isAvailable: async () => true, extractNodeUrls: async () => ['vless://id@usable.example:443#usable'] },
      remote: { collectRemoteNodeSources: async () => ({ sources: [], errors: [] }) }, mihomo, uptime: () => 42,
    });
    await core.updateSubscription();
    const status = await core.getStatus();
    expect(core.config.getAppVersion()).toBe('9.8.7');
    expect(status).toMatchObject({ subscriptionExists: true, clashExists: true, rawExists: true, nodesCount: 1, mihomoAvailable: true, mihomoVersion: '1.2.3', uptime: 42, version: '9.8.7', gitCommit: 'abc123' });
    await writeFile(join(paths.logDir, 'combined.log'), '2026-07-12T00:00:00Z INFO ready\n2026-07-12T00:00:01Z ERROR failed\n');
    expect((await core.getLocalLogs({ level: 'error' })).entries.map(entry => entry.content)).toEqual(['2026-07-12T00:00:01Z ERROR failed']);
    const metrics = await core.getMetricsSnapshot();
    expect(metrics).toMatchObject({ version: '9.8.7', uptime: 42, proxies: 1, mihomoAvailable: true, artifacts: { raw: { exists: true }, subscription: { exists: true }, clash: { exists: true } }, lastGeneration: { status: 'success' } });
  });
});
