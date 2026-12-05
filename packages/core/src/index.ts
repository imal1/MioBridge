/** Framework-neutral logging port used by core services. */
export interface CoreLogger {
  debug(message: string, metadata?: Readonly<Record<string, unknown>>): void;
  info(message: string, metadata?: Readonly<Record<string, unknown>>): void;
  warn(message: string, metadata?: Readonly<Record<string, unknown>>): void;
  error(message: string, metadata?: Readonly<Record<string, unknown>>): void;
}

/** Package identity for headless-runtime and tracing probes. */
export const CORE_PACKAGE_NAME = '@miobridge/core' as const;

export { ConfigService } from './config/configService.js';
export { YamlService, type YamlServiceOptions } from './config/yamlService.js';
export {
  createRuntimePaths,
  type RuntimeEnvironment,
  type RuntimePaths,
  type RuntimePathsOptions,
} from './runtime/runtimePaths.js';
export {
  createStateStore,
  FileStateStore,
  RedisStateStore,
  type StateStore,
  type StateStoreOptions,
} from './state/stateStore.js';
export type {
  ActorRole, Config, ConfigApplyResult, ConfigFieldDefinition, ConfigValidationIssue,
  ConfigValidationResult, DeploymentPolicyConfig, FullConfig, NotificationWebhookConfig,
  SubscriptionPolicyConfig,
} from './types/config.js';
export { LocalLogService, type LocalLogEntry, type LocalLogQuery, type LocalLogResult } from './logs/localLogService.js';
export { MetricsService, type ArtifactMetric, type ClusterMetricsSource, type MetricsSnapshot } from './metrics/metricsService.js';
export { applyNodeDisplayNames, buildClashSubscription, buildClashSubscriptionResult, dedupeProxySources, type ClashSubscriptionResult, type CollectedProxySource } from './artifacts/sources.js';
export { SingBoxAdapter, type SingBoxAdapterOptions } from './kernels/singBoxAdapter.js';
export { MihomoAdapter, type MihomoAdapterOptions } from './kernels/mihomoAdapter.js';
export { V2rayAdapter, XrayAdapter } from './kernels/jsonOutboundAdapters.js';
export { KERNEL_TYPES, type KernelAdapter, type KernelType } from './kernels/types.js';
export type { KernelFileSystem, ProcessOptions, ProcessResult, ProcessRunner } from './kernels/ports.js';
export { AgentClient, type AgentClientOptions } from './nodes/agentClient.js';
export { AgentDeploymentAcceptance, AgentDeploymentError, redactAgentDiagnostic } from './nodes/agentAcceptance.js';
export type { AgentDeploymentAcceptanceOptions, AgentDeploymentAcceptanceResult, AgentDeploymentDiagnostics, AgentDeploymentErrorCode } from './nodes/agentAcceptance.js';
export { NODE_HEALTH_THRESHOLDS, NODE_PROXY_PROTOCOLS, type NodeCertVerify, type NodeHealth, type NodeProxyConfig, type NodeProxyProtocol } from './nodes/types.js';
export { applyNodeProxy, validateNodeProxy } from './nodes/nodeProxy.js';
export { NodeMaintenanceService, type NodeMaintenanceServiceOptions, type NodeMaintenancePort, type NodeDiagnosticsReport, type NodeDiagnosticCheck, type NodeServiceMigration } from './nodes/nodeMaintenanceService.js';
export { LOCAL_NODE_ID, NodeRepository, validateNodeKernels } from './nodes/nodeRepository.js';
export { NodeAggregationService, type RemoteSourceCollection } from './nodes/nodeAggregationService.js';
export type { ClusterStatus, KernelRuntimeStatus, LogsResult, NodeAgentInfo, NodeConfig, NodeKernelConfig, NodeSshConfig, NodeStatus } from './nodes/types.js';
export type { ExternalLineProbe, ExternalLine, LineHealth, UntestedReason } from './artifacts/externalLines.js';
export { isPublicExternalAddress } from './artifacts/externalFetch.js';
export { ExternalSourceService, type ExternalSource, type ExternalRefreshProgress } from './artifacts/externalSources.js';
export { ArtifactService, type ArtifactServiceOptions, type ClashConverter, type LocalSourceCollector, type RemoteSourceCollector, type SourceCollection, type SubscriptionPreflight, type UpdateResult } from './artifacts/artifactService.js';
export { StatusService, type BuildMetadata, type StatusInfo, type StatusKernel, type StatusServiceOptions } from './status/statusService.js';
export { MioBridgeCore, type MioBridgeCoreOptions } from './mioBridgeCore.js';

export { validateSchedule, nextScheduledRun } from './config/schedule.js';

export { PublicationBlockedError, type PublicationOptions } from './artifacts/artifactService.js';

export { AuthService, type AuthConfig } from './auth/authService.js';

export { default as qrcode } from 'qrcode-generator';

export { WebhookService, type NotificationEvent } from './notifications/webhookService.js';

export { TemplateEditor, type TemplateLine, type TemplateView, type TemplateEditorView } from './config/templateEditor.js';
export type { TemplateGroup, TemplateDraft, RulePack } from './config/templatePolicy.js';
