import { isIP } from 'node:net';
import YAML from 'yaml';
import { MihomoAdapter } from '../kernels/mihomoAdapter.js';

interface ParseResult { urls: string[]; skipReasons: { reason: string; count: number }[] }
type Fields = Record<string, unknown>;
const invalid = '节点格式无效';
const unsupported = '节点参数暂不支持';
const unsupportedProtocol = '节点协议暂不支持';
const streamFields = 'network ws-opts grpc-opts';
const tlsFields = 'skip-cert-verify alpn';
const fields = {
  ss: 'cipher password',
  trojan: `password sni client-fingerprint ${streamFields} ${tlsFields}`,
  vless: `uuid tls servername flow client-fingerprint reality-opts ${streamFields} ${tlsFields}`,
  vmess: `uuid tls servername alterId cipher client-fingerprint ${streamFields} ${tlsFields}`,
  hysteria2: `password sni obfs obfs-password up down ${tlsFields}`,
  tuic: `uuid password sni congestion-controller udp-relay-mode ${tlsFields}`,
};
type Protocol = keyof typeof fields;

function protocol(value: unknown): Protocol {
  if (value === 'hy2') return 'hysteria2';
  if (typeof value !== 'string' || !Object.hasOwn(fields, value)) throw unsupportedProtocol;
  return value as Protocol;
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

function boolean(value: unknown): boolean {
  if (typeof value !== 'boolean') throw invalid;
  return value;
}

function integer(value: unknown): number {
  if (typeof value !== 'number' && !(typeof value === 'string' && /^\d+$/.test(value))) throw invalid;
  const result = Number(value);
  if (!Number.isSafeInteger(result) || result < 0) throw invalid;
  return result;
}

function endpoint(server: unknown, port: unknown) {
  const host = required(server);
  const ip = host.replace(/^\[(.*)\]$/, '$1');
  const number = integer(port);
  if (number < 1 || number > 65535) throw invalid;
  if (isIP(ip) === 6) return `[${ip}]:${number}`;
  if (!/^(?=.{1,253}\.?$)[a-z\d](?:[a-z\d-]{0,61}[a-z\d])?(?:\.[a-z\d](?:[a-z\d-]{0,61}[a-z\d])?)*\.?$/i.test(host)) throw invalid;
  return `${host}:${number}`;
}

function values(value: unknown): string {
  if (!Array.isArray(value) || value.length === 0) throw invalid;
  return value.map(item => {
    const token = required(item);
    if (token.includes(',')) throw invalid;
    return token;
  }).join(',');
}

function stream(proxy: Fields, params: URLSearchParams) {
  const network = proxy.network === undefined ? 'tcp' : string(proxy.network);
  if (!['tcp', 'ws', 'grpc'].includes(network)) throw unsupported;
  params.set('type', network);
  if (proxy['ws-opts'] !== undefined) {
    if (network !== 'ws') throw unsupported;
    const ws = record(proxy['ws-opts']);
    onlyKeys(ws, 'path headers');
    if (ws.path !== undefined) params.set('path', required(ws.path));
    if (ws.headers !== undefined) {
      const headers = record(ws.headers);
      onlyKeys(headers, 'Host host');
      if (Object.keys(headers).length > 1) throw invalid;
      if (Object.keys(headers).length) params.set('host', required(headers.Host ?? headers.host));
    }
  }
  if (proxy['grpc-opts'] !== undefined) {
    if (network !== 'grpc') throw unsupported;
    const grpc = record(proxy['grpc-opts']);
    onlyKeys(grpc, 'grpc-service-name');
    if (grpc['grpc-service-name'] !== undefined) params.set('serviceName', string(grpc['grpc-service-name']));
  }
}

function clashUri(input: unknown): string {
  const p = record(input);
  const type = protocol(p.type);
  onlyKeys(p, `name type server port udp ${fields[type]}`);
  const address = endpoint(p.server, p.port);
  const name = p.name === undefined ? '' : string(p.name);
  const params = new URLSearchParams();
  if (p.udp !== undefined) params.set('udp', boolean(p.udp) ? '1' : '0');
  if (p.alpn !== undefined) params.set('alpn', values(p.alpn));
  if (p['skip-cert-verify'] !== undefined) params.set(type === 'tuic' ? 'allow_insecure' : 'insecure', boolean(p['skip-cert-verify']) ? '1' : '0');
  for (const [field, param] of Object.entries({ sni: 'sni', servername: 'sni', 'client-fingerprint': 'fp', flow: 'flow', obfs: 'obfs', 'obfs-password': 'obfs-password', 'congestion-controller': 'congestion_control', 'udp-relay-mode': 'udp_relay_mode' })) {
    if (p[field] !== undefined) params.set(param, string(p[field]));
  }
  if (type === 'vless' || type === 'vmess' || type === 'trojan') stream(p, params);
  const tls = p.tls === undefined ? false : boolean(p.tls);
  if (type === 'vmess') {
    const body = { v: '2', ps: name, add: string(p.server).replace(/^\[|\]$/g, ''), port: String(p.port), id: required(p.uuid),
      aid: String(integer(p.alterId ?? 0)), scy: required(p.cipher ?? 'auto'), net: params.get('type'), type: 'none',
      host: params.get('host') ?? '', path: params.get('serviceName') ?? params.get('path') ?? '', tls: tls ? 'tls' : '',
      sni: params.get('sni') ?? '', fp: params.get('fp') ?? '', alpn: params.get('alpn') ?? '',
      insecure: params.get('insecure') ?? '0', ...(params.has('udp') ? { udp: params.get('udp') } : {}) };
    return `vmess://${Buffer.from(JSON.stringify(body)).toString('base64')}`;
  }
  let auth: string;
  if (type === 'ss') {
    const cipher = required(p.cipher);
    if (cipher.includes(':')) throw invalid;
    auth = Buffer.from(`${cipher}:${required(p.password)}`).toString('base64url');
  } else if (type === 'vless') {
    auth = encodeURIComponent(required(p.uuid));
    if (p['reality-opts'] !== undefined) {
      const reality = record(p['reality-opts']);
      onlyKeys(reality, 'public-key short-id');
      if (p.tls === false) throw invalid;
      params.set('security', 'reality');
      params.set('pbk', required(reality['public-key']));
      if (reality['short-id'] !== undefined) params.set('sid', string(reality['short-id']));
    } else params.set('security', tls ? 'tls' : 'none');
  } else {
    auth = encodeURIComponent(required(p.password));
    if (type === 'tuic') auth = `${encodeURIComponent(required(p.uuid))}:${auth}`;
    for (const field of ['up', 'down']) {
      if (p[field] !== undefined) params.set(field, typeof p[field] === 'number' ? String(integer(p[field])) : required(p[field]));
    }
  }
  return `${type}://${auth}@${address}${params.size ? `?${params}` : ''}${name ? `#${encodeURIComponent(name)}` : ''}`;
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
  vless: `${uriStream} ${uriTls} encryption security flow fp pbk sid`,
  trojan: `${uriStream} ${uriTls} security fp`,
  hysteria2: `${uriTls} obfs obfs-password obfs_password up upmbps down downmbps`,
  tuic: `${uriTls} congestion_control congestion-controller udp_relay_mode`,
};

function flag(value: unknown) {
  if (!['1', '0', 'true', 'false'].includes(String(value)) || typeof value === 'object') throw invalid;
}

function checkedUri(line: string): string {
  const type = protocol(line.split('://', 1)[0]);
  string(line);
  if (type === 'vmess') {
    const body = record(JSON.parse(base64(line.slice(8))));
    onlyKeys(body, 'v ps add port id aid scy net type host path tls sni fp alpn insecure allowInsecure udp');
    if (body.type && body.type !== 'none') throw unsupported;
    if (body.tls && !['tls', 'none'].includes(string(body.tls))) throw unsupported;
    if (body.aid !== undefined) integer(body.aid);
    for (const key of ['udp', 'insecure', 'allowInsecure']) if (body[key] !== undefined) flag(body[key]);
    for (const key of ['ps', 'add', 'id', 'scy', 'net', 'host', 'path', 'tls', 'sni', 'fp', 'alpn']) if (body[key] !== undefined) string(body[key]);
  } else {
    if (type === 'ss' && !line.split(/[?#]/, 1)[0]!.includes('@')) {
      // Legacy SS encodes the entire authority; emit SIP002 so all three artifacts can consume it.
      const [, payload, suffix] = /^ss:\/\/([^?#]+)(.*)$/.exec(line) ?? [];
      const decoded = base64(payload ?? '');
      const at = decoded.lastIndexOf('@');
      if (at < 1) throw invalid;
      line = `ss://${Buffer.from(decoded.slice(0, at)).toString('base64url')}@${decoded.slice(at + 1)}${suffix}`;
    }
    const url = new URL(line);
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
    if (params.has('security') && !(type === 'trojan' ? ['tls'] : ['tls', 'none', 'reality']).includes(params.get('security')!)) throw unsupported;
    if (params.get('security') !== 'reality' && (params.has('pbk') || params.has('sid'))) throw unsupported;
  }
  const decoded = MihomoAdapter.parseProxyUri(line);
  if (!decoded) throw invalid;
  // Apply the same address, auth, transport and TLS validation to all three formats.
  clashUri(decoded);
  return line;
}

export function parseExternalSubscription(content: string): ParseResult {
  const urls: string[] = [];
  const counts = new Map<string, number>();
  const skip = (reason: string) => counts.set(reason, (counts.get(reason) ?? 0) + 1);
  const add = <T>(item: T, convert: (value: T) => string) => {
    try { urls.push(convert(item)); }
    catch (error) { skip(error === unsupportedProtocol || error === unsupported ? error : invalid); }
  };
  try {
    let input = content.trim();
    if (/^[\w+/=\s-]+$/.test(input)) input = base64(input.replace(/\s+/g, '')).trim();
    const lines = input.split(/\r?\n/).map(line => line.trim()).filter(line => line && !line.startsWith('#'));
    const uriStart = /^[a-z][a-z\d+.-]*:\/\//i;
    if (lines.length && uriStart.test(lines[0]!)) {
      for (const line of lines) add(line, checkedUri);
    } else {
      const doc = YAML.parseDocument(input, { prettyErrors: false, logLevel: 'silent' });
      if (doc.errors.length || doc.warnings.length) throw invalid;
      if (YAML.isMap(doc.contents)) {
        const proxies = doc.contents.get('proxies', true);
        if (!YAML.isSeq(proxies)) throw invalid;
        for (const proxy of proxies.toJS(doc, { maxAliasCount: 50 })) add(proxy, clashUri);
      } else if (YAML.isScalar(doc.contents) && doc.contents.type === 'PLAIN' && lines.some(line => uriStart.test(line))) {
        for (const line of lines) add(line, checkedUri);
      } else throw invalid;
    }
    if (!urls.length && !counts.size) skip('订阅中没有代理节点');
  } catch { skip('订阅格式无效'); }
  return { urls, skipReasons: Array.from(counts, ([reason, count]) => ({ reason, count })) };
}
