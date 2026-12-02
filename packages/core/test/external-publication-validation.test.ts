import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, expect, it, vi } from 'vitest';
import YAML from 'yaml';
import { ArtifactService, ExternalSourceService, FileStateStore, MihomoAdapter, createRuntimePaths } from '../src/index.js';
import { parseExternalSubscription } from '../src/artifacts/externalParser.js';
import { mergeSubscriptionSources } from '../src/artifacts/sources.js';

const roots: string[] = [];
afterEach(async () => { await Promise.all(roots.splice(0).map(root => rm(root, { recursive: true, force: true }))); });
const logger = { debug() {}, info() {}, warn() {}, error() {} };
const ss = (cipher: string, password = 'secret') => `ss://${Buffer.from(`${cipher}:${password}`).toString('base64url')}@ss.example:443#SS`;
const vmess = (params: Record<string, unknown>) => `vmess://${Buffer.from(JSON.stringify({ add: 'vm.example', port: '443', id: 'user', tls: 'tls', ...params })).toString('base64')}`;

async function fixture(managedUrls: string[] = []) {
  const root = await mkdtemp(join(tmpdir(), 'mio-feed-validation-'));
  roots.push(root);
  const paths = createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: root } });
  const templates = new Map([[paths.templateFile, await readFile(new URL('../resources/template.yaml', import.meta.url), 'utf8')]]);
  const state = new FileStateStore(paths);
  const fetch = vi.fn(async (_url: string) => ss('aes-256-gcm'));
  let time = 0;
  const external = new ExternalSourceService(state, fetch, () => new Date(++time * 1000));
  const clash = new MihomoAdapter({ paths, runtimeDir: root, logger,
    fs: { exists: async path => templates.has(path), readFile: async path => templates.get(path)!, mkdir: vi.fn(), writeFile: vi.fn(), remove: vi.fn() },
    process: { which: async () => null, run: vi.fn() },
  });
  const artifacts = new ArtifactService({ config: { staticDir: paths.dataDir, logDir: paths.logDir, backupDir: paths.backupDir, clashFilename: 'clash.yaml' },
    state, logger, external, clash, local: { isAvailable: async () => false, extractNodeUrls: async () => [] },
    remote: { collectRemoteNodeSources: async () => ({
      sources: managedUrls.map(url => ({ url, nodeId: 'managed', location: '', kernel: 'sing-box' as const })), errors: [],
    }) },
  });
  await external.create({ name: 'feed', url: 'https://feed.example/sub' });
  return { paths, artifacts, templates, fetch, external };
}

it('keeps accepted SS links and success time through an unsupported cipher and a subsequent timeout', async () => {
  const { artifacts, fetch, external } = await fixture();
  await artifacts.updateSubscription();
  const [accepted] = await external.list();
  expect(accepted?.lastSuccessAt).toBeTruthy();
  fetch.mockResolvedValueOnce(ss('unknown-cipher')).mockRejectedValueOnce(new Error('timeout'));
  for (const skippedCount of [1, 0]) {
    const result = await artifacts.updateSubscription();
    expect(result.externalSources?.[0]).toMatchObject({ lastSuccessAt: accepted!.lastSuccessAt, status: 'cached', usedCache: true, skippedCount });
    if (skippedCount) expect(result.externalSources?.[0]?.skipReasons).toEqual([{ reason: '不支持的 Shadowsocks 加密算法', count: 1 }]);
    expect((await artifacts.getFileContent('raw.txt')).toString()).toBe(ss('aes-256-gcm'));
  }
});

it('counts invalid protocol parameters per entry in plain, Base64 and YAML feeds', () => {
  const password = Buffer.alloc(16, 42).toString('base64');
  const good = ss('2022-blake3-aes-128-gcm', `${password}:${password}`);
  const bad = [
    ss('fake'), ss('2022-blake3-aes-256-gcm', password), vmess({ scy: 'fake' }),
    'vless://id@v.example:443?flow=fake', 'hysteria2://pw@hy.example:443?obfs=salamander',
    'tuic://id:pw@tuic.example:443?udp_relay_mode=fake',
  ];
  const lines = [good, ...bad].join('\n');
  const yaml = YAML.stringify({ proxies: [good, ...bad].map(MihomoAdapter.parseProxyUri) });
  for (const input of [lines, Buffer.from(lines).toString('base64'), yaml]) {
    const result = parseExternalSubscription(input);
    expect(result.urls.map(MihomoAdapter.parseProxyUri)).toEqual([MihomoAdapter.parseProxyUri(good)]);
    expect(result.skipReasons.reduce((sum, reason) => sum + reason.count, 0)).toBe(bad.length);
  }
});

it('merges equivalent VMess TLS defaults across feeds and preserves explicit verification opt-out', async () => {
  const { artifacts, fetch, external } = await fixture();
  const plain = vmess({ ps: 'plain' });
  const optOut = vmess({ ps: 'opt-out', allowInsecure: true });
  const inputs = [plain, Buffer.from([vmess({ ps: 'base64' }), optOut].join('\n')).toString('base64'),
    YAML.stringify({ proxies: [{ name: 'yaml', type: 'vmess', uuid: 'user', server: 'vm.example', port: 443, tls: true }] })];
  for (const name of ['base64', 'yaml']) await external.create({ name, url: `https://feed.example/${name}` });
  for (const input of inputs) fetch.mockResolvedValueOnce(input);
  expect((await artifacts.updateSubscription()).nodesCount).toBe(2);
  const clash = YAML.parse((await artifacts.getFileContent('clash.yaml')).toString());
  expect(clash.proxies).toMatchObject([{ name: 'plain', tls: true, 'skip-cert-verify': false }, { name: 'opt-out', tls: true, 'skip-cert-verify': true }]);
});

it('applies the secure VMess default when merging previously cached external links', () => {
  const cached = vmess({ ps: 'cached' });
  const strict = vmess({ ps: 'strict', insecure: '0' });
  const { sources } = mergeSubscriptionSources([cached, strict].map(url => ({ url, kernel: 'external', nodeId: 'feed', location: '' })), []);
  expect(sources).toHaveLength(1);
  expect(MihomoAdapter.parseProxyUri(sources[0]!.url)).toMatchObject({ name: 'cached', tls: true, 'skip-cert-verify': false });
});

it.each(['installed', 'user'])('reserves %s template groups and built-ins across all published formats', async template => {
  const { paths, artifacts, templates, fetch } = await fixture(['trojan://pw@managed.example:443#REJECT']);
  const group = template === 'user' ? 'Custom' : '🚀 节点选择';
  const names = [group, 'DIRECT', 'REJECT-DROP', 'GLOBAL', group];
  fetch.mockResolvedValue(names.map((name, i) => `trojan://pw@n${i}.example:443#${encodeURIComponent(name)}`).join('\n'));
  const { snapshot } = await artifacts.preflight();
  if (template === 'user') templates.set(join(paths.baseDir, 'template.user.yaml'), YAML.stringify({
    'proxy-groups': [{ name: group, type: 'select', proxies: ['DIRECT', '__MIOBRIDGE_NODES__'] }, { name: `${group} 2`, type: 'select', proxies: [group] }], rules: [`MATCH,${group}`],
  }));
  await artifacts.updateSubscription({ snapshot: snapshot! });
  const expected = ['REJECT 2', `${group} ${template === 'user' ? 3 : 2}`, 'DIRECT 2', 'REJECT-DROP 2', 'GLOBAL 2', `${group} ${template === 'user' ? 4 : 3}`];
  const raw = (await artifacts.getFileContent('raw.txt')).toString();
  expect(raw.split('\n').map(url => decodeURIComponent(new URL(url).hash.slice(1)))).toEqual(expected);
  expect(Buffer.from((await artifacts.getFileContent('subscription.txt')).toString(), 'base64').toString()).toBe(raw);
  const clash = YAML.parse((await artifacts.getFileContent('clash.yaml')).toString());
  expect(clash.proxies.map((proxy: { name: string }) => proxy.name)).toEqual(expected);
  expect(clash['proxy-groups'][0].proxies).toEqual(expect.arrayContaining(expected));
  if (template === 'user') expect(clash['proxy-groups'].map((item: { proxies: string[] }) => item.proxies)).toEqual([['DIRECT', ...expected], [group]]);
});
