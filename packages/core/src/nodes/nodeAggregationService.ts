import type { CoreLogger } from '../index.js';
import { dedupeProxySources, type CollectedProxySource } from '../artifacts/sources.js';
import { KERNEL_TYPES } from '../kernels/types.js';
import { AgentClient } from './agentClient.js';
import { NodeRepository } from './nodeRepository.js';
import type { StateStore } from '../state/stateStore.js';
import type { ClusterStatus, KernelRuntimeStatus, NodeConfig, NodeStatus } from './types.js';
import { NODE_HEALTH_THRESHOLDS } from './types.js';

export interface RemoteSourceCollection { sources: CollectedProxySource[]; errors: string[]; cached?: boolean; collectedAt?: string; kernels?: KernelRuntimeStatus[] }

const LAST_ERROR_PREFIX = 'node-last-error/';

export class NodeAggregationService {
  private readonly logger: CoreLogger | undefined;
  private readonly sourcesCache = new Map<string, { at: number; value: RemoteSourceCollection }>();
  private readonly sourcesInFlight = new Map<string, Promise<RemoteSourceCollection>>();
  private readonly notify: ((event: 'node.offline' | 'node.recovered' | 'agent.outdated', message: string) => void) | undefined;
  private readonly expectedVersion: string | undefined;
  private readonly outdated = new Set<string>();
  private readonly cacheMaxHours: () => number;
  private readonly cache = new Map<string, NodeStatus>();
  /** 已经从持久化存储回填过 lastError 的节点，避免每次轮询都读一次。 */
  private readonly hydrated = new Set<string>();
  /** 集群状态是一次对全部节点的实时扇出，多个端点（status/health/metrics/components…）
   *  会同时轮询它。缓存 + in-flight 去重 + stale-while-revalidate 让状态端点
   *  永不阻塞在实时扇出上：有旧快照即刻返回、过期后台刷新，只有冷启动才真跑，
   *  且冷启动的每节点探测超时很短，绝不把 HTTP 请求拖到前端超时。 */
  private readonly statusTtlMs: number;
  /** 状态扇出的每节点探测超时。刻意远短于 AgentClient 默认的 10s（部署/日志用），
   *  这样即便某节点不可达，冷启动也能快速兜底返回而非拖满整条请求。 */
  private readonly statusProbeTimeoutMs: number;
  private readonly now: () => number;
  private statusCache: { at: number; value: ClusterStatus } | undefined;
  private statusInFlight: Promise<ClusterStatus> | undefined;
  constructor(
    private readonly repository: NodeRepository,
    private readonly agent: AgentClient,
    /** 可选：提供后「最近错误」可以跨进程重启保留。 */
    private readonly state?: StateStore,
    options: { logger?: CoreLogger; statusTtlMs?: number; statusProbeTimeoutMs?: number; now?: () => number; staleSourceMaxHours?: () => number; expectedVersion?: string; notify?: (event: 'node.offline' | 'node.recovered' | 'agent.outdated', message: string) => void } = {},
  ) {
    this.logger = options.logger;
    this.statusTtlMs = options.statusTtlMs ?? 15_000;
    this.statusProbeTimeoutMs = options.statusProbeTimeoutMs ?? 5_000;
    this.now = options.now ?? Date.now;
    this.notify = options.notify; this.expectedVersion = options.expectedVersion;
    this.cacheMaxHours = options.staleSourceMaxHours ?? (() => 72);
  }
  getNodeCache(): ReadonlyMap<string, NodeStatus> { return this.cache; }

  private async loadLastError(nodeId: string): Promise<Pick<NodeStatus, 'lastError' | 'lastErrorAt'>> {
    const cached = this.cache.get(nodeId);
    if (cached?.lastError !== undefined) return { lastError: cached.lastError, ...(cached.lastErrorAt ? { lastErrorAt: cached.lastErrorAt } : {}) };
    if (!this.state || this.hydrated.has(nodeId)) return {};
    this.hydrated.add(nodeId);
    try {
      const value = await this.state.get(`${LAST_ERROR_PREFIX}${nodeId}`);
      if (!value) return {};
      try {
        const record = JSON.parse(value) as Record<string, unknown>;
        if (record && typeof record.lastError === 'string') return { lastError: record.lastError, ...(typeof record.lastErrorAt === 'string' ? { lastErrorAt: record.lastErrorAt } : {}) };
      } catch { /* Older versions persisted only the error message. */ }
      return { lastError: value };
    } catch { return {}; }
  }

  private async persistLastError(nodeId: string, message: string, at: string): Promise<void> {
    this.hydrated.add(nodeId);
    if (!this.state) return;
    try { await this.state.set(`${LAST_ERROR_PREFIX}${nodeId}`, JSON.stringify({ lastError: message, lastErrorAt: at })); }
    catch { /* 「最近错误」是诊断信息，写不进去也不能影响状态聚合本身。 */ }
  }

  async collectRemoteNodeSources(): Promise<RemoteSourceCollection> {
    const nodes = await this.repository.list();
    const results = await Promise.all(nodes.map(node => this.collectSources(node, undefined, true)));
    return { sources: results.flatMap(r => r.sources), errors: results.flatMap(r => r.errors) };
  }

  async readCachedRemoteNodeSources(): Promise<CollectedProxySource[]> {
    const nodes = await this.repository.list();
    const sources = await Promise.all(nodes.map(async node => {
      const cached = await this.storedSources(node) ?? this.sourcesCache.get(node.id)?.value;
      const at = Date.parse(cached?.collectedAt ?? '');
      if (!cached || !Number.isFinite(at) || this.now() - at > this.cacheMaxHours() * 3600_000) return [];
      return this.bindSources(node, cached).sources;
    }));
    return sources.flat();
  }

  async getClusterStatus(options: { forceRefresh?: boolean } = {}): Promise<ClusterStatus> {
    const cached = this.statusCache;
    if (!options.forceRefresh && cached) {
      // stale-while-revalidate：立刻回上次快照，过期就丢一个后台刷新。
      // 请求线程绝不等待实时扇出，故任何慢节点都无法把响应拖到前端超时。
      if (this.now() - cached.at >= this.statusTtlMs) this.refreshInBackground();
      return cached.value;
    }
    // 冷启动（尚无任何快照）或强制刷新：这次必须真跑，但每节点探测超时很短。
    return this.runClusterStatus();
  }

  /** 过期后台刷新：不阻塞任何调用方，错误吞掉（下次探测会再试），避免 unhandled rejection。 */
  private refreshInBackground(): void {
    if (this.statusInFlight) return;
    this.runClusterStatus().catch(() => undefined);
  }

  /** 真正跑一次扇出。并发调用复用同一个 in-flight，成功后写入缓存。 */
  private runClusterStatus(): Promise<ClusterStatus> {
    if (this.statusInFlight) return this.statusInFlight;
    const run = this.computeClusterStatus()
      .then(value => { this.statusCache = { at: this.now(), value }; return value; })
      .finally(() => { if (this.statusInFlight === run) this.statusInFlight = undefined; });
    this.statusInFlight = run;
    return run;
  }

  private async computeClusterStatus(): Promise<ClusterStatus> {
    const nodes = await this.repository.list({ enabledOnly: false });
    const observations = await Promise.all(nodes.map(async node => {
      const [status, collection] = await Promise.all([
        this.status(node, this.statusProbeTimeoutMs),
        node.enabled ? this.collectSources(node, this.statusProbeTimeoutMs) : Promise.resolve({ sources: [], errors: [] } as RemoteSourceCollection),
      ]);
      if (!collection.kernels) return { status, collection };
      const kernelError = !status.error ? collection.kernels.find(kernel => kernel.error)?.error : undefined;
      const lastErrorAt = kernelError && kernelError !== status.lastError ? new Date(this.now()).toISOString() : status.lastErrorAt;
      if (kernelError && kernelError !== status.lastError) await this.persistLastError(node.id, kernelError, lastErrorAt!);
      const adoptableKernels = collection.kernels.filter(kernel => kernel.detected && !kernel.monitored).map(kernel => kernel.type);
      const merged: NodeStatus = {
        ...status,
        sourceCached: collection.cached === true,
        ...(collection.collectedAt ? { sourceCollectedAt: collection.collectedAt } : {}),
        kernels: collection.kernels,
        nodesCount: collection.kernels.reduce((sum, kernel) => sum + kernel.nodesCount, 0),
        ...(kernelError ? { lastError: kernelError, lastErrorAt } : {}),
        ...(adoptableKernels.length ? { adoptableKernels } : {}),
      };
      this.cache.set(node.id, merged);
      return { status: merged, collection };
    }));
    const statuses = observations.map(item => item.status);
    const collection = observations.map(item => item.collection);
    const sources = collection.flatMap(result => result.sources);
    return { totalNodes: statuses.length, onlineNodes: statuses.filter(s => s.online).length, totalProxies: dedupeProxySources(sources).length, nodes: statuses, lastUpdated: new Date().toISOString() };
  }

  private async collectSources(node: NodeConfig, timeoutMs?: number, force = false): Promise<RemoteSourceCollection> {
    if (!node.enabled) return { sources: [], errors: [] };
    // 内存缓存、进行中的请求和持久化快照只保存 Agent 的原始来源。地域标签与出口设置是随时可改的
    // 档案数据，必须在返回时按「本次调用读到的节点档案」绑定：否则复用一个在修改前发起的请求，
    // 会把旧域名和旧证书校验策略带进本次生成的订阅。
    const bind = (value: RemoteSourceCollection) => this.bindSources(node, value);
    const cached = this.sourcesCache.get(node.id);
    if (!force && cached && this.now() - cached.at < 300_000) return bind(cached.value);
    const existing = this.sourcesInFlight.get(node.id);
    if (existing) return existing.then(bind);
    const request = this.fetchSources(node, timeoutMs).then(value => {
      this.sourcesCache.set(node.id, { at: this.now(), value });
      return value;
    }).finally(() => this.sourcesInFlight.delete(node.id));
    this.sourcesInFlight.set(node.id, request);
    return request.then(bind);
  }

  private bindSources(node: NodeConfig, value: RemoteSourceCollection): RemoteSourceCollection {
    const enabled = new Set(node.kernels.map(kernel => kernel.type));
    return { ...value, sources: value.sources
      .filter(source => source.kernel !== 'external' && enabled.has(source.kernel))
      .map(({ proxy: _oldProxy, ...source }) => ({ ...source, nodeName: node.name, location: node.location, ...(node.proxy ? { proxy: node.proxy } : {}) })) };
  }

  private async storedSources(node: NodeConfig): Promise<RemoteSourceCollection | null> {
    try {
      const raw = await this.state?.get(`node-sources/${node.id}.json`);
      if (!raw) return null;
      const snapshot = JSON.parse(raw) as { sources: CollectedProxySource[]; collectedAt: number; kernels?: KernelRuntimeStatus[] };
      const age = this.now() - snapshot.collectedAt;
      if (!Number.isFinite(age) || age < 0 || age > this.cacheMaxHours() * 3600_000 || !Array.isArray(snapshot.sources)) return null;
      return { sources: snapshot.sources, errors: [], cached: true, collectedAt: new Date(snapshot.collectedAt).toISOString(),
        ...(snapshot.kernels ? { kernels: snapshot.kernels } : {}) };
    } catch { return null; }
  }

  private async fetchSources(node: NodeConfig, timeoutMs?: number): Promise<RemoteSourceCollection> {
    const started = this.now();
    try {
      const json = await this.agent.get(node, '/api/urls', timeoutMs) as Record<string, unknown>;
      const data = (json.data ?? json) as Record<string, unknown>;
      const kernels = this.agent.validateKernelStatuses(data.kernels);
      if (!Array.isArray(data.sources)) throw new Error('Agent 返回了无效的代理来源');
      const sources = data.sources.map(item => {
        if (!item || typeof item !== 'object' || Array.isArray(item)) throw new Error('Agent 返回了无效的代理来源');
        const source = item as Record<string, unknown>;
        if (Object.keys(source).some(k => k !== 'kernel' && k !== 'url') || typeof source.kernel !== 'string' || !KERNEL_TYPES.includes(source.kernel as never) || typeof source.url !== 'string' || !source.url) throw new Error('Agent 返回了无效的代理来源');
        return source as { kernel: typeof KERNEL_TYPES[number]; url: string };
      });
      if (new Set(sources.map(s => s.url)).size !== sources.length) throw new Error('Agent 返回了重复的代理来源');
      const byType = new Map(kernels.map(kernel => [kernel.type, kernel]));
      for (const source of sources) {
        const kernel = byType.get(source.kernel);
        if (!kernel || !kernel.monitored || !kernel.accessible) {
          throw new Error(`Agent 来源引用了未监控或不可访问的内核: ${source.kernel}`);
        }
      }
      for (const kernel of kernels) if (sources.filter(s => s.kernel === kernel.type).length !== kernel.nodesCount) throw new Error(`Agent 内核 ${kernel.type} 的来源数量与 nodesCount 不一致`);
      const result: RemoteSourceCollection = { sources: sources.sort((a,b) => KERNEL_TYPES.indexOf(a.kernel)-KERNEL_TYPES.indexOf(b.kernel)).map(s => ({ ...s, nodeId: node.id, location: node.location })), errors: kernels.filter(k => (k.monitored && !k.accessible) || k.error).map(k => this.error(node, `内核 ${k.type}: ${k.error || '已监控但不可访问'}`)), kernels };
      if (result.errors.length) throw new Error(result.errors.join('; '));
      const collectedAt = typeof data.collectedAt === 'string' && Number.isFinite(Date.parse(data.collectedAt)) ? Math.min(this.now(), Date.parse(data.collectedAt)) : this.now();
      await this.state?.set(`node-sources/${node.id}.json`, JSON.stringify({ ...result, collectedAt, agentVersion: node.agent?.version }));
      this.logger?.info('服务器代理来源采集完成', { nodeId: node.id, durationMs: this.now() - started, sources: result.sources.length });
      return { ...result, collectedAt: new Date(collectedAt).toISOString() };
    } catch (error) {
      this.logger?.warn('服务器代理来源采集失败，检查持久化缓存', { nodeId: node.id, durationMs: this.now() - started });
      const errors = [this.error(node, error instanceof Error ? error.message : String(error))];
      const snapshot = await this.storedSources(node);
      if (snapshot) {
        const hours = (this.now() - Date.parse(snapshot.collectedAt!)) / 3600_000;
        return { ...snapshot, errors: [...errors, this.error(node, `使用 ${hours.toFixed(1)} 小时前的缓存`)] };
      }
      return { sources: [], errors };
    }
  }

  private async status(node: NodeConfig, timeoutMs?: number): Promise<NodeStatus> {
    const base: NodeStatus = {
      nodeId: node.id, name: node.name, host: node.host, configuredKernels: node.kernels,
      kernels: unavailable(node.kernels), location: node.location, enabled: node.enabled,
      ...(node.tags?.length ? { tags: node.tags } : {}),
      ...(node.proxy ? { proxy: node.proxy } : {}),
      online: false, ...(node.agent ? { agent: node.agent } : {}),
      ...(node.ssh ? { sshUser: node.ssh.user, sshPort: node.ssh.port ?? 22, sshHostKey: node.ssh.hostKey, sshAuthMethod: node.ssh.authMethod } : {}),
    };
    // 「最近错误」必须跨越恢复继续可见：节点重新在线后 error 会消失，
    // 但用户仍需要看到上一次失败的原因才能判断要不要进排障链路。
    const previous = this.cache.get(node.id);
    const previousError = await this.loadLastError(node.id);
    try {
      // 心跳必须是轻量探测。/api/status 会读取并导出协议核心配置，低配节点上
      // 偶尔超过探测窗口；那是来源解析慢，不代表 Agent 已离线。
      const started = this.now();
      const json = await this.agent.get(node, '/health', timeoutMs) as Record<string, unknown>;
      const data = (json.data ?? json) as Record<string, unknown>;
      const kernels = this.cache.get(node.id)?.kernels ?? unavailable(node.kernels);
      const observedVersion = typeof data.version === 'string' ? data.version : undefined;
      const observedAgent = node.agent ? {
        ...node.agent,
        deployed: true,
        status: 'running' as const,
        version: observedVersion ?? node.agent.version,
      } : undefined;
      // Manual/bootstrap installation can make Agent reachable before the control-plane
      // snapshot is updated. Reconcile that fact so deployment and later pages agree.
      if (observedAgent && (!node.agent?.deployed || node.agent.status !== 'running' || node.agent.version !== observedAgent.version)) {
        await this.repository.update(node.id, current => ({ ...current, agent: observedAgent })).catch(() => undefined);
      }
      // Agent 已装、可被检测，但尚未纳入监控的内核 = 「打通后可提示纳管」的候选。
      const adoptableKernels = kernels.filter(kernel => kernel.detected && !kernel.monitored).map(kernel => kernel.type);
      const consecutiveSuccesses = (previous?.consecutiveSuccesses ?? 0) + 1;
      const health = consecutiveSuccesses < NODE_HEALTH_THRESHOLDS.recoverySuccesses ? previous?.health ?? 'online' : 'online';
      const status: NodeStatus = {
        ...base, latency: Math.max(0, this.now() - started), online: health !== 'offline', health, consecutiveFailures: 0, consecutiveSuccesses,
        ...(health !== 'online' && previous?.error ? { error: previous.error } : {}),
        kernels, nodesCount: kernels.reduce((sum, kernel) => sum + kernel.nodesCount, 0),
        ...previousError,
        ...(observedAgent ? { agent: observedAgent } : {}),
        ...(observedVersion ? { version: observedVersion } : {}),
        ...(typeof data.uptime === 'number' ? { uptime: data.uptime } : {}),
        ...(typeof data.mihomoAvailable === 'boolean' ? { mihomoAvailable: data.mihomoAvailable } : {}),
        ...(typeof data.mihomoVersion === 'string' ? { mihomoVersion: data.mihomoVersion } : {}),
        ...(adoptableKernels.length ? { adoptableKernels } : {}),
      };
      if (previous?.health === 'offline' && status.health === 'online') this.notify?.('node.recovered', `${node.name} 已恢复`);
      if (observedVersion && this.expectedVersion && observedVersion !== this.expectedVersion && !this.outdated.has(node.id)) {
        this.outdated.add(node.id); this.notify?.('agent.outdated', `${node.name} Agent 版本为 ${observedVersion}，控制台版本为 ${this.expectedVersion}`);
      }
      if (observedVersion === this.expectedVersion) this.outdated.delete(node.id);
      this.cache.set(node.id, status); return status;
    } catch (error) {
      const message = error instanceof Error && error.name === 'AbortError' ? '请求超时' : `连接失败: ${error instanceof Error ? error.message : String(error)}`;
      const lastErrorAt = new Date(this.now()).toISOString();
      await this.persistLastError(node.id, message, lastErrorAt);
      const consecutiveFailures = (previous?.consecutiveFailures ?? 0) + 1;
      // An interrupted recovery cannot downgrade an unresolved alert.
      const health = previous?.health === 'offline' || consecutiveFailures >= NODE_HEALTH_THRESHOLDS.offlineFailures ? 'offline'
        : previous?.health === 'abnormal' || consecutiveFailures >= NODE_HEALTH_THRESHOLDS.abnormalFailures ? 'abnormal' : 'fluctuating';
      const status: NodeStatus = {
        ...previous, ...base, kernels: previous?.kernels ?? base.kernels,
        online: health !== 'offline', health, consecutiveFailures, consecutiveSuccesses: 0,
        error: message, lastError: message, lastErrorAt,
      };
      if (previous?.health !== 'offline' && health === 'offline') this.notify?.('node.offline', `${node.name} 已离线`);
      this.cache.set(node.id, status); return status;
    }
  }
  private error(node: NodeConfig, message: string): string { return `节点 ${node.name} (${node.id}): ${message}`; }
}

function unavailable(configured: NodeConfig['kernels']): KernelRuntimeStatus[] {
  const byType = new Map(configured.map(k => [k.type, k]));
  return KERNEL_TYPES.map(type => ({ type, detected: false, monitored: byType.has(type), accessible: false, nodesCount: 0, configPaths: byType.get(type)?.configPath ? [byType.get(type)!.configPath!] : [] }));
}
