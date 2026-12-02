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
    expect(parseExternalSubscription(input)).toEqual({ urls: [proxy], skipReasons: [] });
  }
  const input = `${proxy}\nunsupported://user@host.example:80\n${proxy.replace('type=ws', 'type=xhttp')}\nvmess://?`;
  const { urls, skipReasons } = parseExternalSubscription(input);
  expect(urls).toEqual([proxy]);
  expect(skipReasons).toHaveLength(3);
  expect(skipReasons.reduce((n, r) => n + r.count, 0)).toBe(3);
});

it('imports only representable YAML proxies and preserves their connection fields', () => {
  const common = { name: 'Point', server: 'node.example', port: 8443, udp: true };
  const connections = [
    { type: 'ss', cipher: 'aes-128-gcm', password: 'secret:pass' },
    { type: 'trojan', password: 'secure/secret', network: 'grpc', 'grpc-opts': { 'grpc-service-name': 'rpc' }, sni: 'tls.example', 'skip-cert-verify': true },
    { type: 'vless', uuid: 'u', network: 'tcp', tls: true, servername: 'tls.example', flow: 'xtls-rprx-vision', 'reality-opts': { 'public-key': 'key', 'short-id': 'ab' } },
    { type: 'vmess', uuid: 'uuid', alterId: 1, cipher: 'auto', tls: true, network: 'ws', 'ws-opts': { path: '/socket', headers: { Host: 'ws.example' } }, servername: 'tls.example', alpn: ['h2'] },
    { type: 'hysteria2', password: 's:ecret', sni: 'h.example', obfs: 'salamander', 'obfs-password': 'opass' },
    { type: 'tuic', uuid: 'tuic-id', password: 'a:b', 'congestion-controller': 'bbr', 'udp-relay-mode': 'native', alpn: ['h3'] },
  ].map(connection => ({ ...common, ...connection }));
  const content = JSON.stringify({ proxies: [...connections, { ...connections[0], plugin: 'unknown' }], 'proxy-groups': [{ name: secret }], rules: [secret], 'external-controller': secret });
  const parsed = parseExternalSubscription(content);
  expect(parsed.skipReasons).toEqual([{ reason: '节点参数暂不支持', count: 1 }]);
  expect(parsed.urls.map(MihomoAdapter.parseProxyUri)).toMatchObject(connections);
  expect(parsed.urls.join('\n')).not.toContain(secret);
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
