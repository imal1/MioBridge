import { randomUUID } from 'node:crypto';
import { MihomoAdapter, type ClashProxy } from '../kernels/mihomoAdapter.js';
import type { StateStore } from '../state/stateStore.js';
import { fetchExternalSubscription, SubscriptionReadError, validateExternalUrl } from './externalFetch.js';
import { parseExternalSubscription } from './externalParser.js';
import { identifyLines, legacyConnectionKey, lineCandidates, reconcileLines, type ExternalLine, type ExternalLineProbe, type LineHealth, type StoredLine, type UntestedReason } from './externalLines.js';
import type { CollectedProxySource } from './sources.js';

export type ExternalRefreshProgress = { phase: 'fetching' | 'parsing' | 'saving' }
  | { phase: 'probing'; completed: number; total: number };

export interface ExternalSource {
  kind?: 'url' | 'paste'; catalogUpdatedAt?: string; catalogRefreshFailedAt?: string;
  refreshProgress?: ExternalRefreshProgress;
  id: string; name: string; enabled: boolean; maskedUrl: string;
  status: 'pending' | 'disabled' | 'success' | 'cached' | 'failed';
  lastAttemptAt: string | null; lastSuccessAt: string | null;
  nodeCount: number; usedCache: boolean; error: string | null;
  skippedCount: number; skipReasons: { reason: string; count: number }[];
}
interface StoredSource extends Omit<ExternalSource, 'refreshProgress'> {
  url: string; deleted?: true; content?: string; lines?: StoredLine[]; removedIds?: string[]; refreshToken?: string;
  legacyPublishedIds?: Record<string, string>; acceptedAt?: string | null; revision: string; legacyRevision?: string; acceptedUrls: string[]; acceptedClashProxies?: ClashProxy[] }
export interface ExternalRead { id: string; revision: string; attemptedAt: string; usedCache?: boolean; freshUrls?: string[]; freshClashProxies?: ClashProxy[] }
const storageKey = 'external-subscriptions/sources.json';
type PersistedSource = StoredSource | (Omit<StoredSource, 'acceptedUrls'> & { urls: string[] });
function summary(source: StoredSource): ExternalSource {
  return {
    id: source.id, name: source.name, kind: source.kind ?? 'url', enabled: source.enabled, maskedUrl: source.maskedUrl,
    status: source.status, lastAttemptAt: source.lastAttemptAt, lastSuccessAt: source.lastSuccessAt,
    nodeCount: source.nodeCount, usedCache: source.usedCache, error: source.error,
    skippedCount: source.skippedCount, skipReasons: source.skipReasons,
    ...(source.catalogUpdatedAt && { catalogUpdatedAt: source.catalogUpdatedAt }),
    ...(source.catalogRefreshFailedAt && { catalogRefreshFailedAt: source.catalogRefreshFailedAt }),
  };
}
function emptyState(enabled: boolean) {
  return { status: enabled ? 'pending' as const : 'disabled' as const, lastAttemptAt: null, lastSuccessAt: null,
    nodeCount: 0, usedCache: false, error: null, skippedCount: 0, skipReasons: [], acceptedUrls: [], acceptedClashProxies: [], revision: randomUUID() };
}
const maxCacheAge = 72 * 60 * 60 * 1000;

function acceptedFresh(source: StoredSource, now: Date) {
  const stamp = source.acceptedAt === undefined ? source.lastSuccessAt : source.acceptedAt;
  return stamp !== null && now.getTime() - Date.parse(stamp) <= maxCacheAge;
}

function pastedLinks(content: unknown) {
  if (typeof content !== 'string' || !content.trim() || Buffer.byteLength(content) > 1_000_000) throw new Error('请填写最多 1 MB 的节点链接');
  const lines = content.trim().split(/\r?\n/).map(line => line.trim()).filter(Boolean);
  if (!lines.every(line => /^[a-z][a-z0-9+.-]*:\/\//i.test(line))) throw new Error('每行填写一条节点链接');
  const parsed = parseExternalSubscription(lines.join('\n'));
  if (parsed.skipReasons.length || !parsed.urls.length) throw new Error('包含无效或不支持的节点链接');
  return parsed;
}
function sourceConfig(input: Record<string, unknown>, previous?: StoredSource) {
  const { name = previous?.name, url = previous?.url, enabled = previous?.enabled ?? true } = input;
  if (typeof name !== 'string' || !name.trim() || name.length > 200) throw new Error('来源名称需要 1 到 200 个字符');
  if (typeof enabled !== 'boolean') throw new Error('启用状态必须是布尔值');
  const kind = input.kind ?? previous?.kind ?? 'url';
  if (previous && kind !== (previous.kind ?? 'url')) throw new Error('已保存的来源不能更改类型');
  if (kind === 'paste') {
    if (input.url !== undefined) throw new Error('粘贴来源只接收节点链接');
    const content = input.content ?? previous?.content;
    if (typeof content !== 'string') throw new Error('请填写节点链接');
    if (content !== previous?.content) pastedLinks(content);
    return { name: name.trim(), enabled, kind: 'paste' as const, url: '', maskedUrl: '粘贴的节点链接', content };
  }
  if (kind !== 'url' || input.content !== undefined) throw new Error('来源类型或内容无效');
  if (typeof url !== 'string' || !url.trim() || url.length > 8192) throw new Error('请填写有效的 HTTP(S) 订阅地址');
  const parsed = validateExternalUrl(url);
  return { kind: 'url' as const, name: name.trim(), url: parsed.href, enabled, maskedUrl: `${parsed.origin}/…` };
}

export class ExternalSourceService {
  onLinesRemoved?: (ids: readonly string[]) => Promise<void>;
  // Only an active explicit refresh owns progress. The persisted token selects the winning request.
  private readonly progress = new Map<string, ExternalRefreshProgress>();

  constructor(private readonly state: StateStore, private readonly fetchContent = fetchExternalSubscription,
    private readonly now = () => new Date(), private readonly probe?: ExternalLineProbe) {}
  private async read(includeDeleted = false): Promise<StoredSource[]> {
    const configured: PersistedSource[] = JSON.parse(await this.state.get(storageKey) ?? '[]');
    const records = includeDeleted ? configured : configured.filter(record => !record.deleted);
    if (records.every(record => 'acceptedUrls' in record)) return records;
    // Earlier versions cached every preflight. Only published links prove acceptance.
    const published: CollectedProxySource[] = JSON.parse(await this.state.get('artifact-state/sources.json') ?? '[]');
    const lastUpdate = JSON.parse(await this.state.get('artifact-state/last-update.json') ?? 'null');
    return records.map(record => {
      if ('acceptedUrls' in record) return record;
      const { urls, ...config } = record;
      const acceptedUrls = published.filter(item => item.kernel === 'external' && item.nodeId === `external:${record.revision}`).map(item => item.url);
      return { ...config, acceptedUrls, legacyRevision: record.revision, lastSuccessAt: acceptedUrls.length ? lastUpdate?.timestamp ?? null : null };
    });
  }
  private mutate<T>(change: (sources: StoredSource[]) => T): Promise<T> {
    return this.state.withLock('external-subscriptions/config', async () => {
      const sources = await this.read(true);
      const result = change(sources);
      await this.state.set(storageKey, JSON.stringify(sources));
      return result;
    });
  }
  async list(): Promise<ExternalSource[]> {
    return (await this.read()).map(source => {
      const progress = source.refreshToken && this.progress.get(source.refreshToken);
      return { ...summary(source), ...(progress && { refreshProgress: { ...progress } }) };
    });
  }
  create(input: Record<string, unknown>) {
    const config = sourceConfig(input);
    return this.mutate(sources => {
      const source: StoredSource = { id: randomUUID(), ...config, ...emptyState(config.enabled) };
      if (config.kind === 'paste') {
        source.lines = reconcileLines(pastedLinks(config.content).urls, [], []);
        source.catalogUpdatedAt = this.now().toISOString();
        source.nodeCount = source.lines.length;
      }
      sources.push(source);
      return summary(source);
    });
  }
  async update(id: string, input: Record<string, unknown>) {
    const updated = await this.mutate(sources => {
      const source = sources.find(item => item.id === id && !item.deleted);
      if (!source) return null;
      const config = sourceConfig(input, source);
      const urlChanged = config.url !== source.url;
      const editedPaste = config.kind === 'paste' && config.content !== source.content;
      if (config.enabled !== source.enabled || urlChanged || editedPaste) {
        Object.assign(source, emptyState(config.enabled), { acceptedAt: null });
        delete source.refreshToken;
        if (urlChanged || editedPaste) {
          delete source.catalogRefreshFailedAt;
          const previous = source.lines ?? [];
          const next = editedPaste && config.kind === 'paste' ? reconcileLines(pastedLinks(config.content).urls, [], previous) : [];
          this.replaceLines(source, next);
          if (urlChanged) delete source.catalogUpdatedAt;
          else source.catalogUpdatedAt = this.now().toISOString();
          source.nodeCount = next.length;
        }
      }
      Object.assign(source, config);
      return summary(source);
    });
    if (updated) await this.notifyRemovals();
    return updated;
  }
  async remove(id: string) {
    const removed = await this.mutate(sources => {
      const index = sources.findIndex(item => item.id === id && !item.deleted);
      if (index < 0) return false;
      const source = sources[index]!;
      const removedIds = [...(source.removedIds ?? []), ...(source.lines ?? []).map(line => line.id)];
      if (removedIds.length) {
        // Keep only opaque references so interrupted template cleanup can be retried.
        sources[index] = { ...emptyState(false), id, deleted: true, name: '', url: '', maskedUrl: '', enabled: false, removedIds };
      } else sources.splice(index, 1);
      return true;
    });
    if (removed) await this.notifyRemovals();
    return removed;
  }
  private async notifyRemovals() {
    if (!this.onLinesRemoved) return;
    const ids = await this.confirmedRemovedLineIds();
    if (ids.length) await this.onLinesRemoved(ids);
  }
  async publishIfActive(ids: string[], publish: () => Promise<void>, reads: ExternalRead[] = [], publishedLineIds?: readonly string[], legacyCatalogDefaults = false) {
    await this.state.withLock('external-subscriptions/config', async () => {
      const configured = await this.read(true);
      const active = new Map(configured.filter(s => s.enabled).map(s => [`external:${s.revision}`, s]));
      if (ids.some(id => !active.has(id)) || reads.some(read => active.get(`external:${read.revision}`)?.id !== read.id)) {
        throw new Error('订阅来源已变更，请重新生成');
      }
      if (reads.some(read => read.usedCache && !acceptedFresh(active.get(`external:${read.revision}`)!, this.now()))) {
        throw new Error('已发布的来源缓存超过 72 小时，请重新生成');
      }
      await publish();
      const selected = publishedLineIds && new Set(publishedLineIds);
      for (const read of reads) {
        if (!read.freshUrls) continue;
        const source = active.get(`external:${read.revision}`)!;
        if (selected && (!legacyCatalogDefaults || source.catalogUpdatedAt)) {
          const published = identifyLines(lineCandidates(read.freshUrls, read.freshClashProxies ?? []), source.lines ?? [])
            .filter(line => line.previous && selected.has(line.previous.id));
          source.acceptedUrls = published.flatMap(line => line.url ? [line.url] : []);
          source.acceptedClashProxies = published.flatMap(line => line.url ? [] : [line.proxy]);
        } else {
          source.acceptedUrls = read.freshUrls;
          source.acceptedClashProxies = read.freshClashProxies ?? [];
        }
        source.acceptedAt = read.attemptedAt;
        if (!source.lastSuccessAt || source.lastSuccessAt < read.attemptedAt) source.lastSuccessAt = read.attemptedAt;
      }
      if (reads.some(read => read.freshUrls)) await this.state.set(storageKey, JSON.stringify(configured));
    });
  }
  private replaceLines(source: StoredSource, lines: StoredLine[]) {
    const retained = new Set(lines.map(line => line.id));
    source.removedIds = [...new Set([...(source.removedIds ?? []), ...(source.lines ?? []).map(line => line.id).filter(id => !retained.has(id))])];
    // Keep the published fallback's original age and membership. Replace credentials only for
    // those published IDs that survived this refresh, even across several offline generations.
    const accepted = lineCandidates(source.acceptedUrls, source.acceptedClashProxies ?? []);
    const publishedIds = new Set(identifyLines(accepted, source.lines ?? lines).map(line => line.previous?.id));
    const fallback = lines.filter(line => publishedIds.has(line.id));
    source.acceptedUrls = fallback.flatMap(line => line.url ? [line.url] : []);
    source.acceptedClashProxies = fallback.flatMap(line => line.url ? [] : [line.proxy]);
    source.lines = lines;
  }

  private summaryLines(source: StoredSource): ExternalLine[] {
    return (source.lines ?? []).map(({ id, proxy, checkedAt, health, untestedReason }) => ({
      id, name: proxy.name, protocol: proxy.type, checkedAt, health, sourceId: source.id, sourceName: source.name,
      ...(health === 'untested' && untestedReason && { untestedReason }),
    }));
  }

  async catalog() {
    return (await this.read()).filter(source => source.enabled).flatMap(source => this.summaryLines(source));
  }

  async sourceLines(id: string) {
    const source = (await this.read()).find(item => item.id === id);
    return source ? this.summaryLines(source) : null;
  }

  async confirmedRemovedLineIds() {
    return (await this.read(true)).flatMap(source => source.removedIds ?? []);
  }

  private rawLines(source: StoredSource): CollectedProxySource[] {
    return (source.lines ?? []).map(line => ({
      lineId: line.id, externalSourceId: source.id, nodeId: `external:${source.revision}`, kernel: 'external', location: '',
      ...(line.url ? { url: line.url } : { url: '', clashProxy: line.proxy }),
    }));
  }

  async catalogSources(): Promise<CollectedProxySource[]> {
    return (await this.read()).filter(source => source.enabled).flatMap(source => this.rawLines(source));
  }

  async catalogSnapshot() {
    const stored = await this.read(true);
    const active = stored.filter(source => source.enabled);
    return { sources: active.flatMap(source => this.rawLines(source)), rows: active.flatMap(source => this.summaryLines(source)),
      removedIds: stored.flatMap(source => source.removedIds ?? []),
      refreshedSourceIds: active.filter(source => source.catalogUpdatedAt).map(source => source.id) };
  }

  private async loadContent(source: StoredSource, onParse?: () => void) {
    const content = source.kind === 'paste' ? source.content! : await this.fetchContent(source.url);
    onParse?.();
    return parseExternalSubscription(content);
  }

  async refresh(id: string) {
    const token = randomUUID();
    const started = this.now().toISOString();
    const source = await this.mutate(sources => {
      const source = sources.find(item => item.id === id && !item.deleted);
      if (!source) return null;
      if (!source.enabled) throw new Error('请先启用此来源');
      source.refreshToken = token;
      return source;
    });
    if (!source) return null;
    try {
      return await this.refreshCatalog(source, token, started);
    } finally { this.progress.delete(token); }
  }

  private async refreshCatalog(source: StoredSource, token: string, started: string) {
    const { id } = source;
    this.progress.set(token, { phase: source.kind === 'paste' ? 'parsing' : 'fetching' });
    let lines: StoredLine[] | undefined;
    let error: string | null = null;
    let skipReasons: ExternalSource['skipReasons'] = [];
    try {
      const parsed = await this.loadContent(source, () => this.progress.set(token, { phase: 'parsing' }));
      skipReasons = parsed.skipReasons;
      if (skipReasons.length) {
        throw new SubscriptionReadError(`上游解析未完成：${skipReasons.map(item => item.reason).join('、')}`);
      }
      if (!parsed.empty && !parsed.urls.length && !parsed.clashProxies.length) {
        throw new SubscriptionReadError('订阅中没有代理节点');
      }
      lines = reconcileLines(parsed.urls, parsed.clashProxies, source.lines ?? []);
      if (this.probe && lines.length) {
        const probing = { phase: 'probing' as const, completed: 0, total: lines.length };
        this.progress.set(token, probing);
        const finished = new Map<string, UntestedReason | undefined>();
        const results = await this.probe(lines, (id, reason) => {
          finished.set(id, reason);
          probing.completed = finished.size;
        }).catch(() => new Map<string, LineHealth>());
        const checkedAt = this.now().toISOString();
        for (const line of lines) {
          line.health = results.get(line.id) ?? 'untested';
          line.checkedAt = line.health === 'untested' ? null : checkedAt;
          if (line.health === 'untested') line.untestedReason = finished.get(line.id) ?? 'probe-unavailable';
          else delete line.untestedReason;
        }
      }
    } catch (cause) {
      error = cause instanceof SubscriptionReadError ? cause.message : '读取上游订阅失败';
    }
    this.progress.set(token, { phase: 'saving' });
    const commit = (published: CollectedProxySource[] = []) => this.mutate(sources => {
      const current = sources.find(item => item.id === id && !item.deleted);
      if (!current || current.revision !== source.revision || current.refreshToken !== token) throw new Error('来源在刷新期间已变更，请重新刷新');
      delete current.refreshToken;
      const attempt = { lastAttemptAt: started, error, skipReasons,
        skippedCount: skipReasons.reduce((count, reason) => count + reason.count, 0), usedCache: false,
        status: error ? 'failed' as const : 'success' as const, nodeCount: lines?.length ?? current.nodeCount };
      if (error) current.catalogRefreshFailedAt = started;
      if (lines) {
        // Invalidate preflight snapshots that still carry the previous credentials or deleted lines.
        if (current.lines === undefined) this.adoptLegacyPublication(current, published, lines);
        current.revision = randomUUID();
        if (current.acceptedAt === undefined) current.acceptedAt = current.lastSuccessAt;
        current.catalogUpdatedAt = started;
        delete current.catalogRefreshFailedAt;
        if (!current.lastSuccessAt || current.lastSuccessAt < started) current.lastSuccessAt = started;
        this.replaceLines(current, lines);
      }
      // A collection that started later still owns its cache decision and attempt summary.
      if (!current.lastAttemptAt || current.lastAttemptAt <= started) Object.assign(current, attempt);
      return { source: { ...summary(current), ...attempt }, lines: this.summaryLines(current) };
    });
    // The first catalog adopts the last actual publication. Use generation's lock order
    // so the artifact and its source metadata cannot be between commits while read.
    const result = lines && source.lines === undefined ? await this.state.withLock('subscription-publication', async () => {
      const published = JSON.parse(await this.state.get('artifact-state/sources.json') ?? '[]') as CollectedProxySource[];
      return commit(published);
    }) : await commit();
    await this.notifyRemovals();
    return result;
  }

  private adoptLegacyPublication(source: StoredSource, published: CollectedProxySource[], lines: StoredLine[]) {
    source.legacyRevision ??= source.revision;
    const prior = published.filter(item => item.kernel === 'external' && !item.lineId && (item.externalSourceId
      ? item.externalSourceId === source.id : item.nodeId === `external:${source.legacyRevision}`));
    const candidates = prior.flatMap(item => {
      const proxy = item.clashProxy ?? MihomoAdapter.parseProxyUri(item.url);
      return proxy ? [{ proxy }] : [];
    });
    if (!candidates.length) return;
    const ids: Record<string, string> = {};
    const removed = new Set(source.removedIds);
    for (const line of identifyLines(candidates, lines)) {
      const key = legacyConnectionKey(line.proxy);
      const id = line.previous?.id ?? ids[key] ?? randomUUID();
      ids[key] = id;
      if (!line.previous) removed.add(id);
    }
    source.legacyPublishedIds = ids;
    source.removedIds = [...removed];
  }

  async restorePublishedIds(previous: CollectedProxySource[]): Promise<CollectedProxySource[]> {
    if (!previous.some(item => item.kernel === 'external' && !item.lineId)) return previous;
    const owners = (await this.read()).filter(source => source.legacyPublishedIds);
    if (!owners.length) return previous;
    const byId = new Map(owners.map(source => [source.id, source]));
    const byRevision = new Map(owners.map(source => [`external:${source.legacyRevision}`, source]));
    return previous.map(item => {
      if (item.kernel !== 'external' || item.lineId) return item;
      const owner = item.externalSourceId ? byId.get(item.externalSourceId) : byRevision.get(item.nodeId);
      const proxy = owner && (item.clashProxy ?? MihomoAdapter.parseProxyUri(item.url));
      const lineId = proxy && owner?.legacyPublishedIds?.[legacyConnectionKey(proxy)];
      return lineId ? { ...item, lineId } : item;
    });
  }

  async activeVersions() {
    return (await this.read()).filter(s => s.enabled).map(({ id, revision, legacyRevision }) => ({ id, revision, legacyRevision }));
  }
  async activeIds() { return (await this.activeVersions()).map(s => `external:${s.revision}`); }

  async collect() {
    const configured = await this.read();
    const attempts = new Map<string, { read: ExternalRead; source: ExternalSource; urls: string[]; clashProxies: ClashProxy[] }>();
    for (const source of configured.filter(s => s.enabled)) {
      const lastAttemptAt = this.now().toISOString();
      let urls: string[] = [];
      let clashProxies: ClashProxy[] = [];
      let skipReasons: ExternalSource['skipReasons'] = [];
      let error: string | null = null;
      try {
        const parsed = await this.loadContent(source);
        urls = parsed.urls;
        clashProxies = parsed.clashProxies;
        skipReasons = parsed.skipReasons;
        const confirmedEmpty = parsed.empty && source.catalogUpdatedAt && source.lines?.length === 0;
        if (!urls.length && !clashProxies.length && !confirmedEmpty) error = skipReasons.map(item => item.reason).join('、') || '订阅中没有代理节点';
      } catch (cause) { error = cause instanceof SubscriptionReadError ? cause.message : '读取上游订阅失败'; }
      await this.mutate(sources => {
        const current = sources.find(s => s.revision === source.revision);
        if (!current) return;
        const hasCache = acceptedFresh(current, this.now());
        const candidateUrls = error ? (hasCache ? current.acceptedUrls : []) : urls;
        const candidateProxies = error ? (hasCache ? current.acceptedClashProxies ?? [] : []) : clashProxies;
        const nodeCount = candidateUrls.length + candidateProxies.length;
        const attempt: ExternalSource = { ...summary(current), lastAttemptAt, error, skipReasons, skippedCount: skipReasons.reduce((n, item) => n + item.count, 0),
          nodeCount, usedCache: Boolean(error && nodeCount),
          status: !error ? 'success' : nodeCount ? 'cached' : 'failed' };
        if (!current.lastAttemptAt || current.lastAttemptAt <= lastAttemptAt) Object.assign(current, attempt);
        attempts.set(current.revision, { urls: candidateUrls, clashProxies: candidateProxies, source: attempt,
          read: { id: current.id, revision: current.revision, attemptedAt: lastAttemptAt, ...(attempt.usedCache && { usedCache: true }), ...(!error ? { freshUrls: urls, freshClashProxies: clashProxies } : {}) } });
      });
    }
    const current = await this.read();
    const revisions = new Map(configured.filter(source => source.enabled).map(source => [source.id, source.revision]));
    if (current.some(source => source.enabled && revisions.get(source.id) !== source.revision)) throw new Error('订阅来源已变更，请重新生成');
    const sources: CollectedProxySource[] = [];
    const errors: string[] = [];
    const reads: ExternalRead[] = [];
    const externalSources = current.map(item => {
      const attempt = attempts.get(item.revision);
      if (!attempt) return summary(item);
      const s = attempt.source;
      reads.push(attempt.read);
      const owner = { nodeId: `external:${item.revision}`, externalSourceId: s.id, location: '', kernel: 'external' } as const;
      for (const line of identifyLines(lineCandidates(attempt.urls, attempt.clashProxies), item.lines ?? [])) {
        const id = line.previous?.id;
        sources.push({ ...owner, ...(id && { lineId: id }), ...(line.url ? { url: line.url } : { url: '', clashProxy: line.proxy }) });
      }
      if (s.error) errors.push(`来源 ${s.name}：${s.error}${s.usedCache ? '，已使用缓存' : ''}`);
      if (s.skippedCount) errors.push(`来源 ${s.name} 已跳过 ${s.skippedCount} 项：${s.skipReasons.map(x => `${x.reason} (${x.count})`).join('、')}`);
      return s;
    });
    return { sources, errors, reads, externalSources };
  }
}
