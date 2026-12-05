import { isIP } from 'node:net';
import YAML from 'yaml';
import { MihomoAdapter, normalizeCertificateFingerprint, type ClashProxy } from '../kernels/mihomoAdapter.js';

interface ParseResult { empty?: true; urls: string[]; clashProxies: ClashProxy[]; skipReasons: { reason: string; count: number }[] }
type Fields = Record<string, unknown>;
const invalid = '节点格式无效';
const unsupported = '节点参数暂不支持';
const unsupportedProtocol = '节点协议暂不支持';
const unsupportedSsCipher = '不支持的 Shadowsocks 加密算法';
const uriProtocols = ['ss', 'trojan', 'vless', 'vmess', 'hysteria2', 'tuic'] as const;
type Protocol = typeof uriProtocols[number];

// Match a complete account-status label and a value of the expected kind. Never rewrite the node name.
const quotaMessage = /^(?:剩余流量|剩餘流量|流量剩余|流量剩餘|traffic left|traffic remaining|remaining traffic)(?:\s*[:：]\s*|\s+)\d+(?:\.\d+)?\s*(?:[kmgtp]i?)?b$/iu;
const expiryMessage = /^(?:套餐到期(?:时间|時間)?|订阅到期(?:时间)?|訂閱到期(?:時間)?|到期时间|到期時間|过期时间|過期時間|expire date|expiry date|expires on|expires)(?:\s*[:：]\s*|\s+)(?:\d{4}[-/]\d{1,2}[-/]\d{1,2}(?:\s+\d{1,2}:\d{2}(?::\d{2})?)?|长期有效|長期有效|永久有效|不限期|never)$/iu;
const resetMessage = /^(?:距离下次重置(?:剩余|还有)?|距離下次重置(?:剩餘|還有)?)\s*(?:[:：]\s*)?\d+\s*天$/u;

export function isExternalInfoName(name: unknown): boolean {
  if (typeof name !== 'string') return false;
  const label = name.trim().replace(/^\[ss\]\s*/iu, '');
  return quotaMessage.test(label) || expiryMessage.test(label) || resetMessage.test(label);
}

// Methods registered by Mihomo's sing-shadowsocks2 backend.
const ssCiphers = new Set([
  'aes-128-ctr', 'aes-192-ctr', 'aes-256-ctr', 'aes-128-cfb', 'aes-192-cfb', 'aes-256-cfb',
  'aes-128-gcm', 'aes-192-gcm', 'aes-256-gcm', 'aes-128-ccm', 'aes-192-ccm', 'aes-256-ccm',
  'aes-128-gcm-siv', 'aes-256-gcm-siv', 'lea-128-gcm', 'lea-192-gcm', 'lea-256-gcm',
  'chacha20', 'xchacha20', 'chacha20-ietf', 'chacha20-ietf-poly1305', 'xchacha20-ietf-poly1305',
  'chacha8-ietf-poly1305', 'xchacha8-ietf-poly1305', 'rabbit128-poly1305', 'aegis-128l', 'aegis-256',
  'aez-384', 'deoxys-ii-256-128', 'rc4-md5', 'ascon128', 'ascon128a', 'none',
  '2022-blake3-aes-128-gcm', '2022-blake3-aes-256-gcm', '2022-blake3-chacha20-poly1305',
  '2022-blake3-aes-128-ccm', '2022-blake3-aes-256-ccm', '2022-blake3-chacha8-poly1305',
]);

function validateSsCredentials(proxy: Fields): void {
  const cipher = required(proxy.cipher);
  const password = required(proxy.password);
  if (!ssCiphers.has(cipher)) throw unsupportedSsCipher;
  if (cipher.startsWith('2022-')) {
    const keys = password.split(':');
    const size = cipher.includes('aes-128') ? 16 : 32;
    if (keys.length > 1 && cipher.includes('chacha')) throw invalid;
    for (const key of keys) {
      const decoded = Buffer.from(key, 'base64');
      if (decoded.length !== size || decoded.toString('base64') !== key) throw invalid;
    }
  }
}

function protocol(value: string | undefined): Protocol {
  if (value === 'hy2') return 'hysteria2';
  const match = uriProtocols.find(type => type === value);
  if (!match) throw unsupportedProtocol;
  return match;
}

function record(value: unknown): Fields {
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw invalid;
  return value as Fields;
}

function onlyKeys(value: Fields, allowed: string) {
  const keys = allowed.split(' ');
  if (Object.keys(value).some(key => !keys.includes(key))) throw unsupported;
}

function string(value: unknown): string {
  if (typeof value !== 'string' || /[\x00-\x1f\x7f\ufffd]/u.test(value)) throw invalid;
  return value;
}

function required(value: unknown): string {
  const result = string(value);
  if (!result.trim()) throw invalid;
  return result;
}

function integer(value: unknown): number {
  if (typeof value !== 'number' && !(typeof value === 'string' && /^\d+$/.test(value))) throw invalid;
  const result = Number(value);
  if (!Number.isSafeInteger(result) || result < 0) throw invalid;
  return result;
}

function validateHost(server: unknown) {
  const host = required(server);
  const ip = host.replace(/^\[(.*)\]$/, '$1');
  if (isIP(ip) === 6) return;
  if (!/^(?=.{1,253}\.?$)[a-z\d](?:[a-z\d-]{0,61}[a-z\d])?(?:\.[a-z\d](?:[a-z\d-]{0,61}[a-z\d])?)*\.?$/i.test(host)) throw invalid;
}

function validatePort(port: unknown) {
  const number = integer(port);
  if (number < 1 || number > 65535) throw invalid;
}

function validateAlpn(value: unknown) {
  if (!Array.isArray(value) || value.length === 0) throw invalid;
  for (const item of value) if (required(item).includes(',')) throw invalid;
}

function validatePorts(value: unknown) {
  for (const part of required(value).split(',')) {
    const range = /^(\d{1,5})(?:-(\d{1,5}))?$/.exec(part);
    if (!range) throw invalid;
    const first = Number(range[1]);
    const last = Number(range[2] ?? range[1]);
    if (first < 1 || last < first || last > 65535) throw invalid;
  }
}

function validateCredentials(proxy: Fields, type: string) {
  if (type === 'ss') {
    validateSsCredentials(proxy);
  } else if (type === 'vmess') {
    required(proxy.uuid);
    if (!['auto', 'none', 'zero', 'aes-128-gcm', 'chacha20-poly1305'].includes(required(proxy.cipher ?? 'auto').toLowerCase())) throw unsupported;
  } else if (type === 'vless') {
    required(proxy.uuid);
    if (proxy.flow && !['xtls-rprx-vision', 'xtls-rprx-vision-udp443'].includes(string(proxy.flow))) throw unsupported;
    if (proxy['reality-opts'] !== undefined) {
      if (proxy.tls === false) throw invalid;
      const reality = record(proxy['reality-opts']);
      required(reality['public-key']);
      if (reality['short-id'] !== undefined) string(reality['short-id']);
    }
  } else if (type === 'tuic' || type === 'trojan' || type === 'hysteria2') {
    if (type === 'tuic' && proxy.token !== undefined) required(proxy.token);
    else required(proxy.password);
    if (type === 'tuic') {
      if (proxy.token === undefined) required(proxy.uuid);
      if (proxy['udp-relay-mode'] !== undefined && !['native', 'quic'].includes(string(proxy['udp-relay-mode']))) throw unsupported;
      if (proxy['congestion-controller'] !== undefined && !['cubic', 'new_reno', 'bbr', 'bbr_meta_v1', 'bbr_meta_v2'].includes(string(proxy['congestion-controller']))) throw unsupported;
    }
    if (type === 'hysteria2') {
      if (proxy.fingerprint !== undefined && !normalizeCertificateFingerprint(string(proxy.fingerprint))) throw invalid;
      if (proxy.obfs !== undefined || proxy['obfs-password'] !== undefined) {
        if (!['salamander', 'gecko'].includes(required(proxy.obfs))) throw unsupported;
        required(proxy['obfs-password']);
      }
    }
  }
}

const specialOutbounds = new Set([
  'direct', 'reject', 'reject-drop', 'dns', 'pass', 'pass-rule', 'block', 'compatible', 'rematch', 'relay',
  'exec', 'command', 'shell', 'script', 'external', 'tailscale', 'zerotier', 'easytier',
  'select', 'url-test', 'fallback', 'load-balance',
]);
const inlinePlugins = new Set(['', 'obfs', 'v2ray-plugin', 'gost-plugin', 'shadow-tls', 'restls', 'jls', 'kcptun']);
const localFields = /(?:^|-)(?:file|dir|command|cmd|exec|executable|socket)(?:-|$)|^(?:<<|script|planet|interface-name|routing-mark|(?:ca|cert|key|plugin|config)-path)$/u;
const inlineCertificate = /^(?:-----BEGIN CERTIFICATE-----\r?\n[A-Za-z0-9+/=\r\n]+\n-----END CERTIFICATE-----\s*)+$/u;
const inlinePrivateKey = /^-----BEGIN ((?:[A-Z]+ )*PRIVATE KEY)-----\r?\n[A-Za-z0-9+/=,: \r\n-]+\n-----END \1-----\s*$/u;

function clashJson(value: unknown, type: string, depth = 0, parentOption = ''): unknown {
  if (depth > 64) throw invalid;
  if (Array.isArray(value)) return value.map(item => clashJson(item, type, depth + 1));
  if (value instanceof Map) {
    const entries: [string, unknown][] = [];
    for (const [key, field] of value) {
      if (typeof key !== 'string') throw invalid;
      // Mihomo matches option names case-insensitively and treats underscores as hyphens.
      const option = key.toUpperCase().toLowerCase().replaceAll('_', '-');
      if (key === '__proto__' || option === 'constructor' || option === 'prototype') throw unsupported;
      if (parentOption === 'headers' && (typeof field === 'string' || (Array.isArray(field) && field.every(item => typeof item === 'string')))) {
        entries.push([key, field]);
        continue;
      }
      if (localFields.test(option) || (option === 'path' && depth === 0)) throw unsupported;
      if (option === 'plugin' && (typeof field !== 'string' || !inlinePlugins.has(field))) throw unsupported;
      if (['ca', 'cert', 'certificate', 'client-cert'].includes(option) && field !== '' && (typeof field !== 'string' || !inlineCertificate.test(field))) throw unsupported;
      if ((option === 'private-key' || option === 'client-key') && field !== '') {
        // WireGuard and MASQUE decode inline base64. TLS and SSH also accept filenames.
        const base64Key = depth === 0 && (type === 'wireguard' || type === 'masque');
        if (typeof field !== 'string' || !(base64Key ? /^[A-Za-z0-9+/]+={0,2}$/ : inlinePrivateKey).test(field)) throw unsupported;
      }
      entries.push([key, clashJson(field, type, depth + 1, option)]);
    }
    return Object.fromEntries(entries);
  }
  if (value === null || typeof value === 'string' || typeof value === 'boolean' || (typeof value === 'number' && Number.isFinite(value))) return value;
  throw invalid;
}

function checkedClashProxy(input: unknown): ClashProxy | null {
  if (!(input instanceof Map)) throw invalid;
  if (isExternalInfoName(input.get('name'))) return null;
  const rawType = required(input.get('type'));
  const type = rawType === 'hy2' ? 'hysteria2' : rawType;
  if (!/^[a-z][a-z0-9-]*$/u.test(type) || specialOutbounds.has(type)) throw unsupportedProtocol;
  const proxy = record(clashJson(input, type));
  validateCredentials(proxy, type);
  if (type === 'wireguard' && Array.isArray(proxy.peers) && proxy.peers.length) {
    for (const peer of proxy.peers) {
      const { server, port } = record(peer);
      validateHost(server);
      validatePort(port);
    }
    if (proxy.server !== undefined) validateHost(proxy.server);
    if (proxy.port !== undefined) validatePort(proxy.port);
  } else {
    validateHost(proxy.server);
    const range = type === 'hysteria' || type === 'hysteria2' ? proxy.ports : type === 'mieru' ? proxy['port-range'] : undefined;
    if (range !== undefined && range !== '') validatePorts(range);
    if (!range || (proxy.port !== undefined && proxy.port !== 0 && proxy.port !== '0')) validatePort(proxy.port);
  }
  const name = proxy.name === undefined || proxy.name === '' ? `${type}-${proxy.server ?? 'peer'}` : required(proxy.name);
  return { ...proxy, name, type };
}

// Buffer's base64 decoder accepts garbage and truncated input. Validate both the alphabet and padding bits.
function base64(value: string): string {
  const raw = value.replace(/-/g, '+').replace(/_/g, '/');
  if (!raw || !/^[a-zA-Z0-9+/]+={0,2}$/.test(raw)) throw invalid;
  const data = Buffer.from(raw, 'base64');
  const encoded = data.toString('base64');
  if (raw !== encoded && raw !== encoded.replace(/=+$/, '')) throw invalid;
  return new TextDecoder('utf-8', { fatal: true }).decode(data);
}

const insecureKeys = 'insecure allowInsecure allow_insecure skip-cert-verify';
const uriTls = `sni alpn ${insecureKeys}`;
const uriStream = 'type host path serviceName service_name';
const uriKeys = {
  ss: '',
  vless: `${uriStream} ${uriTls} encryption security flow fp pbk sid servername mode spx`,
  trojan: `${uriStream} ${uriTls} security fp`,
  hysteria2: `${uriTls} security mport pinSHA256 obfs obfs-password obfs_password up upmbps down downmbps`,
  tuic: `${uriTls} congestion_control congestion-controller udp_relay_mode`,
};

function flag(value: unknown) {
  if (!['1', '0', 'true', 'false'].includes(String(value)) || typeof value === 'object') throw invalid;
}

// Older accepted caches may still contain VMess links without an explicit TLS verification policy.
export function normalizeExternalVmessTls(line: string, parsedBody?: Fields): string {
  try {
    const body = parsedBody ?? record(JSON.parse(base64(line.slice(8))));
    if (body.insecure !== undefined || body.allowInsecure !== undefined) return line;
    return `vmess://${Buffer.from(JSON.stringify({ ...body, insecure: '0' })).toString('base64')}`;
  } catch { return line; } // The caller reports malformed links through its normal skip handling.
}

function checkedUri(line: string): string | null {
  const type = protocol(line.split('://', 1)[0]);
  string(line);
  if (type === 'vmess') {
    const body = record(JSON.parse(base64(line.slice(8))));
    if (isExternalInfoName(body.ps)) return null;
    onlyKeys(body, 'v ps add port id aid scy net type host path tls sni fp alpn insecure allowInsecure udp');
    if (body.type && body.type !== 'none') throw unsupported;
    if (body.tls && !['tls', 'none'].includes(string(body.tls))) throw unsupported;
    if (body.aid !== undefined) integer(body.aid);
    for (const key of ['udp', 'insecure', 'allowInsecure']) if (body[key] !== undefined) flag(body[key]);
    for (const key of ['ps', 'add', 'id', 'scy', 'net', 'host', 'path', 'tls', 'sni', 'fp', 'alpn']) if (body[key] !== undefined) string(body[key]);
    line = normalizeExternalVmessTls(line, body);
  } else {
    if (type === 'ss' && !line.split(/[?#]/, 1)[0]!.includes('@')) {
      // Normalize legacy full-authority SS links for MihomoAdapter.
      const [, payload, suffix] = /^ss:\/\/([^?#]+)(.*)$/.exec(line) ?? [];
      const decoded = base64(payload ?? '');
      const at = decoded.lastIndexOf('@');
      if (at < 1) throw invalid;
      line = `ss://${Buffer.from(decoded.slice(0, at)).toString('base64url')}@${decoded.slice(at + 1)}${suffix}`;
    }
    const url = new URL(line);
    if (isExternalInfoName(decodeURIComponent(url.hash.slice(1)))) return null;
    if (!url.username || url.port === '0' || (url.pathname && url.pathname !== '/')) throw invalid;
    if (url.password && !['tuic', 'ss', 'hysteria2'].includes(type)) throw unsupported;
    if (type === 'ss' && !url.password) base64(decodeURIComponent(url.username));
    if (/%(?![\da-f]{2})/i.test(line)) throw invalid;
    const params = url.searchParams;
    const allowed = `${uriKeys[type]} udp`.split(' ');
    const seen = new Set<string>();
    for (const [key, value] of params) {
      if (!allowed.includes(key)) throw unsupported;
      if (seen.has(key)) throw invalid;
      seen.add(key);
      string(value);
      if ([...insecureKeys.split(' '), 'udp'].includes(key)) flag(value);
    }
    const network = params.get('type') || 'tcp';
    if (network !== 'ws' && (params.has('host') || params.has('path'))) throw unsupported;
    if (network !== 'grpc' && (params.has('serviceName') || params.has('service_name'))) throw unsupported;
    if (params.has('encryption') && params.get('encryption') !== 'none') throw unsupported;
    if (type === 'vless') {
      if (params.has('sni') && params.has('servername') && params.get('sni') !== params.get('servername')) throw invalid;
      // gRPC mode has no effect on a TCP transport. Only accept the default Reality spider path.
      if (params.has('mode') && !(network === 'tcp' && params.get('mode') === 'multi')) throw unsupported;
      if (params.has('spx') && !(params.get('security') === 'reality' && params.get('spx') === '/')) throw unsupported;
    }
    if (params.has('security') && !((type === 'trojan' || type === 'hysteria2') ? ['tls'] : ['tls', 'none', 'reality']).includes(params.get('security')!)) throw unsupported;
    if (params.get('security') !== 'reality' && (params.has('pbk') || params.has('sid'))) throw unsupported;
  }
  const decoded = MihomoAdapter.parseProxyUri(line);
  if (!decoded) throw invalid;
  validateHost(decoded.server);
  validatePort(decoded.port);
  string(decoded.name);
  if (decoded.network && !['tcp', 'ws', 'grpc'].includes(string(decoded.network))) throw unsupported;
  if (decoded.alpn !== undefined) validateAlpn(decoded.alpn);
  if (decoded.ports !== undefined) validatePorts(decoded.ports);
  validateCredentials(decoded, type);
  return line;
}

export function parseExternalSubscription(content: string): ParseResult {
  const urls: string[] = [];
  const clashProxies: ClashProxy[] = [];
  const counts = new Map<string, number>();
  const skip = (reason: string) => counts.set(reason, (counts.get(reason) ?? 0) + 1);
  const add = <T>(target: T[], parse: () => T | null) => {
    try {
      const node = parse();
      if (node !== null) target.push(node);
    } catch (error) { skip(error === unsupportedProtocol || error === unsupported || error === unsupportedSsCipher ? error : invalid); }
  };
  try {
    let input = content.trim();
    if (/^[\w+/=\s-]+$/.test(input)) input = base64(input.replace(/\s+/g, '')).trim();
    const lines = input.split(/\r?\n/).map(line => line.trim()).filter(line => line && !line.startsWith('#'));
    const uriStart = /^[a-z][a-z\d+.-]*:\/\//i;
    const collectUris = () => {
      for (const line of lines) add(urls, () => checkedUri(line));
    };
    if (lines.length && uriStart.test(lines[0]!)) {
      collectUris();
    } else {
      const doc = YAML.parseDocument(input, { prettyErrors: false, logLevel: 'silent', merge: true });
      if (doc.errors.length || doc.warnings.length) throw invalid;
      if (YAML.isMap(doc.contents)) {
        const proxies = doc.contents.get('proxies', true);
        if (!YAML.isSeq(proxies)) throw invalid;
        if (!proxies.items.length) return { empty: true, urls, clashProxies, skipReasons: [] };
        for (const proxy of proxies.toJS(doc, { mapAsMap: true, maxAliasCount: 50 })) add(clashProxies, () => checkedClashProxy(proxy));
      } else if (YAML.isScalar(doc.contents) && doc.contents.type === 'PLAIN' && lines.some(line => uriStart.test(line))) {
        collectUris();
      } else throw invalid;
    }
    if (!urls.length && !clashProxies.length && !counts.size) skip('订阅中没有代理节点');
  } catch { skip('订阅格式无效'); }
  return { urls, clashProxies, skipReasons: Array.from(counts, ([reason, count]) => ({ reason, count })) };
}
