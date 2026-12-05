import { createHash, randomUUID } from 'node:crypto';
import { isExternalInfoName } from './externalParser.js';
import { MihomoAdapter, type ClashProxy } from '../kernels/mihomoAdapter.js';

export type LineHealth = 'reachable' | 'unreachable' | 'untested';
export type UntestedReason = 'not-run' | 'missing-kernel' | 'unsupported-config' | 'restricted-address' | 'dns-timeout' | 'probe-unavailable';
export interface ExternalLine {
  id: string; sourceId: string; sourceName: string; name: string; protocol: string;
  health: LineHealth; checkedAt: string | null; untestedReason?: UntestedReason;
}
export interface StoredLine {
  id: string; proxy: ClashProxy; url?: string;
  health: LineHealth; checkedAt: string | null; untestedReason?: UntestedReason;
}
export type ExternalLineProbe = (entries: readonly Pick<StoredLine, 'id' | 'proxy'>[],
  onLineFinished?: (id: string, untestedReason?: UntestedReason) => void) => Promise<ReadonlyMap<string, LineHealth>>;

type MatchMode = 'exact' | 'withoutCredentials' | 'withoutEndpoint';

function connection(proxy: ClashProxy, mode: MatchMode): string {
  const { name, ...fields } = proxy;
  if (mode === 'withoutEndpoint') {
    delete fields.server;
    delete fields.port;
  }
  if (mode === 'withoutCredentials') {
    delete fields.password;
    delete fields.uuid;
  }
  return JSON.stringify(mode === 'withoutEndpoint' ? [name, fields] : fields, (_key, value) => value && typeof value === 'object' && !Array.isArray(value)
    ? Object.fromEntries(Object.keys(value).sort().map(key => [key, value[key]])) : value);
}

type Candidate = Pick<StoredLine, 'proxy' | 'url'>;

export function legacyConnectionKey(proxy: ClashProxy): string {
  return createHash('sha256').update(connection(proxy, 'exact')).digest('hex');
}

export function lineCandidates(urls: readonly string[], proxies: readonly ClashProxy[]): Candidate[] {
  const candidates: Candidate[] = [];
  for (const url of urls) {
    const proxy = MihomoAdapter.parseProxyUri(url);
    if (proxy) candidates.push({ url, proxy });
  }
  // Previously published fallback data can predate filtering during subscription parsing.
  return [...candidates, ...proxies.map(proxy => ({ proxy }))].filter(({ proxy }) => !isExternalInfoName(proxy.name));
}

function byConnection<T extends Candidate>(items: readonly T[], mode: MatchMode) {
  const groups = new Map<string, T[]>();
  for (const item of items) {
    const key = connection(item.proxy, mode);
    const matches = groups.get(key);
    if (matches) matches.push(item);
    else groups.set(key, [item]);
  }
  return groups;
}

// First consume exact connections. A remaining one-to-one match can then safely inherit
// the previous ID after a credential change, even when multiple lines share an endpoint.
export function matchLines(candidates: Candidate[], previous: readonly StoredLine[]): Map<string, StoredLine> {
  const current = byConnection(candidates, 'exact');
  const exact = new Map(previous.map(line => [connection(line.proxy, 'exact'), line]));
  const matched = new Map<string, StoredLine>();
  const used = new Set<string>();
  const added: Candidate[] = [];
  for (const [key, [candidate]] of current) {
    const line = exact.get(key);
    if (line) { matched.set(key, line); used.add(line.id); }
    else added.push(candidate!);
  }
  const retired = byConnection(previous.filter(line => !used.has(line.id)), 'withoutCredentials');
  for (const [key, remaining] of byConnection(added, 'withoutCredentials')) {
    const old = retired.get(key);
    if (remaining.length === 1 && old?.length === 1) {
      matched.set(connection(remaining[0]!.proxy, 'exact'), old[0]!);
      used.add(old[0]!.id);
    }
  }
  // A provider may move a named line to a new host. Require its credentials and
  // all other settings to agree, and a unique identity in each complete catalog.
  const unique = [...current.values()].map(items => items[0]!);
  const oldEndpoints = byConnection(previous, 'withoutEndpoint');
  for (const [identity, entries] of byConnection(unique, 'withoutEndpoint')) {
    const old = oldEndpoints.get(identity);
    const candidate = entries[0]!;
    if (entries.length !== 1 || old?.length !== 1 || used.has(old[0]!.id) || !candidate.proxy.name?.trim()) continue;
    const key = connection(candidate.proxy, 'exact');
    if (!matched.has(key)) matched.set(key, old[0]!);
  }
  return matched;
}

export function identifyLines(candidates: Candidate[], previous: readonly StoredLine[]) {
  const matched = matchLines(candidates, previous);
  return candidates.map(candidate => ({ ...candidate, previous: matched.get(connection(candidate.proxy, 'exact')) }));
}

export function reconcileLines(urls: string[], proxies: ClashProxy[], previous: readonly StoredLine[]): StoredLine[] {
  const unique = byConnection(lineCandidates(urls, proxies), 'exact');
  return identifyLines([...unique.values()].map(entries => entries[0]!), previous).map(({ previous: old, ...candidate }) => ({
    ...candidate, id: old?.id ?? randomUUID(), health: 'untested', checkedAt: null, untestedReason: 'not-run',
  }));
}
