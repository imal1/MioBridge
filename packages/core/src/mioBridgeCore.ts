import { TemplateEditor } from './config/templateEditor.js';
import { AuthService } from './auth/authService.js';
import { WebhookService } from './notifications/webhookService.js';
import type { ExternalLineProbe } from './artifacts/externalLines.js';
import { ExternalSourceService } from './artifacts/externalSources.js';
import { ArtifactService, type ArtifactServiceOptions, type LocalSourceCollector, type RemoteSourceCollector } from './artifacts/artifactService.js';
import { ConfigService } from './config/configService.js';
import { LocalLogService, type LocalLogQuery } from './logs/localLogService.js';
import { MetricsService, type ClusterMetricsSource } from './metrics/metricsService.js';
import { YamlService } from './config/yamlService.js';
import type { CoreLogger } from './index.js';
import type { RuntimePaths } from './runtime/runtimePaths.js';
import type { StateStore } from './state/stateStore.js';
import { StatusService, type BuildMetadata, type StatusKernel } from './status/statusService.js';
import { NodeMaintenanceService, type NodeMaintenanceServiceOptions } from './nodes/nodeMaintenanceService.js';
import { AgentDeploymentAcceptance, type AgentDeploymentAcceptanceOptions } from './nodes/agentAcceptance.js';
import type { AgentClient } from './nodes/agentClient.js';

export interface MioBridgeCoreOptions {
  readonly paths: RuntimePaths; readonly state: StateStore; readonly logger: CoreLogger; readonly metadata: BuildMetadata;
  readonly activeNodeIds?: () => Promise<string[]>;
  readonly local: LocalSourceCollector; readonly remote: RemoteSourceCollector;
  readonly mihomo: ArtifactServiceOptions['clash'] & StatusKernel;
  readonly probeExternalLines?: ExternalLineProbe;
  readonly fetchExternalSubscription?: (url: string) => Promise<string>;
  readonly clusterMetrics?: ClusterMetricsSource;
  readonly localNodeProxy?: ArtifactServiceOptions['localNodeProxy'];
  readonly now?: () => Date; readonly uptime?: () => number; readonly yaml?: YamlService;
}

export class MioBridgeCore {
  readonly auth: AuthService;
  readonly externalSources: ExternalSourceService;
  readonly templateEditor: TemplateEditor;
  readonly notifications: WebhookService;
  readonly yaml: YamlService; readonly config: ConfigService; readonly state: StateStore;
  readonly artifacts: ArtifactService; readonly status: StatusService;
  readonly logs: LocalLogService; readonly metrics: MetricsService;
  constructor(options: MioBridgeCoreOptions) {
    this.state = options.state;
    this.externalSources = new ExternalSourceService(options.state, options.fetchExternalSubscription, options.now, options.probeExternalLines);
    this.auth = new AuthService(options.state);
    this.yaml = options.yaml ?? new YamlService({ paths: options.paths, logger: options.logger });
    this.config = new ConfigService(this.yaml, options.paths, options.metadata.version);
    this.notifications = new WebhookService(options.state, () => this.config.getFullConfig().notifications?.webhook);
    const config = this.config.getConfig();
    this.templateEditor = new TemplateEditor(options.paths, options.state, () => this.artifacts.templateSources(), this.externalSources,
      async (source, proxies) => {
        const renderer = await options.mihomo.prepareTemplate?.(source);
        if (renderer?.convertToClashByProxies) await renderer.convertToClashByProxies(proxies);
      });
    this.externalSources.onLinesRemoved = ids => this.templateEditor.pruneRemoved(ids);
    const artifactOptions: ArtifactServiceOptions = {
      policy: () => ({ nodeDropPercent: this.config.getFullConfig().subscription?.node_drop_percent ?? 30 }),
      ...(options.activeNodeIds ? { activeNodeIds: options.activeNodeIds } : {}),
      external: this.externalSources, templateEditor: this.templateEditor,
      config, local: options.local, remote: options.remote, clash: options.mihomo, logger: options.logger, state: options.state,
      ...(options.localNodeProxy ? { localNodeProxy: options.localNodeProxy } : {}),
      ...(options.now ? { now: options.now } : {}),
    };
    this.artifacts = new ArtifactService(artifactOptions);
    this.status = new StatusService({ config, mihomo: options.mihomo, metadata: options.metadata, logger: options.logger, ...(options.uptime ? { uptime: options.uptime } : {}) });
    this.logs = new LocalLogService(config.logDir, options.now);
    this.metrics = new MetricsService(
      () => this.status.getStatus(), options.state, options.clusterMetrics, options.now,
    );
  }
  updateSubscription(input?: import('./artifacts/artifactService.js').PublicationOptions) { return this.artifacts.updateSubscription(input); }
  createNodeMaintenance(options: NodeMaintenanceServiceOptions) { return new NodeMaintenanceService(options); }
  createAgentAcceptance(client: AgentClient, options?: AgentDeploymentAcceptanceOptions) { return new AgentDeploymentAcceptance(client, options); }
  preflightSubscription() { return this.artifacts.preflight(); }
  getStatus() { return this.status.getStatus(); }
  getConfigPath() { return this.config.getConfigPath(); }
  getConfigSource() { return this.config.getSource(); }
  getEffectiveConfig() { return this.config.getFullConfig(); }
  getConfigValue(path: string) { return this.config.getConfigByPath(path); }
  async setConfigValue(path: string, value: unknown) { return this.config.setConfigByPath(path, value); }
  async setConfigValues(changes: readonly { path: string; value: unknown }[]) { return this.config.setConfigValues(changes); }
  async restoreLastGoodConfig() { return this.config.restoreLastGood(); }
  validateConfig(source?: string) { return this.config.validate(source); }
  replaceConfigSource(source: string) { return this.config.replaceSource(source); }
  getLocalLogs(options: LocalLogQuery = {}) { return this.logs.query(options); }
  followLocalLogs(options: LocalLogQuery = {}) { return this.logs.follow(options); }
  getMetricsSnapshot() { return this.metrics.snapshot(); }
}
