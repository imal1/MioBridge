import type { TemplateEditor } from '../config/templateEditor.js';
import { randomUUID } from 'node:crypto';
import { copyFile, mkdir, readFile, rename, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import type { CoreLogger } from '../index.js';
import type { StateStore } from '../state/stateStore.js';
import type { Config } from '../types/config.js';
import { applyNodeProxy } from '../nodes/nodeProxy.js';
import type { NodeProxyConfig } from '../nodes/types.js';
import type { ExternalRead, ExternalSource, ExternalSourceService } from './externalSources.js';
import { MihomoAdapter, type ClashProxy } from '../kernels/mihomoAdapter.js';
import { buildClashSubscriptionResult, mergeSubscriptionSources, sourceIdentity, type CollectedProxySource } from './sources.js';

export interface SourceCollection {
  readonly sources: CollectedProxySource[];
  readonly errors: string[];
  /** Before deduplication so deleting the first owner can reveal another active copy. */
  readonly candidates?: CollectedProxySource[];
  readonly externalReads?: ExternalRead[];
  readonly externalSources?: ExternalSource[];
}
export interface SubscriptionPreflight {
  readonly snapshot?: SourceCollection;
  readonly externalSources?: ExternalSource[];
  readonly sourcesSucceeded?: number;
  readonly ready: boolean;
  readonly sourcesTotal: number;
  readonly nodesEstimated: number;
  readonly warnings: readonly string[];
  readonly blockingErrors: readonly string[];
}
export interface LocalSourceCollector { isAvailable(): Promise<boolean>; extractNodeUrls(): Promise<string[]> }
export interface RemoteSourceCollector {
  collectRemoteNodeSources(): Promise<SourceCollection>;
  readCachedRemoteNodeSources?(): Promise<CollectedProxySource[]>;
}
interface ClashRenderer {
  convertToClashByContent(content: string): Promise<string>;
  convertToClashByProxies?(proxies: ClashProxy[]): Promise<string>;
}
export interface ClashConverter extends ClashRenderer {
  checkHealth(): Promise<boolean>;
  prepareTemplate?(source?: string): Promise<ClashRenderer & { reservedNames: readonly string[] }>;
}
export interface UpdateResult {
  externalSources?: ExternalSource[];
  diff?: { added: string[]; removed: string[] };
  success: boolean; message: string; timestamp: string; nodesCount: number;
  clashGenerated: boolean; backupCreated: string; durationMs?: number; warnings?: string[]; errors?: string[];
}
export interface ArtifactServiceOptions {
  readonly config: Pick<Config, 'staticDir' | 'logDir' | 'backupDir' | 'clashFilename'>;
  readonly local: LocalSourceCollector;
  readonly remote: RemoteSourceCollector;
  readonly external?: ExternalSourceService;
  readonly templateEditor?: TemplateEditor;
  /** 本机节点档案的订阅出口设置；本机内核来源不经过 Agent，需要单独查询。 */
  readonly localNodeProxy?: () => Promise<NodeProxyConfig | undefined>;
  readonly clash: ClashConverter;
  readonly logger: CoreLogger;
  readonly state?: StateStore;
  readonly now?: () => Date;
  readonly policy?: () => { nodeDropPercent: number };
  readonly activeNodeIds?: () => Promise<string[]>;
}

const protocols = ['vless://', 'vmess://', 'ss://', 'ssr://', 'trojan://', 'hysteria2://', 'hy2://', 'tuic://', 'wireguard://'] as const;

function proxyHost(value: string): string | undefined {
  try {
    if (value.startsWith('vmess://')) {
      const decoded = JSON.parse(Buffer.from(value.slice(8), 'base64').toString('utf8')) as Record<string, unknown>;
      return typeof decoded.add === 'string' ? decoded.add : undefined;
    }
    return new URL(value).hostname;
  } catch { return undefined; }
}

function isNonRoutableProxySource(value: string): boolean {
  const host = proxyHost(value)?.toLowerCase().replace(/^\[|\]$/g, '');
  if (!host) return false;
  return host === 'localhost'
    || host.endsWith('.localhost')
    || host === '0.0.0.0'
    || host === '::'
    || host === '::1'
    || /^127(?:\.|$)/.test(host)
    || /^::ffff:127(?:\.|$)/.test(host);
}

export class PublicationBlockedError extends Error {
  constructor(readonly diff: { added: string[]; removed: string[] }, readonly previous: number, readonly current: number) {
    super(`代理节点从 ${previous} 降至 ${current}，发布已阻止；请检查差异后手动确认`);
    this.name = 'PublicationBlockedError';
  }
}
export interface PublicationOptions {
  snapshot?: SourceCollection;
  force?: boolean;
  onProgress?: (step: 'collect' | 'convert' | 'validate' | 'publish' | 'backup') => Promise<void>;
}

function canPublishEmpty(plan: Awaited<ReturnType<TemplateEditor['publication']>> | undefined,
  reads: readonly ExternalRead[], errors: readonly string[]) {
  return !!plan && (plan.knownCandidates > 0 || reads.some(read => read.freshUrls !== undefined) ||
    (errors.length === 0 && plan.removedIds.size > 0));
}

export class ArtifactService {
  private readonly now: () => Date;
  constructor(private readonly options: ArtifactServiceOptions) { this.now = options.now ?? (() => new Date()); }

  async ensureDirectories(): Promise<void> {
    await Promise.all([this.options.config.staticDir, this.options.config.logDir, this.options.config.backupDir]
      .map(directory => mkdir(directory, { recursive: true })));
  }

  private async collectManaged(warnings: string[]): Promise<CollectedProxySource[]> {
    const collected: CollectedProxySource[] = [];
    await this.collectLocal(collected, warnings);
    await this.collectRemote(collected, warnings);
    return collected;
  }

  async templateSources(): Promise<CollectedProxySource[]> {
    const warnings: string[] = [];
    const local: CollectedProxySource[] = [];
    await this.collectLocal(local, warnings);
    const remote = await this.options.remote.readCachedRemoteNodeSources?.() ?? [];
    return this.extract([...local, ...remote], warnings);
  }

  async preflight(): Promise<SubscriptionPreflight> {
    const warnings: string[] = [];
    const collected = await this.collectManaged(warnings);
    const external = await this.options.external?.collect();
    const candidates = this.extract(collected, warnings).concat(external?.sources ?? []);
    for (const warning of external?.errors ?? []) warnings.push(warning);
    const { sources, blockingErrors: mergeErrors } = mergeSubscriptionSources(candidates, warnings);
    const externalSources = external?.externalSources ?? [];
    const enabled = externalSources.filter(source => source.enabled);
    const plan = await this.options.templateEditor?.publication(candidates);
    const blockingErrors = plan ? [] : mergeErrors;
    const count = plan?.sources.length ?? sources.length;
    const intentionalEmpty = canPublishEmpty(plan, external?.reads ?? [], warnings);
    if (!count && !intentionalEmpty) blockingErrors.push('零个可读代理来源');
    return {
      snapshot: { sources, errors: warnings, ...(this.options.templateEditor || enabled.length ? { candidates } : {}), ...(external && enabled.length ? { externalReads: external.reads } : {}), externalSources },
      externalSources,
      sourcesSucceeded: collected.length + enabled.filter(source => source.status === 'success').length,
      ready: blockingErrors.length === 0,
      sourcesTotal: collected.length + enabled.length,
      nodesEstimated: count,
      warnings: plan?.selectionWarning ? [...warnings, plan.selectionWarning] : warnings,
      blockingErrors,
    };
  }

  async updateSubscription(input: PublicationOptions = {}): Promise<UpdateResult> {
    const run = () => this.generate(input);
    return this.options.state ? this.options.state.withLock('subscription-publication', run) : run();
  }

  private async generate(input: PublicationOptions): Promise<UpdateResult> {
    const startedAt = Date.now();
    this.options.logger.info('开始生成订阅');
    await input.onProgress?.('collect');
    const snapshot = input.snapshot ?? (await this.preflight()).snapshot!;
    const warnings = [...new Set(snapshot.errors)];
    const versions = await this.options.external?.activeVersions() ?? [];
    const activeOwners = new Set(versions.map(source => source.id));
    const activeExternal = new Set(versions.map(source => `external:${source.revision}`));
    const legacyOwners = new Set(versions.map(source => `external:${source.legacyRevision ?? source.revision}`));
    const reads = snapshot.externalReads?.filter(read => activeOwners.has(read.id)) ?? [];
    if (reads.some(read => !activeExternal.has(`external:${read.revision}`))) throw new Error('订阅来源已变更，请重新生成');
    const isActiveExternal = (source: CollectedProxySource) => source.kernel !== 'external' || activeExternal.has(source.nodeId);
    const candidates = snapshot.candidates ?? snapshot.sources;
    const activeCandidates = candidates.filter(isActiveExternal);
    const mixed = activeCandidates.some(source => source.kernel === 'external');
    const plan = await this.options.templateEditor?.publication(activeCandidates);
    const template = mixed || plan ? await this.options.clash.prepareTemplate?.(plan?.document).catch(() => {
      throw new Error('外部订阅更新时 Clash 配置转换或校验失败，已保留现有产物');
    }) : undefined;
    const { sources, blockingErrors } = plan ? { sources: plan.sources, blockingErrors: [] } : candidates.some(source => source.kernel === 'external')
      ? mergeSubscriptionSources(activeCandidates, warnings, template?.reservedNames) : { sources: snapshot.sources, blockingErrors: [] };
    if (blockingErrors.length) throw new Error(blockingErrors.join('；'));
    const previousRaw = await this.options.state?.get('artifact-state/sources.json');
    let previousSources: CollectedProxySource[];
    if (previousRaw) {
      previousSources = JSON.parse(previousRaw) as CollectedProxySource[];
      if (this.options.external) previousSources = await this.options.external.restorePublishedIds(previousSources);
    } else {
      // Upgrades must protect artifacts published before source metadata existed.
      const legacy = await readFile(join(this.options.config.staticDir, 'raw.txt'), 'utf8').catch(error => {
        if ((error as NodeJS.ErrnoException).code === 'ENOENT') return '';
        throw error;
      });
      previousSources = legacy.split(/\r?\n/).filter(url => protocols.some(prefix => url.startsWith(prefix)))
        .map(url => ({ url, kernel: 'sing-box', nodeId: '__legacy__', location: '' }));
    }
    const active = await this.options.activeNodeIds?.();
    const removedIds = plan?.removedIds ?? new Set(await this.options.external?.confirmedRemovedLineIds());
    const previous = previousSources.filter(source => !source.lineId || !removedIds.has(source.lineId)).filter(source => source.kernel === 'external'
      ? (source.externalSourceId ? activeOwners.has(source.externalSourceId) : legacyOwners.has(source.nodeId))
      : !active || source.nodeId === '__legacy__' || active.includes(source.nodeId));
    const names = (items: CollectedProxySource[], finalNames: boolean) => {
      if (finalNames) return items.map(source => source.clashProxy?.name ?? MihomoAdapter.parseProxyUri(source.url)?.name ?? '代理节点');
      return buildClashSubscriptionResult(items).content.split('\n').filter(Boolean).map(url => {
        try {
          if (url.startsWith('vmess://')) return String(JSON.parse(Buffer.from(url.slice(8), 'base64').toString()).ps ?? 'vmess');
          return decodeURIComponent(url.split('#')[1] ?? '代理节点');
        } catch { return '代理节点'; }
      });
    };
    const identity = (source: CollectedProxySource) => source.lineId ?? sourceIdentity(source);
    const currentIdentities = new Set(sources.map(identity));
    const previousIdentities = new Set(previous.map(identity));
    const previouslyMixed = previousSources.some(source => source.kernel === 'external');
    const diff = {
      added: names(sources.filter(source => !previousIdentities.has(identity(source))), mixed),
      removed: names(previous.filter(source => !currentIdentities.has(identity(source))), previouslyMixed),
    };
    if (sources.length === 0 && !canPublishEmpty(plan, reads, warnings)) throw new Error(`没有找到有效的代理URL。来源错误: ${warnings.join('; ') || '无可用节点源'}`);

    if (plan?.selectionWarning) warnings.push(plan.selectionWarning);
    const dropPercent = this.options.policy?.().nodeDropPercent ?? 30;
    if (sources.length < previous.length * (1 - dropPercent / 100)) {
      warnings.push(`代理节点从 ${previous.length} 降至 ${sources.length}，超过 ${dropPercent}% 突降阈值`);
    }

    await this.ensureDirectories();
    await input.onProgress?.('convert');
    let clashContent: string;
    try {
      if (!await this.options.clash.checkHealth()) warnings.push('mihomo 不可用：已生成 Clash 配置但跳过校验');
      const renderer = template ?? this.options.clash;
      if (plan || sources.some(source => source.clashProxy)) {
        if (!renderer.convertToClashByProxies) throw new Error('当前转换器不支持 Clash 节点');
        const proxies = sources.map(source => {
          const proxy = source.clashProxy ?? MihomoAdapter.parseProxyUri(source.url);
          if (!proxy) throw new Error('无法转换代理节点');
          return proxy;
        });
        clashContent = await renderer.convertToClashByProxies(proxies);
      } else {
        const clashInput = mixed ? { content: sources.map(source => source.url).join('\n'), errors: [] } : buildClashSubscriptionResult(sources);
        warnings.push(...clashInput.errors);
        if (!clashInput.content) throw new Error('没有可用于生成 Clash 配置的代理来源');
        clashContent = await renderer.convertToClashByContent(clashInput.content);
      }
      if (!clashContent.includes('proxies:')) throw new Error('Clash 转换结果不包含有效的代理配置');
    } catch (error) {
      if (mixed || previouslyMixed) throw new Error('外部订阅更新时 Clash 配置转换或校验失败，已保留现有产物');
      throw error;
    }

    await input.onProgress?.('validate');
    await input.onProgress?.('publish');
    const clashFile = join(this.options.config.staticDir, this.options.config.clashFilename);
    const publish = async () => {
      const temporary = `${clashFile}.${randomUUID()}.tmp`;
      try {
        await writeFile(temporary, clashContent, { encoding: 'utf8', mode: 0o600 });
        await rename(temporary, clashFile);
      } finally { await rm(temporary, { force: true }); }
    };

    if ((mixed || reads.length) && this.options.external) {
      await this.options.external.publishIfActive(activeCandidates.filter(source => source.kernel === 'external').map(source => source.nodeId), publish, reads,
        plan ? sources.flatMap(source => source.lineId ?? []) : undefined, plan?.legacyCatalogDefaults);
    } else await publish();

    await this.options.state?.set('artifact-state/sources.json', JSON.stringify(sources));
    await input.onProgress?.('backup');
    const timestamp = this.now().toISOString();
    const backupStamp = timestamp.replace(/[:.]/g, '-').slice(0, 19);
    const backupFile = join(this.options.config.backupDir, `clash_${backupStamp}.yaml`);
    await copyFile(clashFile, backupFile);
    const result: UpdateResult = {
      diff,
      ...(snapshot.externalSources ? { externalSources: snapshot.externalSources.map(source => {
        const accepted = reads.find(read => read.id === source.id && read.freshUrls);
        return accepted ? { ...source, lastSuccessAt: accepted.attemptedAt } : source;
      }) } : {}),
      success: true,
      message: `订阅更新成功，共 ${sources.length} 个节点`,
      timestamp,
      nodesCount: sources.length,
      clashGenerated: true,
      backupCreated: backupFile,
      durationMs: Date.now() - startedAt,
      ...(warnings.length ? { warnings } : {}),
    };
    if (this.options.state) {
      await this.options.state.set('artifact-state/last-update.json', JSON.stringify({
        status: 'success', timestamp, durationMs: result.durationMs, nodesCount: result.nodesCount,
      })).catch(error => this.options.logger.warn('保存订阅生成状态失败', { error }));
    }
    this.options.logger.info('订阅生成完成', { nodesCount: result.nodesCount, durationMs: result.durationMs });
    for (const warning of warnings) this.options.logger.warn(warning);
    return result;
  }

  async getFileContent(filename: string): Promise<Buffer> {
    if (filename !== this.options.config.clashFilename || /[/\\]/.test(filename)) throw new Error('未知订阅产物');
    return readFile(join(this.options.config.staticDir, filename));
  }

  private async collectLocal(target: CollectedProxySource[], errors: string[]): Promise<void> {
    try {
      if (!await this.options.local.isAvailable()) return;
      const urls = await this.options.local.extractNodeUrls();
      const proxy = await this.options.localNodeProxy?.().catch(() => undefined);
      target.push(...urls.map(url => ({ url, kernel: 'sing-box' as const, nodeId: 'local', location: '本机', ...(proxy ? { proxy } : {}) })));
    } catch (error) { errors.push(`本机来源收集失败: ${error instanceof Error ? error.message : String(error)}`); }
  }

  private async collectRemote(target: CollectedProxySource[], errors: string[]): Promise<void> {
    try {
      const result = await this.options.remote.collectRemoteNodeSources();
      target.push(...result.sources); errors.push(...result.errors.map(error => `节点: ${error}`));
    } catch (error) { errors.push(`节点来源收集失败: ${error instanceof Error ? error.message : String(error)}`); }
  }

  private extract(sources: readonly CollectedProxySource[], warnings: string[]): CollectedProxySource[] {
    const result: CollectedProxySource[] = [];
    for (const source of sources) for (const line of source.url.replace(/\u001b\[[0-9;]*m/g, '').split('\n')) {
      const reported = line.trim(); const protocol = protocols.find(prefix => reported.startsWith(prefix));
      if (protocol && (protocol === 'vmess://' || (reported.includes('@') && reported.includes(':'))) && reported.length > 20) {
        // 先应用节点的显式出口设置，再判断可路由性：内核只上报回环/IP 地址时，
        // 用户配置的连接域名正是让该来源可发布的依据。
        const value = applyNodeProxy(reported, source.proxy);
        if (isNonRoutableProxySource(value)) {
          warnings.push(`节点 ${source.nodeId} 内核 ${source.kernel} 返回了不可路由的回环或监听地址，已跳过`);
          continue;
        }
        result.push({ ...source, url: value });
      }
    }
    return result;
  }
}
