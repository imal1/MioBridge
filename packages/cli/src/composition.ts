import { createLineProbe } from './operations/lineProbe.js';
import { createFileLogger } from './logs/fileLogger.js';
import { execFile } from 'node:child_process';
import { CLI_VERSION } from './command.js';
import { access, mkdir, readFile, rm, writeFile } from 'node:fs/promises';
import { constants } from 'node:fs';
import { tmpdir } from 'node:os';
import { delimiter, join } from 'node:path';
import { promisify } from 'node:util';
import {
  AgentClient,
  ConfigService,
  LOCAL_NODE_ID,
  MihomoAdapter,
  MioBridgeCore,
  NodeAggregationService, WebhookService,
  NodeRepository,
  SingBoxAdapter,
  YamlService,
  createRuntimePaths,
  createStateStore,
  type ClashConverter,
  type CoreLogger,
  type ExternalLineProbe,
  type LocalSourceCollector,
  type ProcessOptions,
  type RemoteSourceCollector,
  type RuntimeEnvironment,
  type RuntimePaths,
  type StatusKernel,
} from '@miobridge/core';

const execFileAsync = promisify(execFile);

export interface NodeCoreOptions {
  readonly env?: RuntimeEnvironment & Record<string, string | undefined>;
  readonly homeDir?: string;
  readonly applicationRoot?: string;
  readonly platformBaseDir?: string;
  readonly logger?: CoreLogger;
  readonly metadata?: { readonly version: string; readonly gitCommit?: string; readonly buildTime?: string };
  readonly local?: LocalSourceCollector;
  readonly remote?: RemoteSourceCollector;
  readonly probeExternalLines?: ExternalLineProbe;
  readonly fetchExternalSubscription?: (url: string) => Promise<string>;
  readonly mihomo?: ClashConverter & StatusKernel;
  readonly uptime?: () => number;
}

const silentLogger: CoreLogger = {
  debug() {}, info() {}, warn() {}, error() {},
};

function createProcessRunner(env: Record<string, string | undefined>) {
  return {
    async run(command: string, args: readonly string[], options: ProcessOptions) {
      try {
        const result = await execFileAsync(command, [...args], {
          ...(options.cwd ? { cwd: options.cwd } : {}),
          env: options.env ?? env,
          ...(options.timeout ? { timeout: options.timeout } : {}),
          maxBuffer: 10 * 1024 * 1024,
        });
        return { stdout: result.stdout, stderr: result.stderr, exitCode: 0 };
      } catch (error) {
        const failure = error as Error & { stdout?: string; stderr?: string; code?: number };
        throw new Error(failure.stderr?.trim() || failure.message, { cause: failure });
      }
    },
    async which(command: string) {
      for (const directory of (env.PATH ?? '').split(delimiter).filter(Boolean)) {
        const candidate = join(directory, command);
        try { await access(candidate, constants.X_OK); return candidate; } catch { /* continue */ }
      }
      return null;
    },
  };
}

function createKernelFileSystem() {
  return {
    async exists(file: string) { try { await access(file); return true; } catch { return false; } },
    async mkdir(directory: string) { await mkdir(directory, { recursive: true }); },
    readFile: (file: string) => readFile(file, 'utf8'),
    async writeFile(file: string, content: string) { await writeFile(file, content, 'utf8'); },
    async remove(file: string) { await rm(file, { recursive: true, force: true }); },
  };
}

export interface NodeCoreComposition {
  readonly logger: CoreLogger;
  readonly core: MioBridgeCore;
  readonly paths: RuntimePaths;
  readonly repository: NodeRepository;
  readonly aggregation: NodeAggregationService;
  readonly agent: AgentClient;
  readonly mihomo: ClashConverter & StatusKernel;
  readonly configuredBinaries: Readonly<{ mihomo?: string; 'sing-box'?: string }>;
}

export function createNodeCore(options: NodeCoreOptions = {}): NodeCoreComposition {
  const env = options.env ?? process.env;
  const paths = createRuntimePaths({
    env,
    ...(options.homeDir ? { homeDir: options.homeDir } : {}),
    ...(options.applicationRoot ? { applicationRoot: options.applicationRoot } : {}),
    ...(options.platformBaseDir ? { platformBaseDir: options.platformBaseDir } : {}),
  });
  const logConfig = new YamlService({ paths });
  const logger = options.logger ?? createFileLogger(logConfig.getFullConfig().directories?.log_dir ?? paths.logDir, () => {
    const config = logConfig.getFullConfig().logs;
    return { level: config?.level ?? 'info', retentionDays: config?.task_retention_days ?? 14 };
  });
  const processRunner = createProcessRunner(env);
  const state = createStateStore({ paths, env, logger });
  const repository = new NodeRepository(state);
  const yaml = new YamlService({ paths, logger });
  const configService = new ConfigService(yaml, paths, options.metadata?.version ?? CLI_VERSION);
  const fullConfig = configService.getFullConfig();
  const config = configService.getConfig();
  const local = options.local ?? new SingBoxAdapter({
    process: processRunner, logger, configs: config.singBoxConfigs,
    requestTimeout: config.requestTimeout, paths,
    ...(fullConfig.binaries?.sing_box_path
      ? { configuredPath: fullConfig.binaries.sing_box_path }
      : {}),
  });
  const agent = new AgentClient();
  const notifications = new WebhookService(state, () => configService.getFullConfig().notifications?.webhook);
  const aggregation = new NodeAggregationService(repository, agent, state, { logger, expectedVersion: options.metadata?.version ?? CLI_VERSION, notify: (event, message) => { void notifications.send(event, message).catch(() => undefined); }, staleSourceMaxHours: () => configService.getFullConfig().subscription?.stale_source_max_hours ?? 72 });
  const remote = options.remote ?? aggregation;
  const installedMihomo = new MihomoAdapter({
    paths, process: processRunner, fs: createKernelFileSystem(), logger,
    runtimeDir: join(tmpdir(), 'miobridge-mihomo'), configuredPath: config.mihomoPath,
    ...(env.MIOBRIDGE_MIHOMO_PATH ? { envPath: env.MIOBRIDGE_MIHOMO_PATH } : {}),
  });
  const mihomo = options.mihomo ?? installedMihomo;
  const probeExternalLines = options.probeExternalLines ?? createLineProbe(async () => {
    for (const candidate of installedMihomo.binaryCandidates()) {
      try { await access(candidate, constants.X_OK); return candidate; } catch { /* try next installed binary */ }
    }
    return processRunner.which('mihomo');
  });
  const core = new MioBridgeCore({
    probeExternalLines,
    paths, state, logger, metadata: options.metadata ?? { version: CLI_VERSION }, yaml,
    activeNodeIds: async () => { const nodes = await repository.list(); return [...nodes.map(node => node.id), ...(!await repository.isLocalNodeConfigured() ? ['local'] : [])]; },
    local: {
      isAvailable: async () => !await repository.isLocalNodeConfigured() && local.isAvailable(),
      extractNodeUrls: () => local.extractNodeUrls(),
    }, remote, mihomo,
    ...(options.fetchExternalSubscription ? { fetchExternalSubscription: options.fetchExternalSubscription } : {}),
    async localNodeProxy() {
      return (await repository.list({ enabledOnly: false })).find(node => node.id === LOCAL_NODE_ID)?.proxy;
    },
    clusterMetrics: {
      async snapshot() {
        const status = await aggregation.getClusterStatus();
        return { enabledNodes: status.totalNodes, onlineNodes: status.onlineNodes, sources: status.totalProxies };
      },
    },
    ...(options.uptime ? { uptime: options.uptime } : {}),
  });
  return { logger, core, paths, repository, aggregation, agent, mihomo, configuredBinaries: {
    ...(fullConfig.binaries?.mihomo_path ? { mihomo: fullConfig.binaries.mihomo_path } : {}),
    ...(fullConfig.binaries?.sing_box_path ? { 'sing-box': fullConfig.binaries.sing_box_path } : {}),
  } };
}
