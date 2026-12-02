import { join } from 'node:path';
import { expect, it } from 'vitest';
import YAML from 'yaml';
import { MihomoAdapter } from '../src/index.js';
import { parseExternalSubscription } from '../src/artifacts/externalParser.js';
import { mergeSubscriptionSources } from '../src/artifacts/sources.js';
import { externalPublicationFixture as fixture } from './fixtures/externalPublication.js';

const ss = (cipher: string, password = 'secret') => `ss://${Buffer.from(`${cipher}:${password}`).toString('base64url')}@ss.example:443#SS`;
const vmess = (params: Record<string, unknown>) => `vmess://${Buffer.from(JSON.stringify({ add: 'vm.example', port: '443', id: 'user', tls: 'tls', ...params })).toString('base64')}`;

it('keeps accepted SS links and success time through an unsupported cipher and a subsequent timeout', async () => {
  const { artifacts, fetch, external } = await fixture();
  fetch.mockResolvedValueOnce(ss('aes-256-gcm'));
  await artifacts.updateSubscription();
  const [accepted] = await external.list();
  expect(accepted?.lastSuccessAt).toBeTruthy();
  fetch.mockResolvedValueOnce(ss('unknown-cipher')).mockRejectedValueOnce(new Error('timeout'));
  for (const skippedCount of [1, 0]) {
    const result = await artifacts.updateSubscription();
    expect(result.externalSources?.[0]).toMatchObject({ lastSuccessAt: accepted!.lastSuccessAt, status: 'cached', usedCache: true, skippedCount });
    if (skippedCount) expect(result.externalSources?.[0]?.skipReasons).toEqual([{ reason: '不支持的 Shadowsocks 加密算法', count: 1 }]);
    expect(YAML.parse((await artifacts.getFileContent('clash.yaml')).toString()).proxies).toEqual([MihomoAdapter.parseProxyUri(ss('aes-256-gcm'))]);
  }
});

it('counts invalid protocol parameters per entry in plain, Base64 and YAML feeds', async () => {
  const { artifacts, fetch } = await fixture();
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
    fetch.mockResolvedValueOnce(input);
    const result = await artifacts.updateSubscription();
    expect(result.externalSources).toMatchObject([{ status: 'success', nodeCount: 1, skippedCount: bad.length }]);
    expect(YAML.parse((await artifacts.getFileContent('clash.yaml')).toString()).proxies).toEqual([MihomoAdapter.parseProxyUri(good)]);
  }
});

it('publishes VLESS Reality and Hysteria2 port hopping from Clash and Base64 providers', async () => {
  const { artifacts, fetch } = await fixture();
  const links = [
    'vless://fixture@v.example:443?type=tcp&mode=multi&security=reality&encryption=none&flow=xtls-rprx-vision&pbk=key&sid=ab&sni=t.example&servername=t.example&spx=%2F&fp=chrome#VLESS',
    'hysteria2://fixture@h.example:45000?sni=t.example&security=tls&mport=40000-50000&insecure=0#HY2',
  ];
  const expected = links.map(MihomoAdapter.parseProxyUri);
  expect(expected[0]).toMatchObject({ servername: 't.example', 'reality-opts': { 'public-key': 'key', 'short-id': 'ab' } });
  expect(expected[1]).toMatchObject({ port: 45000, ports: '40000-50000' });
  const native = [{ ...expected[0], alterId: 0, cipher: 'auto' }, expected[1]];
  for (const [input, proxies] of [
    [YAML.stringify({ proxies: native }), native],
    [Buffer.from(links.join('\n')).toString('base64'), expected],
  ] as const) {
    fetch.mockResolvedValueOnce(input);
    const result = await artifacts.updateSubscription();
    expect(result.nodesCount).toBe(2);
    expect(result.externalSources).toMatchObject([{ status: 'success', skippedCount: 0 }]);
    expect(YAML.parse((await artifacts.getFileContent('clash.yaml')).toString()).proxies).toEqual(proxies);
  }
  const invalidFlow = parseExternalSubscription(YAML.stringify({ proxies: [{ ...expected[0], flow: 'invalid' }] }));
  expect(invalidFlow.clashProxies).toEqual([]);
  expect(invalidFlow.skipReasons).toMatchObject([{ count: 1 }]);
  for (const ports of ['', '50000-40000', '0-10', '20,65536']) {
    expect(parseExternalSubscription(`hy2://fixture@h.example:443?mport=${ports}`).urls).toEqual([]);
  }
});

it('publishes distinct Hysteria2 certificate pins from raw and Base64 feeds', async () => {
  const { artifacts, fetch } = await fixture();
  const pins = ['a1'.repeat(32), 'b2'.repeat(32)];
  const links = [ss('aes-128-gcm'), 'trojan://local@t.example:8443?type=ws&path=%2Fsocket&host=ws.example#Trojan'];
  for (const [i, pin] of pins.entries()) {
    const formatted = pin.toUpperCase().match(/../g)!.join(i ? '-' : ':');
    const params = new URLSearchParams({ pinSHA256: formatted, sni: 'tls.example', alpn: 'h3', insecure: '1', obfs: 'salamander', 'obfs-password': 'fixture' });
    links.push(`${i ? 'hy2' : 'hysteria2'}://local@[2001:db8::1]:8443/?${params}#HY${i}`);
  }
  const lines = links.join('\n');
  for (const input of [lines, Buffer.from(lines).toString('base64')]) {
    fetch.mockResolvedValueOnce(input);
    expect((await artifacts.updateSubscription()).nodesCount).toBe(4);
    const proxies = YAML.parse((await artifacts.getFileContent('clash.yaml')).toString()).proxies;
    expect(proxies).toEqual(links.map(MihomoAdapter.parseProxyUri));
    expect(proxies).toMatchObject([{ type: 'ss' }, { type: 'trojan', network: 'ws', 'ws-opts': { path: '/socket', headers: { Host: 'ws.example' } } },
      ...pins.map(fingerprint => ({ type: 'hysteria2', fingerprint, server: '2001:db8::1', port: 8443, sni: 'tls.example', alpn: ['h3'],
        'skip-cert-verify': true, obfs: 'salamander', 'obfs-password': 'fixture' }))]);
  }
});

it('validates the Hysteria2 certificate pin before accepting a link or YAML proxy', () => {
  const authority = 'hysteria2://local@h.example:443';
  const proxy = { name: 'Pinned', type: 'hysteria2', server: 'h.example', port: 443, password: 'local' };
  const pin = 'Ab:'.repeat(31) + 'Ab';
  const good = parseExternalSubscription(YAML.stringify({ proxies: [{ ...proxy, fingerprint: pin }] }));
  expect(good.skipReasons).toEqual([]);
  expect(good.clashProxies).toEqual([{ ...proxy, fingerprint: pin }]);
  expect(MihomoAdapter.parseProxyUri(`${authority}?pinSHA256=${pin}`)?.fingerprint).toBe('ab'.repeat(32));
  const duplicate = `${authority}?pinSHA256=${pin}&pinSHA256=${pin}`;
  expect(MihomoAdapter.parseProxyUri(duplicate)).toBeNull();
  for (const fingerprint of ['', 'ab'.repeat(31), 'ab'.repeat(33), 'xy'.repeat(32), 'chrome']) {
    const link = `${authority}?pinSHA256=${fingerprint}`;
    expect(MihomoAdapter.parseProxyUri(link)).toBeNull();
    for (const input of [link, YAML.stringify({ proxies: [{ ...proxy, fingerprint }] })]) {
      expect(parseExternalSubscription(input)).toEqual({ urls: [], clashProxies: [], skipReasons: [{ reason: '节点格式无效', count: 1 }] });
    }
  }
});

it('merges equivalent VMess TLS defaults across feeds and preserves explicit verification opt-out', async () => {
  const { artifacts, fetch, external } = await fixture();
  const plain = vmess({ ps: 'plain' });
  const optOut = vmess({ ps: 'opt-out', allowInsecure: true });
  const native = { name: 'yaml', type: 'vmess', uuid: 'user', server: 'vm.example', port: 443, tls: true };
  const inputs = [plain, Buffer.from([vmess({ ps: 'base64' }), optOut].join('\n')).toString('base64'), YAML.stringify({ proxies: [native] })];
  for (const name of ['base64', 'yaml']) await external.create({ name, url: `https://feed.example/${name}` });
  for (const input of inputs) fetch.mockResolvedValueOnce(input);
  expect((await artifacts.updateSubscription()).nodesCount).toBe(2);
  const clash = YAML.parse((await artifacts.getFileContent('clash.yaml')).toString());
  expect(clash.proxies[0]).toEqual(native);
  expect(clash.proxies[1]).toMatchObject({ name: 'opt-out', tls: true, 'skip-cert-verify': true });
});

it('applies the secure VMess default when merging previously cached external links', () => {
  const cached = vmess({ ps: 'cached' });
  const strict = vmess({ ps: 'strict', insecure: '0' });
  const { sources } = mergeSubscriptionSources([cached, strict].map(url => ({ url, kernel: 'external', nodeId: 'feed', location: '' })), []);
  expect(sources).toHaveLength(1);
  expect(MihomoAdapter.parseProxyUri(sources[0]!.url)).toMatchObject({ name: 'cached', tls: true, 'skip-cert-verify': false });
});

it.each(['installed', 'user'])('reserves %s template groups and built-ins in the published Clash configuration', async template => {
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
  const clash = YAML.parse((await artifacts.getFileContent('clash.yaml')).toString());
  expect(clash.proxies.map((proxy: { name: string }) => proxy.name)).toEqual(expected);
  expect(clash['proxy-groups'][0].proxies).toEqual(expect.arrayContaining(expected));
  if (template === 'user') expect(clash['proxy-groups'].map((item: { proxies: string[] }) => item.proxies)).toEqual([['DIRECT', ...expected], [group]]);
});
