import { randomUUID } from 'node:crypto';
import type { ClashProxy } from '../kernels/mihomoAdapter.js';
import type { StateStore } from '../state/stateStore.js';
import { fetchExternalSubscription, SubscriptionReadError, validateExternalUrl } from './externalFetch.js';
import { parseExternalSubscription } from './externalParser.js';
import type { CollectedProxySource } from './sources.js';

export interface ExternalSource {
  id: string; name: string; enabled: boolean; maskedUrl: string;
  status: 'pending' | 'disabled' | 'success' | 'cached' | 'failed';
  lastAttemptAt: string | null; lastSuccessAt: string | null;
  nodeCount: number; usedCache: boolean; error: string | null;
  skippedCount: number; skipReasons: { reason: string; count: number }[];
}
interface StoredSource extends ExternalSource { url: string; revision: string; legacyRevision?: string; acceptedUrls: string[]; acceptedClashProxies?: ClashProxy[] }
export interface ExternalRead { id: string; revision: string; attemptedAt: string; freshUrls?: string[]; freshClashProxies?: ClashProxy[] }
const storageKey = 'external-subscriptions/sources.json';
function summary({ url, revision, legacyRevision, acceptedUrls, acceptedClashProxies, ...source }: StoredSource): ExternalSource { return source; }
function emptyState(enabled: boolean) {
  return { status: enabled ? 'pending' as const : 'disabled' as const, lastAttemptAt: null, lastSuccessAt: null,
    nodeCount: 0, usedCache: false, error: null, skippedCount: 0, skipReasons: [], acceptedUrls: [], acceptedClashProxies: [], revision: randomUUID() };
}
function sourceConfig(input: Record<string, unknown>, previous?: StoredSource) {
  const { name = previous?.name, url = previous?.url, enabled = previous?.enabled ?? true } = input;
  if (typeof name !== 'string' || !name.trim() || name.length > 200) throw new Error('来源名称需要 1 到 200 个字符');
  if (typeof enabled !== 'boolean') throw new Error('启用状态必须是布尔值');
  if (typeof url !== 'string' || !url.trim() || url.length > 8192) throw new Error('请填写有效的 HTTP(S) 订阅地址');
  const parsed = validateExternalUrl(url);
  return { name: name.trim(), url: parsed.href, enabled, maskedUrl: `${parsed.origin}/…` };
}

export class ExternalSourceService {
  constructor(private readonly state: StateStore, private readonly fetchContent = fetchExternalSubscription, private readonly now = () => new Date()) {}
  private async read(): Promise<StoredSource[]> {
    const records: (StoredSource | (Omit<StoredSource, 'acceptedUrls'> & { urls: string[] }))[] = JSON.parse(await this.state.get(storageKey) ?? '[]');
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
      const sources = await this.read();
      const result = change(sources);
      await this.state.set(storageKey, JSON.stringify(sources));
      return result;
    });
  }
  async list() { return (await this.read()).map(summary); }
  create(input: Record<string, unknown>) {
    const config = sourceConfig(input);
    return this.mutate(sources => {
      const source = { id: randomUUID(), ...config, ...emptyState(config.enabled) };
      sources.push(source);
      return summary(source);
    });
  }
  update(id: string, input: Record<string, unknown>) {
    return this.mutate(sources => {
      const source = sources.find(item => item.id === id);
      if (!source) return null;
      const config = sourceConfig(input, source);
      if (config.enabled !== source.enabled || config.url !== source.url) Object.assign(source, emptyState(config.enabled));
      Object.assign(source, config);
      return summary(source);
    });
  }
  remove(id: string) {
    return this.mutate(sources => {
      const index = sources.findIndex(item => item.id === id);
      if (index < 0) return false;
      sources.splice(index, 1);
      return true;
    });
  }
  async publishIfActive(ids: string[], publish: () => Promise<void>, reads: ExternalRead[] = []) {
    await this.state.withLock('external-subscriptions/config', async () => {
      const configured = await this.read();
      const active = new Map(configured.filter(s => s.enabled).map(s => [`external:${s.revision}`, s]));
      if (ids.some(id => !active.has(id)) || reads.some(read => active.get(`external:${read.revision}`)?.id !== read.id)) {
        throw new Error('订阅来源已变更，请重新生成');
      }
      await publish();
      for (const read of reads) {
        if (!read.freshUrls) continue;
        const source = active.get(`external:${read.revision}`)!;
        source.acceptedUrls = read.freshUrls;
        source.acceptedClashProxies = read.freshClashProxies ?? [];
        source.lastSuccessAt = read.attemptedAt;
      }
      if (reads.some(read => read.freshUrls)) await this.state.set(storageKey, JSON.stringify(configured));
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
        const parsed = parseExternalSubscription(await this.fetchContent(source.url));
        urls = parsed.urls;
        clashProxies = parsed.clashProxies;
        skipReasons = parsed.skipReasons;
        if (!urls.length && !clashProxies.length) error = skipReasons.map(item => item.reason).join('、') || '订阅中没有代理节点';
      } catch (cause) { error = cause instanceof SubscriptionReadError ? cause.message : '读取上游订阅失败'; }
      await this.mutate(sources => {
        const current = sources.find(s => s.revision === source.revision);
        if (!current) return;
        const candidateUrls = error ? current.acceptedUrls : urls;
        const candidateProxies = error ? current.acceptedClashProxies ?? [] : clashProxies;
        const nodeCount = candidateUrls.length + candidateProxies.length;
        const attempt: ExternalSource = { ...summary(current), lastAttemptAt, error, skipReasons, skippedCount: skipReasons.reduce((n, item) => n + item.count, 0),
          nodeCount, usedCache: Boolean(error && nodeCount),
          status: !error ? 'success' : nodeCount ? 'cached' : 'failed' };
        if (!current.lastAttemptAt || current.lastAttemptAt <= lastAttemptAt) Object.assign(current, attempt);
        attempts.set(current.revision, { urls: candidateUrls, clashProxies: candidateProxies, source: attempt,
          read: { id: current.id, revision: current.revision, attemptedAt: lastAttemptAt, ...(!error ? { freshUrls: urls, freshClashProxies: clashProxies } : {}) } });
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
      for (const url of attempt.urls) sources.push({ ...owner, url });
      for (const clashProxy of attempt.clashProxies) sources.push({ ...owner, url: '', clashProxy });
      if (s.error) errors.push(`来源 ${s.name}：${s.error}${s.usedCache ? '，已使用缓存' : ''}`);
      if (s.skippedCount) errors.push(`来源 ${s.name} 已跳过 ${s.skippedCount} 项：${s.skipReasons.map(x => `${x.reason} (${x.count})`).join('、')}`);
      return s;
    });
    return { sources, errors, reads, externalSources };
  }
}
