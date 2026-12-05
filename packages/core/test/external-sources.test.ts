import { createServer } from 'node:http';
import { once } from 'node:events';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, expect, it, vi } from 'vitest';
import { ExternalSourceService, FileStateStore, MihomoAdapter, createRuntimePaths } from '../src/index.js';
import { parseExternalSubscription } from '../src/artifacts/externalParser.js';
import { fetchExternalSubscription, requestExternalHop } from '../src/artifacts/externalFetch.js';

const roots: string[] = [];
afterEach(async () => { await Promise.all(roots.splice(0).map(root => rm(root, { recursive: true, force: true }))); });
const proxy = 'vless://user@proxy.example:443?type=ws&security=tls&path=%2Fstream&host=ws.example&sni=tls.example#Proxy';
const secret = 'upstream-secret';
const upstream = `https://owner:${secret}@feed.example/${secret}?key=${secret}`;

it('keeps connection fields in plain and Base64 URI feeds and counts unusable entries', () => {
  for (const input of [proxy, Buffer.from(proxy).toString('base64url')]) {
    expect(parseExternalSubscription(input)).toEqual({ urls: [proxy], clashProxies: [], skipReasons: [] });
  }
  const input = `${proxy}\nunsupported://user@host.example:80\n${proxy.replace('type=ws', 'type=xhttp')}\nvmess://?`;
  const { urls, skipReasons } = parseExternalSubscription(input);
  expect(urls).toEqual([proxy]);
  expect(skipReasons).toHaveLength(3);
  expect(skipReasons.reduce((n, r) => n + r.count, 0)).toBe(3);
});

it('collects complete native proxies and ignores upstream configuration', () => {
  const common = { name: 'Point', server: 'node.example', port: 8443, udp: true };
  const connections = [
    { type: 'ss', cipher: 'aes-128-gcm', password: 'secret:pass', plugin: 'v2ray-plugin', 'plugin-opts': { mode: 'websocket', path: '/ws', tls: true } },
    { type: 'anytls', password: 'a', 'idle-session-timeout': 30 },
    { type: 'future-remote', options: { nested: [true, null, { k: 'v' }] } },
    { type: 'socks5', username: 'test', password: 'pass', 'dialer-proxy': 'Hop' },
    { type: 'trojan', password: 'secure/secret', network: 'grpc', 'grpc-opts': { 'grpc-service-name': 'rpc' }, sni: 'tls.example', 'skip-cert-verify': true },
    { type: 'vless', uuid: 'u', network: 'tcp', tls: true, servername: 'tls.example', flow: 'xtls-rprx-vision', 'reality-opts': { 'public-key': 'key', 'short-id': 'ab' } },
    { type: 'vmess', uuid: 'uuid', alterId: 1, cipher: 'auto', tls: true, network: 'ws', 'ws-opts': { path: '/socket', headers: { Host: 'ws.example', 'X-Config-File': 'remote-header' } }, servername: 'tls.example', alpn: ['h2'] },
    { type: 'hysteria2', password: 's:ecret', sni: 'h.example', obfs: 'salamander', 'obfs-password': 'opass' },
    { type: 'tuic', uuid: 'tuic-id', password: 'a:b', 'congestion-controller': 'bbr', 'udp-relay-mode': 'native', alpn: ['h3'] },
  ].map(connection => ({ ...common, ...connection }));
  const content = JSON.stringify({ proxies: [...connections, { ...connections[0], plugin: 'unknown' }], 'proxy-groups': [{ name: secret }], rules: [secret], 'external-controller': secret });
  const parsed = parseExternalSubscription(content);
  expect(parsed.skipReasons).toEqual([{ reason: '节点参数暂不支持', count: 1 }]);
  expect(parsed.urls).toEqual([]);
  expect(parsed.clashProxies).toEqual(connections);
  expect(JSON.stringify(parsed)).not.toContain(secret);
});

it('skips special outbounds, local options and malformed nodes individually', () => {
  const good = { type: 'socks5', name: 'Remote', server: 'remote.example', port: 1080 };
  const blocked = [
    ...['direct', 'reject', 'dns', 'exec', 'tailscale', 'zerotier', 'easytier'].map(type => ({ type })),
    { server: '' }, { port: 65536 }, { name: 1 }, { command: secret }, { 'ca-file': secret },
    { type: 'ssh', Private_Key: secret }, { type: 'ss', password: 'pass', cipher: 'none', plugin: '/local/plugin' },
    { 'plugin-opts': { Certificate: secret } }, { 'interface-name': 'lo' },
  ];
  const parsed = parseExternalSubscription(JSON.stringify({ proxies: [...blocked.map(fields => ({ ...good, ...fields })), good] }));
  expect(parsed.clashProxies).toEqual([good]);
  expect(parsed.skipReasons.reduce((count, item) => count + item.count, 0)).toBe(blocked.length);
  expect(JSON.stringify(parsed)).not.toContain(secret);
});

it('preserves YAML aliases, peers-only WireGuard endpoints and port hopping', () => {
  const parsed = parseExternalSubscription(`defaults: &connection {server: h.example, ports: '2000-3000'}
proxies:
  - {<<: *connection, name: HY, type: hysteria2, password: pass}
  - name: WG
    type: wireguard
    ip: 10.0.0.2
    private-key: aGVsbG8=
    peers: [{server: w.example, port: 443, public-key: cGVlcg==}]
`);
  expect(parsed.skipReasons).toEqual([]);
  expect(parsed.clashProxies).toEqual([
    { name: 'HY', type: 'hysteria2', password: 'pass', server: 'h.example', ports: '2000-3000' },
    { name: 'WG', type: 'wireguard', ip: '10.0.0.2', 'private-key': 'aGVsbG8=', peers: [{ server: 'w.example', port: 443, 'public-key': 'cGVlcg==' }] },
  ]);
});

it('restores last-good results across restarts and invalidates snapshots when the URL or enabled state changes', async () => {
  const root = await mkdtemp(join(tmpdir(), 'mio-external-')); roots.push(root);
  const paths = createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: root } });
  const reply = vi.fn(async (_url: string) => proxy);
  const open = () => new ExternalSourceService(new FileStateStore(paths), reply);
  const first = await open().create({ name: 'feed', url: upstream });
  expect(first).toMatchObject({ status: 'pending', maskedUrl: 'https://feed.example/…' });
  expect(reply).not.toHaveBeenCalled();
  const initial = await open().collect();
  expect(reply).toHaveBeenCalledWith(upstream);
  expect(initial.externalSources[0]!.lastSuccessAt).toBeNull();
  reply.mockRejectedValueOnce(new Error('timeout before publication'));
  expect((await open().collect()).sources).toEqual([]);
  await open().publishIfActive(await open().activeIds(), async () => {}, initial.reads);
  const lastSuccessAt = initial.reads[0]!.attemptedAt;
  reply.mockRejectedValueOnce(new Error(upstream));
  const cached = await open().collect();
  expect(cached.externalSources[0]).toMatchObject({ nodeCount: 1, lastSuccessAt, status: 'cached', usedCache: true });
  expect(cached.sources).toEqual(initial.sources);
  expect(JSON.stringify(cached)).not.toContain(secret);
  reply.mockResolvedValueOnce('broken');
  expect((await open().collect()).externalSources[0]).toMatchObject({ status: 'cached', lastSuccessAt });
  reply.mockResolvedValueOnce(proxy.replace('proxy.example', 'changed.example'));
  expect((await open().collect()).sources[0]?.url).toContain('changed.example');
  await open().update(first.id, { url: 'https://second.example/feed' });
  reply.mockRejectedValueOnce(new Error('failure'));
  const failed = await open().collect();
  expect(failed.sources).toEqual([]);
  expect(failed.externalSources[0]).toMatchObject({ status: 'failed', usedCache: false, lastSuccessAt: null });
  await open().collect();
  await open().update(first.id, { enabled: false });
  const reads = reply.mock.calls.length;
  expect((await open().collect()).sources).toEqual([]);
  expect(reply).toHaveBeenCalledTimes(reads);
  await open().update(first.id, { enabled: true });
  reply.mockRejectedValueOnce(new Error('failure'));
  expect((await open().collect()).sources).toEqual([]);
  let release!: (content: string) => void;
  const started = new Promise<void>(resolve => reply.mockImplementationOnce(() => new Promise(done => { release = done; resolve(); })));
  const pending = open().collect();
  await started;
  await open().remove(first.id);
  release(proxy);
  expect((await pending).sources).toEqual([]);
  expect(await open().list()).toEqual([]);
});

it('replaces legacy URL caches with native proxies only after publication and clears them on a format change', async () => {
  const root = await mkdtemp(join(tmpdir(), 'mio-external-')); roots.push(root);
  const paths = createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: root } });
  const state = new FileStateStore(paths);
  const reply = vi.fn(async () => proxy);
  const open = () => new ExternalSourceService(state, reply);
  const { id } = await open().create({ name: 'feed', url: upstream });
  const key = 'external-subscriptions/sources.json';
  const [legacy] = JSON.parse((await state.get(key))!);
  delete legacy.acceptedClashProxies;
  await state.set(key, JSON.stringify([{ ...legacy, acceptedUrls: [proxy], lastSuccessAt: new Date().toISOString() }]));
  const node = { type: 'http', name: 'HTTP', server: 'remote.example', port: 1080, password: secret, headers: { Authorization: secret } };
  reply.mockResolvedValueOnce(JSON.stringify({ proxies: [node] }));
  const native = await open().collect();
  expect(native.reads[0]).toMatchObject({ freshUrls: [], freshClashProxies: [node] });
  expect(native.sources).toMatchObject([{ url: '', clashProxy: node, externalSourceId: id }]);
  expect(native.externalSources[0]).toMatchObject({ status: 'success', nodeCount: 1 });
  await expect(open().publishIfActive([], async () => { throw new Error('publish failed'); }, native.reads)).rejects.toThrow('publish failed');
  reply.mockRejectedValueOnce(new Error());
  expect((await open().collect()).sources).toMatchObject([{ url: proxy }]);
  await open().publishIfActive([], async () => {}, native.reads);
  reply.mockRejectedValueOnce(new Error());
  const cached = await open().collect();
  expect(cached.sources).toEqual(native.sources);
  expect(cached.externalSources[0]).toMatchObject({ status: 'cached', lastSuccessAt: native.reads[0]!.attemptedAt });
  expect(JSON.stringify(await open().list())).not.toContain(secret);
  const links = await open().collect();
  await open().publishIfActive([], async () => {}, links.reads);
  reply.mockRejectedValueOnce(new Error());
  expect((await open().collect()).sources).toEqual(links.sources);
});

it('checks each destination before connecting, pins public DNS and enforces a total deadline', async () => {
  const resolve = vi.fn(async () => ['8.8.8.8']);
  const request = vi.fn<typeof requestExternalHop>().mockResolvedValue({ content: 'ok' });
  for (const value of ['file:///invalid', 'http://localhost', 'http://192.168.1.1', 'http://[::1]', 'http://[::ffff:127.0.0.1]', 'http://169.254.169.254']) {
    await expect(fetchExternalSubscription(value, { resolve, request })).rejects.toThrow();
  }
  expect(request).not.toHaveBeenCalled();
  resolve.mockResolvedValueOnce(['8.8.8.8', '10.0.0.1']);
  await expect(fetchExternalSubscription(upstream, { resolve, request })).rejects.toThrow('公网');
  expect(request).not.toHaveBeenCalled();
  request.mockResolvedValueOnce({ location: 'https://private.example/path' });
  resolve.mockResolvedValueOnce(['8.8.8.8']).mockResolvedValueOnce(['172.16.0.1']);
  await expect(fetchExternalSubscription(upstream, { resolve, request })).rejects.toThrow('公网');
  expect(request).toHaveBeenCalledTimes(1);
  request.mockResolvedValueOnce({ location: 'https://other.example/next' });
  expect(await fetchExternalSubscription(upstream, { resolve, request })).toBe('ok');
  expect(request.mock.calls.at(-1)?.[0].href).toBe('https://other.example/next');
  expect(request.mock.calls.at(-1)?.[1]).toBe('8.8.8.8');
  request.mockResolvedValue({ location: '/again' });
  await expect(fetchExternalSubscription(upstream, { resolve, request })).rejects.toThrow('次数');
  await expect(fetchExternalSubscription(upstream, { resolve: () => new Promise(() => {}), request, timeoutMs: 10 })).rejects.toThrow('超时');
});

it('requests the multi-protocol Clash Meta feed from upstreams that select formats by client', async () => {
  const ss = 'ss://YWVzLTEyOC1nY206c2VjcmV0@ss.example:443#SS';
  const trojan = { name: 'Trojan', type: 'trojan', server: 't.example', port: 443, password: 'test' };
  const server = createServer((req, res) => {
    res.end(/clash\.meta/i.test(req.headers['user-agent'] ?? '')
      ? JSON.stringify({ proxies: [MihomoAdapter.parseProxyUri(ss), trojan] }) : ss);
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  try {
    const address = server.address();
    if (!address || typeof address === 'string') throw new Error('fixture port missing');
    const { content } = await requestExternalHop(new URL(`http://fixture.invalid:${address.port}/sub`), '127.0.0.1', new AbortController().signal);
    expect(parseExternalSubscription(content!).clashProxies).toEqual([MihomoAdapter.parseProxyUri(ss), trojan]);
  } finally { server.close(); await once(server, 'close'); }
});

it('uses the selected IP for the socket, retains HTTP Host and rejects oversized response bodies', async () => {
  const server = createServer((req, res) => {
    if (req.url === '/large') res.end(Buffer.alloc(4 * 1024 * 1024 + 1));
    else res.end(req.headers.host);
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  try {
    const address = server.address();
    if (!address || typeof address === 'string') throw new Error('fixture port missing');
    const origin = `http://fixture.invalid:${address.port}`;
    const fetch = (path: string) => fetchExternalSubscription(origin + path, { resolve: async () => ['8.8.8.8'],
      request: (url, _ip, signal) => requestExternalHop(url, '127.0.0.1', signal) });
    expect(await fetch('/')).toBe(`fixture.invalid:${address.port}`);
    await expect(fetch('/large')).rejects.toThrow('4 MiB');
  } finally { server.close(); await once(server, 'close'); }
});

it('refreshes the external line catalog without publishing and retains IDs on unambiguous credential rotation', async () => {
  const root = await mkdtemp(join(tmpdir(), 'mio-lines-')); roots.push(root);
  const state = new FileStateStore(createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: root } }));
  let feed = 'trojan://first-secret@one.example:443#Same\ntrojan://second-secret@two.example:443#Same';
  const service = new ExternalSourceService(state, async () => feed, () => new Date('2026-08-01'), async entries =>
    new Map(entries.map(({ id, proxy }) => [id, proxy.server === 'one.example' ? 'reachable' : 'unreachable'])));
  const source = await service.create({ name: 'feed', url: upstream });
  const first = await service.refresh(source.id);
  expect(first?.lines.map(line => [line.name, line.health])).toEqual([['Same', 'reachable'], ['Same', 'unreachable']]);
  const id = first!.lines[0]!.id;
  expect(new Set(first!.lines.map(line => line.id)).size).toBe(2);
  expect(JSON.stringify(first)).not.toContain('secret');
  expect(await state.get('artifact-state/last-update.json')).toBeNull();
  feed = 'trojan://new-secret@one.example:443#Renamed';
  const next = await service.refresh(source.id);
  expect(next?.lines).toEqual([expect.objectContaining({ id, name: 'Renamed', health: 'reachable' })]);
  expect(await service.confirmedRemovedLineIds()).toContain(first!.lines[1]!.id);
  expect((await service.collect()).sources[0]).toMatchObject({ lineId: id, url: feed });
  feed = 'not a feed';
  expect((await service.refresh(source.id))?.source.status).toBe('failed');
  expect((await service.catalog())[0]?.id).toBe(id);
});

it('uses only selected published lines for 72 hours and explicit refresh does not extend the fallback', async () => {
  const root = await mkdtemp(join(tmpdir(), 'mio-source-expiry-')); roots.push(root);
  const state = new FileStateStore(createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: root } }));
  const start = Date.parse('2026-09-01T00:00:00Z');
  const hour = 3_600_000;
  let now = start;
  const fetch = vi.fn(async () => [proxy, 'trojan://pass@other.example:443#Other'].join('\n'));
  const open = () => new ExternalSourceService(state, fetch, () => new Date(now));
  const source = await open().create({ name: 'Upstream', url: upstream });
  const first = await open().refresh(source.id);
  const fresh = await open().collect();
  await open().publishIfActive([], async () => {}, fresh.reads, [first!.lines[0]!.id]);
  now += 48 * hour;
  await open().refresh(source.id);
  fetch.mockRejectedValue(new Error());
  now = start + 72 * hour;
  const boundary = await open().collect();
  expect(boundary.sources).toEqual([expect.objectContaining({ url: proxy })]);
  now += 1;
  const publish = vi.fn(async () => {});
  await expect(open().publishIfActive([], publish, boundary.reads)).rejects.toThrow('72 小时');
  expect(publish).not.toHaveBeenCalled();
  const expired = await open().collect();
  expect(expired.sources).toEqual([]);
  expect(expired.externalSources[0]).toMatchObject({ status: 'failed', usedCache: false });
});

it('persists pasted links, rejects invalid replacements, and keeps deleted IDs across restart without retaining credentials', async () => {
  const root = await mkdtemp(join(tmpdir(), 'mio-paste-')); roots.push(root);
  const state = new FileStateStore(createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: root } }));
  const fetch = vi.fn(async () => { throw new Error('unexpected network'); });
  const open = () => new ExternalSourceService(state, fetch);
  const content = 'trojan://paste-secret@one.example:443#First\ntrojan://paste-secret@two.example:443#Second';
  const source = await open().create({ kind: 'paste', name: 'Batch', content });
  const catalog = await open().catalog();
  expect(catalog.map(line => line.health)).toEqual(['untested', 'untested']);
  expect(JSON.stringify([source, catalog])).not.toContain('paste-secret');
  await expect(open().update(source.id, { content: 'invalid' })).rejects.toThrow();
  const keep = content.split('\n')[0]!;
  await open().update(source.id, { content: keep.replace('paste-secret', 'second-secret') });
  expect(await open().catalog()).toEqual([expect.objectContaining({ id: catalog[0]!.id })]);
  expect((await open().collect()).sources).toMatchObject([{ lineId: catalog[0]!.id, url: keep.replace('paste-secret', 'second-secret') }]);
  expect(await open().remove(source.id)).toBe(true);
  expect(await open().confirmedRemovedLineIds()).toEqual(expect.arrayContaining(catalog.map(line => line.id)));
  expect(await open().list()).toEqual([]);
  expect(await state.get('external-subscriptions/sources.json')).not.toMatch(/paste-secret|second-secret/);
  expect(fetch).not.toHaveBeenCalled();
});

it('keeps endpoint moves separate from an ambiguous name or a simultaneous credential replacement', async () => {
  const root = await mkdtemp(join(tmpdir(), 'mio-line-moves-')); roots.push(root);
  const state = new FileStateStore(createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: root } }));
  let feed = ['trojan://k@one.example:443#Same', 'trojan://k@two.example:443#Same', 'trojan://k@three.example:443#Unique'].join('\n');
  const external = new ExternalSourceService(state, async () => feed);
  const source = await external.create({ name: 'feed', url: upstream });
  const original = await external.refresh(source.id);
  feed = ['trojan://k@one.example:443#Same', 'trojan://k@other.example:443#Same', 'trojan://new@new.example:443#Unique'].join('\n');
  const collected = await external.collect();
  expect(collected.sources.map(line => line.lineId)).toEqual([original!.lines[0]!.id, undefined, undefined]);
});
