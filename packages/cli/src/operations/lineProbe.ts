import { spawn } from 'node:child_process';
import { lookup } from 'node:dns/promises';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { request } from 'node:http';
import { isIP } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { setTimeout as pause } from 'node:timers/promises';
import { isPublicExternalAddress, type ExternalLineProbe, type LineHealth, type UntestedReason } from '@miobridge/core';

type Entry = Parameters<ExternalLineProbe>[0][number];
const target = 'https://cp.cloudflare.com/generate_204';
const alias = 'miobridge-probe';
const protocols = new Set(['vless', 'vmess', 'trojan', 'ss', 'ssr', 'hysteria2', 'tuic', 'http', 'socks5', 'wireguard']);
const connectionFields = new Set(('name type server port username password uuid token cipher alterId alter-id flow network tls udp tfo ' +
  'servername sni skip-cert-verify alpn client-fingerprint fingerprint encryption packet-encoding xudp packet-addr ' +
  'ws-opts grpc-opts reality-opts http-opts h2-opts smux udp-over-tcp udp-relay-mode congestion-controller ' +
  'disable-sni reduce-rtt up down ports hop-interval obfs obfs-password protocol protocol-param obfs-param ' +
  'ip ipv6 private-key public-key pre-shared-key reserved mtu').split(' '));

async function pinned(entry: Entry): Promise<Entry['proxy'] | 'unsupported-config' | 'restricted-address'> {
  const proxy = entry.proxy;
  if (!protocols.has(proxy.type) || Object.keys(proxy).some(key => !connectionFields.has(key)) ||
      typeof proxy.server !== 'string' || !Number.isInteger(Number(proxy.port)) || Number(proxy.port) < 1 || Number(proxy.port) > 65535) return 'unsupported-config';
  // Only probe transports which dial the server directly. Preserve unusual native
  // configurations in the subscription without starting plugins, peer lists or chained outbounds.
  if (proxy.network && !['tcp', 'ws', 'grpc', 'http', 'h2'].includes(String(proxy.network))) return 'unsupported-config';
  const host = proxy.server.replace(/^\[|\]$/g, '');
  if (!isIP(host) && (!host.includes('.') || !/^[a-z0-9.-]+$/i.test(host))) return 'restricted-address';
  const addresses = isIP(host) ? [{ address: host }] : await lookup(host, { all: true });
  if (!addresses.length || addresses.some(({ address }) => !isPublicExternalAddress(address))) return 'restricted-address';
  const result: Entry['proxy'] = { ...proxy, name: alias, server: addresses[0]!.address };
  if (host !== result.server) {
    if (proxy.type === 'vmess' || proxy.type === 'vless') result.servername ??= host;
    else if (proxy.tls || ['trojan', 'hysteria2', 'tuic'].includes(proxy.type)) result.sni ??= host;
    if (proxy.network === 'ws') {
      const options = (proxy['ws-opts'] ?? {}) as { headers?: Record<string, string> };
      if (!Object.keys(options.headers ?? {}).some(key => key.toLowerCase() === 'host')) {
        result['ws-opts'] = { ...options, headers: { ...options.headers, Host: host } };
      }
    }
  }
  return result;
}

function controller(socketPath: string, path: string, signal: AbortSignal): Promise<{ status: number; data: string }> {
  return new Promise((resolve, reject) => {
    const req = request({ socketPath, path, method: 'GET', signal }, response => {
      let data = '';
      response.setEncoding('utf8').on('error', reject).on('data', (chunk: string) => {
        data += chunk;
        if (data.length > 65536) req.destroy(new Error('检测响应过大'));
      }).on('end', () => resolve({ status: response.statusCode ?? 0, data }));
    });
    req.on('error', reject).end();
  });
}

type ProbeOutcome = 'reachable' | 'unreachable' | UntestedReason;

async function testLine(binary: string, entry: Entry): Promise<ProbeOutcome> {
  const signal = AbortSignal.timeout(12_000);
  let proxy: Awaited<ReturnType<typeof pinned>> | undefined;
  try {
    proxy = await Promise.race([pinned(entry), pause(3000, undefined, { ref: false })]);
  } catch { return 'unreachable'; }
  if (!proxy) return 'dns-timeout';
  if (typeof proxy === 'string') return proxy;
  const dir = await mkdtemp(join(tmpdir(), 'mio-probe-'));
  const socket = join(dir, 'c');
  const config = join(dir, 'probe.json');
  let child: ReturnType<typeof spawn> | undefined;
  let finished: Promise<void> | undefined;
  try {
    await writeFile(config, JSON.stringify({ 'external-controller-unix': socket, 'allow-lan': false,
      'log-level': 'silent', proxies: [proxy], rules: ['MATCH,REJECT'] }), { mode: 0o600 });
    child = spawn(binary, ['-d', dir, '-f', config], { cwd: dir, stdio: 'ignore',
      env: { HOME: dir, XDG_CONFIG_HOME: dir, XDG_CACHE_HOME: dir, PATH: process.env.PATH } });
    let stopped = false;
    finished = new Promise(resolve => {
      child!.once('error', () => { stopped = true; });
      child!.once('close', () => { stopped = true; resolve(); });
    });
    const deadline = Date.now() + 3500;
    while (true) {
      try { if ((await controller(socket, '/version', signal)).status === 200) break; } catch { /* starting */ }
      if (stopped || Date.now() >= deadline || signal.aborted) return 'probe-unavailable';
      await pause(40);
    }
    const path = '/proxies/' + alias;
    const params = new URLSearchParams({ url: target, timeout: '5000', expected: '204' });
    const delay = await controller(socket, path + '/delay?' + params, signal);
    if (delay.status === 503 || delay.status === 504) return 'unreachable';
    if (delay.status !== 200) return 'probe-unavailable';
    // Mihomo may return a positive delay for an HTTP response with the wrong status.
    // Its per-URL health record includes the expected-status check.
    const details = await controller(socket, path, signal);
    if (details.status !== 200) return 'probe-unavailable';
    const alive: unknown = JSON.parse(details.data)?.extra?.[target]?.alive;
    return typeof alive === 'boolean' ? (alive ? 'reachable' : 'unreachable') : 'probe-unavailable';
  } finally {
    child?.kill('SIGKILL');
    await finished;
    await rm(dir, { recursive: true, force: true });
  }
}

export function createLineProbe(findBinary: () => Promise<string | null>): ExternalLineProbe {
  return async (entries, onLineFinished) => {
    const binary = await findBinary();
    const results = new Map<string, LineHealth>();
    // Bound simultaneous kernels and DNS lookups. A malformed config affects only that line.
    let index = 0;
    async function worker() {
      while (index < entries.length) {
        const entry = entries[index++]!;
        const result = binary ? await testLine(binary, entry).catch(() => 'probe-unavailable' as const) : 'missing-kernel';
        if (result === 'reachable' || result === 'unreachable') {
          results.set(entry.id, result);
          onLineFinished?.(entry.id);
        } else {
          results.set(entry.id, 'untested');
          onLineFinished?.(entry.id, result);
        }
      }
    }
    await Promise.all(Array.from({ length: Math.min(4, entries.length) }, worker));
    return results;
  };
}
