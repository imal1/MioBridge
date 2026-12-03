import type { KernelType } from '../kernels/types.js';
import { clashProxyReferences, MihomoAdapter, MIHOMO_RESERVED_NAMES, type ClashProxy } from '../kernels/mihomoAdapter.js';
import { proxyUrlProtocol } from '../nodes/nodeProxy.js';
import type { NodeProxyConfig } from '../nodes/types.js';
import { normalizeExternalVmessTls } from './externalParser.js';

export interface CollectedProxySource {
  url: string; kernel: KernelType | 'external'; nodeId: string; location: string;
  clashProxy?: ClashProxy;
  /** Stable owner of a published external link. Its nodeId identifies the collected revision. */
  externalSourceId?: string;
  nodeName?: string;
  lineId?: string;
  /** 来源所属节点的订阅出口设置；由收集方附带，生成产物时统一应用。 */
  proxy?: NodeProxyConfig;
}
export interface ClashSubscriptionResult { content: string; errors: string[] }
interface NamedSource { source: CollectedProxySource; baseName: string; protocol: string; vmess?: Record<string, unknown> }

// Sort mapping keys at every level. Sequence order (such as ALPN preference) is significant.
function stableJson(value: unknown): string {
  return JSON.stringify(value, (_key, item) => item && typeof item === 'object' && !Array.isArray(item)
    ? Object.fromEntries(Object.keys(item).sort().map(key => [key, item[key]])) : item);
}

export function sourceIdentity(source: CollectedProxySource): string {
  return source.clashProxy ? `clash:${stableJson(source.clashProxy)}` : source.url;
}

export function dedupeProxySources(sources: readonly CollectedProxySource[]): CollectedProxySource[] {
  const unique = new Map<string, CollectedProxySource>();
  for (const source of sources) {
    const key = source.clashProxy ? stableJson([source.externalSourceId, source.nodeId, source.clashProxy]) : source.url;
    if (!unique.has(key)) unique.set(key, source);
  }
  return [...unique.values()];
}

function fragment(url: string): string {
  const index = url.indexOf('#');
  if (index < 0) return '';
  try { return decodeURIComponent(url.slice(index + 1)); } catch { return url.slice(index + 1); }
}

function readSource(source: CollectedProxySource): NamedSource {
  // 配置了显示名称的节点已由 applyNodeDisplayNames 写入最终名称，不再叠加地域前缀。
  const prefix = source.proxy?.displayName ? '' : source.location;
  if (source.clashProxy) {
    return { source, baseName: [prefix, source.clashProxy.name].filter(Boolean).join(' '), protocol: source.clashProxy.type };
  }
  if (source.url.startsWith('vmess://')) {
    const vmess = JSON.parse(Buffer.from(source.url.slice(8), 'base64').toString('utf8')) as Record<string, unknown>;
    const original = typeof vmess.ps === 'string' ? vmess.ps : '';
    return { source, baseName: [prefix, original].filter(Boolean).join(' '), protocol: 'vmess', vmess };
  }
  const protocol = source.url.slice(0, source.url.indexOf('://'));
  return { source, baseName: [prefix, fragment(source.url)].filter(Boolean).join(' '), protocol };
}

function rewrite(named: NamedSource, name: string): string {
  if (named.protocol === 'vmess' && named.vmess) {
    return `vmess://${Buffer.from(JSON.stringify({ ...named.vmess, ps: name })).toString('base64')}`;
  }
  const index = named.source.url.indexOf('#');
  return `${index < 0 ? named.source.url : named.source.url.slice(0, index)}#${encodeURIComponent(name)}`;
}

function renameSource(named: NamedSource, name: string): CollectedProxySource {
  const { source } = named;
  if (source.clashProxy) return { ...source, url: '', clashProxy: { ...source.clashProxy, name } };
  return { ...source, url: rewrite(named, name) };
}

const PROTOCOL_LABELS: Readonly<Record<string, string>> = {
  vless: 'VLESS', vmess: 'VMess', trojan: 'Trojan', hysteria2: 'Hysteria2', tuic: 'TUIC',
  ss: 'Shadowsocks', ssr: 'SSR', wireguard: 'WireGuard',
};

/**
 * Renames the sources of nodes that carry an explicit `proxy.displayName` to
 * "<displayName> <protocol>" (numbered when a protocol repeats).
 */
export function applyNodeDisplayNames(sources: readonly CollectedProxySource[]): CollectedProxySource[] {
  const counts = new Map<string, number>();
  return sources.map(source => {
    const displayName = source.proxy?.displayName;
    if (!displayName) return source;
    try {
      const named = readSource(source);
      const protocol = source.clashProxy?.type ?? proxyUrlProtocol(source.url);
      const base = `${displayName} ${PROTOCOL_LABELS[protocol] ?? protocol}`;
      const seen = (counts.get(base) ?? 0) + 1;
      counts.set(base, seen);
      return renameSource(named, seen > 1 ? `${base} ${seen}` : base);
    } catch { return source; /* Clash 命名阶段会把不可解析的来源报告为警告。 */ }
  });
}

function assignNames(named: NamedSource[], reservedNames: readonly string[] = []) {
  const used = new Set(reservedNames);
  const nextSuffix = new Map<string, number>();
  return named.map(item => {
    const base = item.baseName || `${item.source.location || '代理节点'} ${item.protocol}`;
    let name = base;
    let suffix = nextSuffix.get(base) ?? 2;
    while (used.has(name)) name = `${base} ${suffix++}`;
    nextSuffix.set(base, suffix);
    used.add(name);
    return { name, source: renameSource(item, name) };
  });
}

const builtins = new Set<string>(MIHOMO_RESERVED_NAMES);

interface MergeEntry {
  source: CollectedProxySource;
  connection: Record<string, unknown>;
  alias: string;
  key: string;
  references: Map<string, MergeEntry>;
  dependents: MergeEntry[];
  remaining: number;
  group?: MergeGroup;
}
interface MergeGroup { id: number; entry: MergeEntry }

// URI parsing materializes these Mihomo defaults. Use them only for URI/native
// matching so distinct native configurations keep their exact fields.
function uriDefaults(type: string): Record<string, unknown> {
  switch (type) {
    case 'vmess': return { network: 'tcp', tls: false, 'skip-cert-verify': false, alterId: 0, cipher: 'auto' };
    case 'vless': return { network: 'tcp', tls: false, 'skip-cert-verify': false };
    case 'trojan': return { network: 'tcp', 'skip-cert-verify': false };
    case 'tuic': case 'hysteria2': return { 'skip-cert-verify': false };
    default: return {};
  }
}

function aliasKey(source: CollectedProxySource, name: string): string {
  return JSON.stringify([source.kernel, source.externalSourceId, source.nodeId, name]);
}

export function mergeSubscriptionSources(candidates: CollectedProxySource[], warnings: string[], reservedNames: readonly string[] = [], assignFinalNames = false) {
  const blockingErrors: string[] = [];
  if (!assignFinalNames && !candidates.some(source => source.kernel === 'external')) return { sources: applyNodeDisplayNames(dedupeProxySources(candidates)), blockingErrors };

  const entries: MergeEntry[] = [];
  const aliases = new Map<string, MergeEntry | null>();
  const uriEquivalents = new Map<string, string>();
  for (let source of candidates) {
    if (!source.clashProxy && source.kernel === 'external' && source.url.startsWith('vmess://')) {
      source = { ...source, url: normalizeExternalVmessTls(source.url) };
    }
    const proxy = source.clashProxy ?? MihomoAdapter.parseProxyUri(source.url);
    if (!proxy) {
      if (source.kernel === 'external') warnings.push(`节点 ${source.nodeId} 有无法转换的代理，已跳过`);
      else blockingErrors.push(`纳管节点 ${source.nodeId} 的 ${proxyUrlProtocol(source.url)} 代理无法转换为 Clash 配置，已阻止混合发布`);
      continue;
    }
    const { name, ...connection } = proxy;
    const key = stableJson(connection);
    entries.push({ source, connection, key, alias: aliasKey(source, name), references: new Map(), dependents: [], remaining: 0 });
    if (source.clashProxy) {
      uriEquivalents.set(key, key);
      const equivalent = stableJson({ ...uriDefaults(proxy.type), ...connection });
      if (!uriEquivalents.has(equivalent)) uriEquivalents.set(equivalent, key);
    }
  }

  for (const entry of entries) {
    if (!entry.source.clashProxy) entry.key = uriEquivalents.get(entry.key) ?? entry.key;
    const previous = aliases.get(entry.alias);
    if (previous === undefined) aliases.set(entry.alias, entry);
    else if (previous && previous.key !== entry.key) aliases.set(entry.alias, null);
  }
  for (const entry of entries) {
    for (const [field, name] of clashProxyReferences(entry.connection)) {
      const target = typeof name === 'string' ? aliases.get(aliasKey(entry.source, name)) : null;
      if (target) {
        entry.references.set(field, target);
        target.dependents.push(entry);
      } else if (!(target === undefined && typeof name === 'string' && builtins.has(name))) {
        blockingErrors.push(`节点 ${entry.source.nodeId} 的 ${field} 在同一来源中缺少唯一目标`);
      }
    }
    entry.remaining = entry.references.size;
  }
  if (blockingErrors.length) return { sources: candidates, blockingErrors };

  // Resolve targets before dependents, including forward references. Identical
  // dialer names in different feeds are equivalent only if their targets merge.
  const ready = entries.filter(entry => entry.remaining === 0);
  const groups = new Map<string, MergeGroup>();
  for (const entry of ready) {
    let key = entry.key;
    if (entry.references.size) {
      const connection = { ...entry.connection };
      for (const [field, target] of entry.references) connection[field] = target.group!.id;
      key = stableJson(connection);
    }
    const group = groups.get(key) ?? { id: groups.size, entry };
    if (entry.source.clashProxy && !group.entry.source.clashProxy) group.entry = entry;
    groups.set(key, group);
    entry.group = group;
    for (const dependent of entry.dependents) {
      dependent.remaining -= 1;
      if (dependent.remaining === 0) ready.push(dependent);
    }
  }
  if (ready.length !== entries.length) return { sources: candidates, blockingErrors: ['代理引用存在循环，已阻止混合发布'] };

  const ordered = [...new Set(entries.map(entry => entry.group!))];
  const sources = applyNodeDisplayNames(ordered.map(group => group.entry.source));
  const named = assignNames(sources.map(readSource), [...builtins, ...reservedNames]);
  const names = new Map(ordered.map((group, i) => [group, named[i]!.name]));
  for (const [i, group] of ordered.entries()) {
    for (const [field, target] of group.entry.references) named[i]!.source.clashProxy![field] = names.get(target.group!);
  }
  return { sources: named.map(item => item.source), blockingErrors };
}

function render(named: NamedSource[]): string {
  return assignNames(named).map(item => item.source.url).filter(Boolean).join('\n');
}

export function buildClashSubscription(sources: readonly CollectedProxySource[]): string {
  return render(dedupeProxySources(sources).map(readSource));
}

export function buildClashSubscriptionResult(sources: readonly CollectedProxySource[]): ClashSubscriptionResult {
  const named: NamedSource[] = [];
  const errors: string[] = [];
  for (const source of dedupeProxySources(sources)) {
    try { named.push(readSource(source)); }
    catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      errors.push(`节点 ${source.nodeId} 内核 ${source.kernel} 的 Clash 来源命名失败: ${message}`);
    }
  }
  return { content: render(named), errors };
}
