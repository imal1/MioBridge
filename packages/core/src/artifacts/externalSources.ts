import { randomUUID } from 'node:crypto';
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
interface StoredSource extends ExternalSource { url: string; revision: string; urls: string[] }
const storageKey = 'external-subscriptions/sources.json';
function summary({ url, revision, urls, ...source }: StoredSource): ExternalSource { return source; }
function emptyState(enabled: boolean) {
  return { status: enabled ? 'pending' as const : 'disabled' as const, lastAttemptAt: null, lastSuccessAt: null,
    nodeCount: 0, usedCache: false, error: null, skippedCount: 0, skipReasons: [], urls: [], revision: randomUUID() };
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
  private async read(): Promise<StoredSource[]> { return JSON.parse(await this.state.get(storageKey) ?? '[]'); }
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
  async publishIfActive(ids: string[], publish: () => Promise<void>) {
    await this.state.withLock('external-subscriptions/config', async () => {
      const active = new Set(await this.activeIds());
      if (ids.some(id => !active.has(id))) throw new Error('订阅来源已变更，请重新生成');
      await publish();
    });
  }
  async activeIds() { return (await this.read()).filter(s => s.enabled).map(s => `external:${s.revision}`); }

  async collect() {
    const configured = await this.read();
    for (const source of configured.filter(s => s.enabled)) {
      const lastAttemptAt = this.now().toISOString();
      let urls: string[] = [];
      let skipReasons: ExternalSource['skipReasons'] = [];
      let error: string | null = null;
      try {
        const parsed = parseExternalSubscription(await this.fetchContent(source.url));
        urls = parsed.urls;
        skipReasons = parsed.skipReasons;
        if (!urls.length) error = skipReasons.map(item => item.reason).join('、') || '订阅中没有代理节点';
      } catch (cause) { error = cause instanceof SubscriptionReadError ? cause.message : '读取上游订阅失败'; }
      await this.mutate(sources => {
        const current = sources.find(s => s.revision === source.revision);
        if (!current || (current.lastAttemptAt && current.lastAttemptAt > lastAttemptAt)) return;
        if (!error) { current.urls = urls; current.lastSuccessAt = lastAttemptAt; }
        Object.assign(current, { lastAttemptAt, error, skipReasons, skippedCount: skipReasons.reduce((n, item) => n + item.count, 0),
          nodeCount: current.urls.length, usedCache: Boolean(error && current.urls.length),
          status: !error ? 'success' : current.urls.length ? 'cached' : 'failed' });
      });
    }
    const current = await this.read();
    const sources: CollectedProxySource[] = [];
    const errors: string[] = [];
    for (const s of current.filter(item => item.enabled)) {
      const nodeId = `external:${s.revision}`;
      for (const url of s.urls) sources.push({ url, nodeId, location: '', kernel: 'external' });
      if (s.error) errors.push(`来源 ${s.name}：${s.error}${s.usedCache ? '，已使用缓存' : ''}`);
      if (s.skippedCount) errors.push(`来源 ${s.name} 已跳过 ${s.skippedCount} 项：${s.skipReasons.map(x => `${x.reason} (${x.count})`).join('、')}`);
    }
    return { sources, errors, externalSources: current.map(summary) };
  }
}
