import { readFile, readdir } from 'node:fs/promises';
import { join } from 'node:path';
import { expect, it } from 'vitest';
import YAML from 'yaml';
import { externalPublicationFixture } from './fixtures/externalPublication.js';

const native = {
  name: 'Pool', type: 'trojan', server: 'native.example', port: 443, password: 'native-password', network: 'ws',
  'ws-opts': { path: '/stream', headers: { Host: 'ws.example', 'X-Feed-Token': 'native-header-value' } },
};
const uri = 'trojan://uri-password@uri.example:8443#Pool';
const localGroup = { name: 'Pool', type: 'select', proxies: ['DIRECT', '__MIOBRIDGE_NODES__'] };
const publicFields = [
  'id', 'kind', 'name', 'enabled', 'maskedUrl', 'status', 'lastAttemptAt', 'lastSuccessAt', 'nodeCount',
  'usedCache', 'error', 'skippedCount', 'skipReasons',
].sort();

it('merges native proxies and URI feeds, reserving template names and importing only upstream proxies', async () => {
  const { artifacts, external, fetch, paths, templates } = await externalPublicationFixture();
  templates.set(join(paths.baseDir, 'template.user.yaml'), YAML.stringify({ 'proxy-groups': [localGroup], rules: ['MATCH,Pool'] }));
  const upstreamUrl = 'https://uri.example/sub?token=upstream-token';
  await external.create({ name: 'uri', url: upstreamUrl });
  const provider = YAML.stringify({ proxies: [native], 'proxy-groups': [{ name: 'Upstream', type: 'select', proxies: ['Pool'] }],
    rules: ['MATCH,Upstream'], 'external-controller': '127.0.0.1:9090', 'rule-providers': { unwanted: { type: 'http' } } });
  fetch.mockImplementation(async url => url === upstreamUrl ? Buffer.from(uri).toString('base64') : provider);

  const { snapshot, ...report } = await artifacts.preflight();
  expect(report).toMatchObject({ ready: true, nodesEstimated: 2, blockingErrors: [] });
  const result = await artifacts.updateSubscription({ snapshot: snapshot! });
  expect(result).toMatchObject({ success: true, clashGenerated: true, nodesCount: 2 });
  const clash = YAML.parse((await artifacts.getFileContent('clash.yaml')).toString());
  expect(clash.proxies).toHaveLength(2);
  expect(clash.proxies[0]).toEqual({ ...native, name: 'Pool 2' });
  expect(clash.proxies[1]).toMatchObject({ name: 'Pool 3', type: 'trojan', server: 'uri.example', port: 8443, password: 'uri-password' });
  expect(clash['proxy-groups']).toEqual([{ ...localGroup, proxies: ['DIRECT', 'Pool 2', 'Pool 3'] }]);
  expect(clash.rules).toEqual(['MATCH,Pool']);
  expect(clash).not.toHaveProperty('external-controller');
  expect(clash).not.toHaveProperty('rule-providers');

  const listed = await external.list();
  for (const summaries of [report.externalSources, result.externalSources, listed]) {
    expect(summaries).toHaveLength(2);
    for (const source of summaries!) expect(Object.keys(source).sort()).toEqual(publicFields);
  }
  const publicJson = JSON.stringify([report, result, listed]);
  expect(publicJson).not.toMatch(/native-password|native-header-value|uri-password|upstream-token/);
  expect(publicJson).not.toMatch(/"(?:candidates|externalReads|clashProxy|freshUrls|freshClashProxies|acceptedUrls|acceptedClashProxies)":/);
});

it('replaces a URI publication with only native proxies and restores their exact fields from the accepted cache', async () => {
  const { artifacts, fetch, open, paths } = await externalPublicationFixture();
  fetch.mockResolvedValueOnce(uri);
  await artifacts.updateSubscription();
  fetch.mockResolvedValueOnce(YAML.stringify({ proxies: [native] }));
  const fresh = await artifacts.updateSubscription();
  expect(fresh).toMatchObject({ success: true, clashGenerated: true, nodesCount: 1,
    externalSources: [{ status: 'success', usedCache: false, nodeCount: 1, skippedCount: 0 }] });
  const acceptedAt = fresh.externalSources![0]!.lastSuccessAt;
  expect(acceptedAt).toBeTruthy();
  const bytes = await artifacts.getFileContent('clash.yaml');
  expect(YAML.parse(bytes.toString()).proxies).toEqual([native]);
  expect(await readFile(fresh.backupCreated)).toEqual(bytes);
  expect(await readdir(paths.dataDir)).toEqual(['clash.yaml']);

  fetch.mockRejectedValueOnce(new Error('upstream timeout'));
  const restarted = open().artifacts;
  const cached = await restarted.updateSubscription();
  expect(cached).toMatchObject({ success: true, nodesCount: 1,
    externalSources: [{ status: 'cached', usedCache: true, nodeCount: 1, lastSuccessAt: acceptedAt }] });
  expect(YAML.parse((await restarted.getFileContent('clash.yaml')).toString()).proxies).toEqual([native]);
});

it('publishes only surviving lines with their rotated credential when the next fetch fails, including an unedited template', async () => {
  const { artifacts, external, fetch } = await externalPublicationFixture();
  const source = (await external.list())[0]!;
  const old = 'trojan://old-pass@first.example:443#First';
  const deleted = 'trojan://deleted-pass@second.example:443#Second';
  fetch.mockResolvedValue([old, deleted].join('\n'));
  await external.refresh(source.id);
  await artifacts.updateSubscription();
  fetch.mockResolvedValue(old.replace('old-pass', 'new-pass'));
  await external.refresh(source.id);
  fetch.mockRejectedValue(new Error('timeout'));
  const collected = await external.collect();
  expect(collected.externalSources[0]).toMatchObject({ status: 'cached', nodeCount: 1 });
  await artifacts.updateSubscription();
  const clash = YAML.parse((await artifacts.getFileContent('clash.yaml')).toString());
  expect(clash.proxies).toMatchObject([{ server: 'first.example', password: 'new-pass' }]);
  expect(JSON.stringify(clash)).not.toMatch(/old-pass|deleted-pass|second.example/);
});
