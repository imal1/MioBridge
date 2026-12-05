import { lookup } from 'node:dns/promises';
import { isIP } from 'node:net';
import { networkInterfaces } from 'node:os';
import ipaddr from 'ipaddr.js';
// Bun's built-in undici shim omits custom connectors. Use the installed client on both runtimes.
import { Client, buildConnector } from 'undici/index.js';

const maxBytes = 4 * 1024 * 1024;
const maxFetchMs = 10_000;
const retryableErrors = new Set([
  'EADDRNOTAVAIL', 'EAFNOSUPPORT', 'ECONNABORTED', 'ECONNREFUSED', 'ECONNRESET', 'EHOSTDOWN',
  'EHOSTUNREACH', 'ENETDOWN', 'ENETUNREACH', 'EPIPE', 'ETIMEDOUT',
  'UND_ERR_SOCKET', 'UND_ERR_CONNECT_TIMEOUT', 'UND_ERR_HEADERS_TIMEOUT',
]);

export class SubscriptionReadError extends Error {}

export function isPublicExternalAddress(address: string) {
  if (!isIP(address)) return false;
  const ip = ipaddr.parse(address);
  if (ip.range() !== 'unicast' || (ip.kind() === 'ipv6' && (ip.toByteArray()[0]! & 0xe0) !== 0x20)) return false;
  return !Object.values(networkInterfaces()).flat().some(entry => entry && ipaddr.parse(entry.address).toNormalizedString() === ip.toNormalizedString());
}

export function validateExternalUrl(value: string): URL {
  let url: URL;
  try { url = new URL(value); } catch { throw new SubscriptionReadError('订阅地址无效'); }
  if (!['http:', 'https:'].includes(url.protocol)) throw new SubscriptionReadError('订阅地址仅支持 HTTP(S)');
  const host = url.hostname.toLowerCase().replace(/^\[|\]$|\.$/g, '');
  if (isIP(host) ? !isPublicExternalAddress(host) : !host.includes('.') || /(?:^|\.)(localhost|local|internal)$/.test(host)) {
    throw new SubscriptionReadError('订阅地址必须指向公网');
  }
  return url;
}

/** Keep the HTTP Host and TLS identity of the origin but connect only to the verified numeric address. */
export async function requestExternalHop(url: URL, address: string, signal: AbortSignal, onHeaders?: () => void) {
  const connect = buildConnector({ rejectUnauthorized: true, signal });
  const client = new Client(url.origin, {
    maxHeaderSize: 16 * 1024, maxResponseSize: maxBytes,
    connect: (options, callback) => connect({ ...options, hostname: address }, callback),
  });
  try {
    // Subscription servers use the client identifier to select their protocol set and output format.
    const headers: Record<string, string> = { 'accept-encoding': 'identity', 'user-agent': 'clash.meta (MioBridge)' };
    if (url.username || url.password) headers.authorization = 'Basic ' + Buffer.from(`${decodeURIComponent(url.username)}:${decodeURIComponent(url.password)}`).toString('base64');
    const response = await client.request({ path: url.pathname + url.search, method: 'GET', headers, signal });
    // Early exits destroy the socket before consuming the body. Its stream can emit a late error.
    response.body.on('error', () => {});
    onHeaders?.();
    if ([301, 302, 303, 307, 308].includes(response.statusCode)) {
      if (typeof response.headers.location !== 'string') throw new SubscriptionReadError('上游重定向缺少目标地址');
      return { location: response.headers.location };
    }
    if (response.statusCode < 200 || response.statusCode >= 300) throw new SubscriptionReadError(`上游返回 HTTP ${response.statusCode}`);
    if (Number(response.headers['content-length']) > maxBytes) throw new SubscriptionReadError('订阅内容超过 4 MiB');
    const chunks: Buffer[] = [];
    let size = 0;
    for await (const chunk of response.body) {
      size += chunk.length;
      if (size > maxBytes) throw new SubscriptionReadError('订阅内容超过 4 MiB');
      chunks.push(chunk);
    }
    return { content: Buffer.concat(chunks).toString('utf8') };
  } finally { await client.destroy(); }
}

// A slow primary can still win after the alternate starts. The first response headers select the only body to read.
async function requestWithFallback(url: URL, addresses: string[], request: typeof requestExternalHop,
  deadline: Promise<never>, remainingMs: number, onHeaders: () => void) {
  const first = addresses[0]!;
  const family = isIP(first);
  const alternate = addresses.find(ip => isIP(ip) !== family) ?? addresses.find(ip => ip !== first) ?? first;
  const primary = new AbortController();
  const backup = new AbortController();
  let stagger: ReturnType<typeof setTimeout> | undefined;
  const response = new Promise<Awaited<ReturnType<typeof requestExternalHop>>>((resolve, reject) => {
    function startBackup() {
      if (stagger === undefined) return;
      clearTimeout(stagger);
      stagger = undefined;
      void attempt(alternate, backup, primary);
    }
    async function attempt(ip: string, current: AbortController, other: AbortController) {
      try {
        const result = await request(url, ip, current.signal, () => {
          if (current.signal.aborted) return;
          clearTimeout(stagger);
          other.abort();
          onHeaders();
        });
        if (!current.signal.aborted) resolve(result);
      } catch (error) {
        if (current.signal.aborted) return;
        if (other.signal.aborted || !retryableErrors.has((error as NodeJS.ErrnoException)?.code ?? '')) {
          reject(error);
        } else {
          current.abort();
          startBackup();
        }
      }
    }
    stagger = setTimeout(startBackup, remainingMs / 2);
    void attempt(first, primary, backup);
  });
  try { return await Promise.race([response, deadline]); }
  finally { clearTimeout(stagger); primary.abort(); backup.abort(); }
}

export async function fetchExternalSubscription(input: string, options: {
  resolve?: (host: string) => Promise<string[]>; request?: typeof requestExternalHop; timeoutMs?: number;
} = {}): Promise<string> {
  const timeoutMs = Math.min(options.timeoutMs ?? maxFetchMs, maxFetchMs);
  const expiresAt = performance.now() + timeoutMs;
  let phase = '上游域名解析';
  let timer: ReturnType<typeof setTimeout> | undefined;
  const deadline = new Promise<never>((_, reject) => {
    timer = setTimeout(() => reject(new SubscriptionReadError(`${phase}超时`)), timeoutMs);
  });
  try {
    let url = validateExternalUrl(input);
    for (let hops = 0; hops <= 3; hops++) {
      const host = url.hostname.replace(/^\[|\]$/g, '');
      const resolve = options.resolve ?? (async host => (await lookup(host, { all: true })).map(answer => answer.address));
      phase = '上游域名解析';
      const addresses = isIP(host) ? [host] : await Promise.race([resolve(host), deadline]);
      if (!addresses.length || addresses.some(address => !isPublicExternalAddress(address))) throw new SubscriptionReadError('订阅地址必须指向公网');
      phase = '等待上游响应';
      const response = await requestWithFallback(url, addresses, options.request ?? requestExternalHop, deadline,
        expiresAt - performance.now(), () => { phase = '读取订阅内容'; });
      if (response.content !== undefined) return response.content;
      const next = validateExternalUrl(new URL(response.location!, url).href);
      if (url.protocol === 'https:' && next.protocol !== 'https:') throw new SubscriptionReadError('上游重定向降低了传输安全性');
      if (next.origin !== url.origin) { next.username = ''; next.password = ''; }
      url = next;
    }
    throw new SubscriptionReadError('上游重定向次数过多');
  } catch (error) {
    if (error instanceof SubscriptionReadError) throw error;
    const code = (error as NodeJS.ErrnoException)?.code;
    if (code === 'UND_ERR_RES_EXCEEDED_MAX_SIZE') throw new SubscriptionReadError('订阅内容超过 4 MiB');
    if (code === 'ETIMEDOUT' || (typeof code === 'string' && code.endsWith('_TIMEOUT'))) throw new SubscriptionReadError(`${phase}超时`);
    throw new SubscriptionReadError(`${phase}失败`);
  } finally { clearTimeout(timer); }
}
