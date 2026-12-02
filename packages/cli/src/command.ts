import { cliLanguage, localized } from './locale.js';
import type {
  ConfigApplyResult, ConfigValidationResult, FullConfig, LocalLogEntry, LocalLogQuery,
  LocalLogResult, MetricsSnapshot, NodeDiagnosticsReport, NodeProxyConfig, StatusInfo, UpdateResult,
} from '@miobridge/core';
import { parse as parseYaml, stringify as stringifyYaml } from 'yaml';
import { formatSetupStatus, type DependencySetupService } from './setup/service.js';
import { formatLocalNodeConfiguration, type LocalNodeConfigurationService } from './nodes/localConfiguration.js';
import { formatDashboardDaemonStatus, type DashboardDaemonAction } from './dashboard/commands.js';
import type { DashboardDaemonStatus } from './dashboard/systemd.js';

export const CLI_VERSION = process.env.MIOBRIDGE_BUILD_VERSION ?? '1.3.0';

export interface CliCore {
  updateSubscription(): Promise<UpdateResult>;
  getStatus(): Promise<StatusInfo>;
  getConfigPath(): string;
  getEffectiveConfig(): FullConfig;
  getConfigValue(path: string): unknown;
  setConfigValue(path: string, value: unknown): Promise<ConfigApplyResult>;
  validateConfig(source?: string): ConfigValidationResult;
  getLocalLogs(options?: LocalLogQuery): Promise<LocalLogResult>;
  followLocalLogs(options?: LocalLogQuery): AsyncIterable<LocalLogEntry>;
  getMetricsSnapshot(): Promise<MetricsSnapshot>;
}

/** A node's subscription endpoint settings next to the Agent address they never change. */
export interface NodeProxyView {
  readonly id: string;
  readonly name: string;
  /** Agent management address; shown so operators can see it is independent of `proxy.server`. */
  readonly host: string;
  readonly proxy?: NodeProxyConfig;
}

/** Field-wise edit from `nodes proxy`: a string sets the field, null clears it, absent keeps it. */
export interface NodeProxyChanges {
  readonly server?: string | null;
  readonly sni?: string | null;
  readonly certVerify?: string | null;
  readonly protocols?: readonly string[] | null;
  readonly displayName?: string | null;
}

export interface CliOutput {
  stdout(message: string): void;
  stderr(message: string): void;
}

export interface CliDependencies {
  readonly extraCommand?: (args: readonly string[]) => Promise<string | undefined>;
  readonly createCore: () => CliCore;
  readonly output: CliOutput;
  readonly version?: string;
  readonly readTextFile?: (path: string) => Promise<string>;
  readonly writeTextFile?: (path: string, content: string) => Promise<void>;
  readonly signal?: AbortSignal;
  readonly configureCredentials?: (mode: 'init' | 'reset') => Promise<void>;
  readonly setup?: Pick<DependencySetupService, 'run'>;
  readonly localNode?: Pick<LocalNodeConfigurationService, 'configure' | 'agentConfig'>;
  readonly maintenance?: {
    upgrade(): Promise<string>;
    uninstall(purge: boolean): Promise<string>;
  };
  readonly nodeMaintenance?: {
    diagnose(nodeId: string): Promise<NodeDiagnosticsReport>;
    repair(nodeId: string): Promise<NodeDiagnosticsReport>;
    migrate(nodeId: string, runtimeUser: string): Promise<NodeDiagnosticsReport>;
  };
  readonly nodeProxy?: {
    read(nodeId: string): Promise<NodeProxyView>;
    /** Applies `edit` to the stored settings atomically; the result is validated before it is persisted. */
    write(nodeId: string, edit: (current: NodeProxyConfig | undefined) => unknown): Promise<NodeProxyView>;
  };
  readonly dashboard?: {
    foreground(): Promise<{ readonly exitCode: number; readonly healthUrl: string }>;
    daemon?(action: DashboardDaemonAction): Promise<DashboardDaemonStatus>;
  };
}

type ParsedCommand =
  | { readonly kind: 'help' }
  | { readonly kind: 'version' }
  | { readonly kind: 'auth-credentials'; readonly mode: 'init' | 'reset' }
  | { readonly kind: 'update'; readonly json: boolean }
  | { readonly kind: 'setup'; readonly assumeYes: boolean; readonly localNode?: boolean }
  | { readonly kind: 'nodes-configure'; readonly localNode?: boolean }
  | { readonly kind: 'nodes-agent-config'; readonly output: string }
  | { readonly kind: 'nodes-diagnose' | 'nodes-repair'; readonly nodeId: string; readonly json: boolean }
  | { readonly kind: 'nodes-migrate-service'; readonly nodeId: string; readonly user: string; readonly json: boolean }
  | { readonly kind: 'nodes-proxy'; readonly nodeId: string; readonly json: boolean; readonly clear: boolean; readonly changes: NodeProxyChanges }
  | { readonly kind: 'upgrade' }
  | { readonly kind: 'uninstall'; readonly purge: boolean }
  | { readonly kind: 'dashboard-foreground' }
  | { readonly kind: 'dashboard-daemon'; readonly action: DashboardDaemonAction; readonly json: boolean }
  | { readonly kind: 'status'; readonly json: boolean }
  | { readonly kind: 'config-path' }
  | { readonly kind: 'config-show'; readonly json: boolean }
  | { readonly kind: 'config-get'; readonly path: string; readonly json: boolean }
  | { readonly kind: 'config-set'; readonly path: string; readonly value: unknown }
  | { readonly kind: 'config-validate'; readonly file?: string; readonly json: boolean }
  | { readonly kind: 'logs'; readonly lines: number; readonly level?: string; readonly follow: boolean }
  | { readonly kind: 'metrics'; readonly json: boolean };

export const helpText = `MioBridge ${CLI_VERSION}

Usage: miobridge <command> [options]

Commands:
  setup [--yes] [--local-node|--no-local-node]
                  Install dependencies and configure this server's node role
  nodes configure [--local-node|--no-local-node]
                  Enable or remove the persisted local-node profile
  nodes agent-config --output <agent.yaml>
                  Write the local Agent bootstrap configuration with mode 0600
  nodes diagnose <id> [--json]
                  Inspect Agent service, permissions, ports and connectivity
  nodes repair <id> [--json]
                  Repair supported Agent service issues and verify recovery
  nodes migrate-service <id> --user <nonroot> [--json]
                  Migrate an Agent to a system service with rollback on failure
  nodes proxy <id|name|prefix> [--server <domain>] [--sni <domain>]
                   [--cert-verify strict|insecure|inherit]
                   [--protocols <list>|all] [--name <display-name>]
                   [--clear] [--json]
                  Show or set how a node is exported in subscriptions; an empty
                  value clears one field, the Agent address is never changed
  upgrade         Upgrade this CLI to the latest verified release
  uninstall [--purge]
                  Remove this CLI; --purge also removes configuration and data
  update [--json] Generate subscription artifacts
  nodes list [--json] List server IDs, names, addresses and Agent versions
  dashboard restart Restart the dashboard service
  dashboard url    Print the dashboard address
  auth init        Set the dashboard administrator username and password
  auth reset-password  Reset the administrator credentials and invalidate browser sessions
  auth show        Print the administrator token and subscription address
  auth rotate [--subscription] Rotate administrator or subscription token
  subscription url [--qr] Print subscription address and optional terminal QR
  doctor           Diagnose installation, services, ports and connectivity
  status [--json] Show runtime and dashboard status
  config path     Show the local runtime configuration path
  config show [--json]
                  Show the effective local configuration
  config get <field-path> [--json]
                  Read one configuration field
  config set <field-path> <value>
                  Set one configuration field using a YAML value
  config validate [--file <config.yaml>] [--json]
                  Validate the active or selected configuration
  logs [--lines N] [--level LEVEL] [--follow]
                  Read local control-plane logs
  metrics [--json]
                  Show the current local metrics snapshot
  dashboard foreground
                  Run the installed dashboard in the foreground
  dashboard start Start the persistent user dashboard service
  dashboard stop  Stop the persistent user dashboard service
  dashboard status [--json]
                  Show the persistent user dashboard service status

Options:
  -h, --help      Show help
  -v, --version   Show version

Exit codes: 0 = success, 1 = operation failed, 2 = invalid arguments, 3 = partial generation`;

export const chineseHelpText = `MioBridge ${CLI_VERSION}
用法：miobridge <命令> [选项]

  setup [--yes] [--local-node|--no-local-node] 安装依赖并配置本机
  nodes configure [--local-node|--no-local-node] 配置本机角色
  nodes list [--json]                        列出服务器 ID、名称、地址和版本
  nodes diagnose <ID|名称|前缀> [--json]      检查 Agent、权限、端口和连接
  nodes repair <ID|名称|前缀> [--json]        修复 Agent 并验收
  nodes migrate-service <id> --user <用户>   迁移系统服务（失败回滚）
  nodes agent-config --output <agent.yaml>   导出本机 Agent 配置（0600）
  nodes proxy <ID|名称|前缀> [--server <域名>] [--sni <域名>]
              [--cert-verify strict|insecure|inherit] [--protocols <列表>|all]
              [--name <显示名称>] [--clear] [--json]
                                             查看或设置订阅出口（域名、SNI、证书校验、
                                             显示名称）；空值清除单个字段，不改 Agent 地址
  dashboard foreground|start|stop|restart    前台运行或管理控制台服务
  dashboard status [--json]                  查看服务状态和地址
  dashboard url                             显示控制台地址
  auth init                                 初始化控制台管理员账号和密码
  auth reset-password                       重置管理员凭据并使已有浏览器会话失效
  auth show                                 显示管理员令牌和订阅地址
  auth rotate [--subscription]               轮换管理员或订阅令牌
  subscription url [--qr]                    显示订阅地址或终端二维码
  doctor                                    诊断服务、端口、依赖和网络
  update [--json]                            生成订阅文件，输出警告
  status [--json]                            查看服务器、控制台和订阅状态
  config path|show|get <字段>|set <字段> <值> 查看或修改配置
  config validate [--file <文件>] [--json]    验证配置
  logs [--lines N] [--level LEVEL] [--follow] 查看控制台日志
  metrics [--json]                           查看指标
  upgrade                                   升级主控及本机 Agent
  uninstall [--purge]                        卸载；--purge 同时清除配置和数据
  -h, --help                                帮助
  -v, --version                             版本

退出码：0 成功；1 操作失败；2 参数错误；3 部分生成成功。`;

export function parseCommand(args: readonly string[]): ParsedCommand {
  if (args.length === 0 || args[0] === 'help' || args[0] === '-h' || args[0] === '--help') {
    if (args.length > 1) throw new Error(`Unexpected argument: ${args[1]}`);
    return { kind: 'help' };
  }
  if (args[0] === '-v' || args[0] === '--version' || args[0] === 'version') {
    if (args.length > 1) throw new Error(`Unexpected argument: ${args[1]}`);
    return { kind: 'version' };
  }
  if (args[0] === 'auth' && (args[1] === 'init' || args[1] === 'reset-password')) {
    if (args.length !== 2) throw new Error(`Usage: miobridge auth ${args[1]}`);
    return { kind: 'auth-credentials', mode: args[1] === 'init' ? 'init' : 'reset' };
  }
  if (args[0] === 'update') {
    if (args.length === 1) return { kind: 'update', json: false };
    if (args.length === 2 && args[1] === '--json') return { kind: 'update', json: true };
    throw new Error(`Unexpected argument: ${args[1]}`);
  }
  if (args[0] === 'setup') {
    let assumeYes = false;
    let localNode: boolean | undefined;
    for (const argument of args.slice(1)) {
      if (argument === '--yes' || argument === '-y') assumeYes = true;
      else if (argument === '--local-node' || argument === '--no-local-node') {
        const next = argument === '--local-node';
        if (localNode !== undefined && localNode !== next) throw new Error('Choose only one of --local-node or --no-local-node');
        localNode = next;
      } else throw new Error(`Unexpected argument: ${argument}`);
    }
    return { kind: 'setup', assumeYes, ...(localNode === undefined ? {} : { localNode }) };
  }
  if (args[0] === 'nodes' && args[1] === 'configure') {
    if (args.length === 2) return { kind: 'nodes-configure' };
    if (args.length === 3 && (args[2] === '--local-node' || args[2] === '--no-local-node')) {
      return { kind: 'nodes-configure', localNode: args[2] === '--local-node' };
    }
    throw new Error(`Unexpected argument: ${args[2]}`);
  }
  if (args[0] === 'nodes' && args[1] === 'agent-config') {
    if (args.length === 4 && args[2] === '--output' && args[3]) return { kind: 'nodes-agent-config', output: args[3] };
    throw new Error('Usage: miobridge nodes agent-config --output <agent.yaml>');
  }
  if (args[0] === 'nodes' && (args[1] === 'diagnose' || args[1] === 'repair' || args[1] === 'migrate-service')) {
    const action = args[1];
    const nodeId = args[2];
    if (!isOptionValue(nodeId)) throw new Error(`Usage: miobridge nodes ${action} <id>${action === 'migrate-service' ? ' --user <nonroot>' : ''} [--json]`);
    let json = false;
    let user: string | undefined;
    for (let index = 3; index < args.length; index++) {
      const argument = args[index];
      if (argument === '--json' && !json) json = true;
      else if (action === 'migrate-service' && argument === '--user' && user === undefined && isOptionValue(args[index + 1])) user = args[++index];
      else throw new Error(`Unexpected argument: ${argument}`);
    }
    if (action === 'migrate-service') {
      if (!user || !/^[a-z_][a-z0-9_-]*[$]?$/i.test(user) || user === 'root') throw new Error('--user must name an existing non-root runtime user');
      return { kind: 'nodes-migrate-service', nodeId, user, json };
    }
    return { kind: action === 'diagnose' ? 'nodes-diagnose' : 'nodes-repair', nodeId, json };
  }
  if (args[0] === 'nodes' && args[1] === 'proxy') return parseNodesProxyCommand(args.slice(2));
  if (args[0] === 'nodes') {
    throw new Error(args.length === 1 ? 'Missing nodes action' : `Unknown nodes action: ${args[1]}`);
  }
  if (args[0] === 'upgrade') {
    if (args.length > 1) throw new Error(`Unexpected argument: ${args[1]}`);
    return { kind: 'upgrade' };
  }
  if (args[0] === 'uninstall') {
    if (args.length === 1) return { kind: 'uninstall', purge: false };
    if (args.length === 2 && args[1] === '--purge') return { kind: 'uninstall', purge: true };
    throw new Error(`Unexpected argument: ${args[1]}`);
  }
  if (args[0] === 'status') {
    if (args.length === 1) return { kind: 'status', json: false };
    if (args.length === 2 && args[1] === '--json') return { kind: 'status', json: true };
    throw new Error(`Unexpected argument: ${args[1]}`);
  }
  if (args[0] === 'metrics') {
    if (args.length === 1) return { kind: 'metrics', json: false };
    if (args.length === 2 && args[1] === '--json') return { kind: 'metrics', json: true };
    throw new Error(`Unexpected argument: ${args[1]}`);
  }
  if (args[0] === 'config') return parseConfigCommand(args.slice(1));
  if (args[0] === 'logs') return parseLogsCommand(args.slice(1));
  if (args[0] === 'dashboard') {
    if (args.length === 2 && args[1] === 'foreground') return { kind: 'dashboard-foreground' };
    if (args[1] === 'start' || args[1] === 'stop') {
      if (args.length === 2) return { kind: 'dashboard-daemon', action: args[1], json: false };
      throw new Error(`Unexpected argument: ${args[2]}`);
    }
    if (args[1] === 'status') {
      if (args.length === 2) return { kind: 'dashboard-daemon', action: 'status', json: false };
      if (args.length === 3 && args[2] === '--json') return { kind: 'dashboard-daemon', action: 'status', json: true };
      throw new Error(`Unexpected argument: ${args[2]}`);
    }
    throw new Error(args.length === 1 ? 'Missing dashboard action' : `Unknown dashboard action: ${args[1]}`);
  }
  throw new Error(`Unknown command: ${args[0]}`);
}

const NODES_PROXY_USAGE = 'Usage: miobridge nodes proxy <id> [--server <domain>] [--sni <domain>] [--cert-verify strict|insecure|inherit] [--protocols <list>|all] [--name <display-name>] [--clear] [--json]';

function parseNodesProxyCommand(args: readonly string[]): ParsedCommand {
  const nodeId = args[0];
  if (!isOptionValue(nodeId) || !nodeId) throw new Error(NODES_PROXY_USAGE);
  let json = false;
  let clear = false;
  const changes: { -readonly [Key in keyof NodeProxyChanges]: NodeProxyChanges[Key] } = {};
  const value = (index: number): string => {
    const next = args[index + 1];
    // An empty string is a real value here: it clears the field.
    if (!isOptionValue(next)) throw new Error(`${args[index]} requires a value`);
    return next.trim();
  };
  const once = (field: keyof NodeProxyChanges, option: string) => {
    if (field in changes) throw new Error(`${option} was given more than once`);
  };
  for (let index = 1; index < args.length; index += 1) {
    const argument = args[index];
    if (argument === '--json' && !json) json = true;
    else if (argument === '--clear' && !clear) clear = true;
    else if (argument === '--server') { once('server', argument); changes.server = value(index++) || null; }
    else if (argument === '--sni') { once('sni', argument); changes.sni = value(index++) || null; }
    else if (argument === '--name') { once('displayName', argument); changes.displayName = value(index++) || null; }
    else if (argument === '--cert-verify') {
      once('certVerify', argument);
      const policy = value(index++);
      if (policy !== 'strict' && policy !== 'insecure' && policy !== 'inherit' && policy !== '') throw new Error('--cert-verify must be strict, insecure or inherit');
      changes.certVerify = policy === 'strict' || policy === 'insecure' ? policy : null;
    } else if (argument === '--protocols') {
      once('protocols', argument);
      const list = value(index++);
      changes.protocols = list === '' || list === 'all' ? null : list.split(',').map(item => item.trim()).filter(Boolean);
    } else throw new Error(`Unexpected argument: ${argument}`);
  }
  if (clear && Object.keys(changes).length) throw new Error('--clear cannot be combined with other subscription endpoint options');
  return { kind: 'nodes-proxy', nodeId, json, clear, changes };
}

/** Merges a field-wise CLI edit onto the stored settings; validation happens where it is persisted. */
export function mergeNodeProxyChanges(current: NodeProxyConfig | undefined, changes: NodeProxyChanges): Record<string, unknown> {
  const next: Record<string, unknown> = { ...current };
  for (const [field, value] of Object.entries(changes)) {
    if (value === null) delete next[field];
    else next[field] = value;
  }
  return next;
}

export function formatNodeProxy(view: NodeProxyView): string {
  const inherited = '(kernel-reported)';
  return [
    `Node: ${view.id} (${view.name})`,
    `Agent address: ${view.host}`,
    `Server: ${view.proxy?.server ?? inherited}`,
    `SNI: ${view.proxy?.sni ?? inherited}`,
    `Certificate verification: ${view.proxy?.certVerify ?? inherited}`,
    `Protocols: ${view.proxy?.protocols?.join(', ') ?? 'all'}`,
    `Display name: ${view.proxy?.displayName ?? '(location + kernel node name)'}`,
  ].join('\n');
}

function parseConfigCommand(args: readonly string[]): ParsedCommand {
  const action = args[0];
  if (action === 'path' && args.length === 1) return { kind: 'config-path' };
  if (action === 'show') {
    if (args.length === 1) return { kind: 'config-show', json: false };
    if (args.length === 2 && args[1] === '--json') return { kind: 'config-show', json: true };
  }
  if (action === 'get' && isOptionValue(args[1])) {
    if (args.length === 2) return { kind: 'config-get', path: args[1], json: false };
    if (args.length === 3 && args[2] === '--json') return { kind: 'config-get', path: args[1], json: true };
  }
  if (action === 'set' && isOptionValue(args[1]) && typeof args[2] === 'string' && args.length === 3) {
    return { kind: 'config-set', path: args[1], value: parseYaml(args[2]) as unknown };
  }
  if (action === 'validate') {
    let file: string | undefined;
    let json = false;
    for (let index = 1; index < args.length; index += 1) {
      if (args[index] === '--json' && !json) json = true;
      else if (args[index] === '--file' && file === undefined && isOptionValue(args[index + 1])) file = args[++index];
      else throw new Error(`Unexpected argument: ${args[index]}`);
    }
    return { kind: 'config-validate', ...(file ? { file } : {}), json };
  }
  throw new Error(action ? `Unknown config action: ${action}` : 'Missing config action');
}

function parseLogsCommand(args: readonly string[]): ParsedCommand {
  let lines = 200;
  let level: string | undefined;
  let follow = false;
  for (let index = 0; index < args.length; index += 1) {
    if (args[index] === '--follow') follow = true;
    else if (args[index] === '--lines' && isOptionValue(args[index + 1])) {
      lines = Number(args[++index]);
      if (!Number.isInteger(lines) || lines < 1 || lines > 10000) throw new Error('--lines must be an integer from 1 to 10000');
    } else if (args[index] === '--level' && isOptionValue(args[index + 1])) level = args[++index];
    else throw new Error(`Unexpected argument: ${args[index]}`);
  }
  return { kind: 'logs', lines, ...(level ? { level } : {}), follow };
}

function isOptionValue(value: string | undefined): value is string {
  return typeof value === 'string' && !value.startsWith('--');
}

function formatBoolean(value: boolean): string {
  return value ? 'yes' : 'no';
}

export function formatStatus(status: StatusInfo): string {
  const lines = [
    `MioBridge ${status.version}`,
    `${localized('Subscription', '订阅文件')}: ${formatBoolean(status.subscriptionExists)}`,
    `${localized('Raw sources', '原始来源')}: ${formatBoolean(status.rawExists)}`,
    `${localized('Clash config', 'Clash 配置')}: ${formatBoolean(status.clashExists)}`,
    `Mihomo: ${status.mihomoAvailable ? `available (${status.mihomoVersion ?? 'unknown'})` : 'unavailable'}`,
    `${localized('Nodes', '代理节点')}: ${status.nodesCount ?? 0}`,
    `${localized('Uptime', '运行时间')}: ${status.uptime}s`,
  ];
  if (status.subscriptionLastUpdated) lines.push(`${localized('Last update', '上次更新')}: ${status.subscriptionLastUpdated}`);
  return lines.join('\n');
}

export function formatMetrics(metrics: MetricsSnapshot): string {
  const artifact = (name: string, value: { exists: boolean; ageSeconds?: number }) =>
    `${name}: ${value.exists ? `yes${value.ageSeconds === undefined ? '' : ` (${value.ageSeconds}s old)`}` : 'no'}`;
  return [
    `MioBridge ${metrics.version}`,
    `Uptime: ${metrics.uptime}s`,
    `Nodes: ${metrics.onlineNodes}/${metrics.enabledNodes} online`,
    `Sources: ${metrics.sources}`,
    `Proxies: ${metrics.proxies}`,
    `Mihomo: ${metrics.mihomoAvailable ? 'available' : 'unavailable'}`,
    artifact('Raw', metrics.artifacts.raw),
    artifact('Subscription', metrics.artifacts.subscription),
    artifact('Clash', metrics.artifacts.clash),
    ...(metrics.lastGeneration ? [
      `Last generation: ${metrics.lastGeneration.status} at ${metrics.lastGeneration.timestamp}${metrics.lastGeneration.durationMs === undefined ? '' : ` (${metrics.lastGeneration.durationMs}ms)`}`,
    ] : []),
  ].join('\n');
}

export async function runCli(args: readonly string[], dependencies: CliDependencies): Promise<number> {
  let command: ParsedCommand;
  try {
    const extra = await dependencies.extraCommand?.(args);
    if (extra !== undefined) { dependencies.output.stdout(extra); return 0; }
  } catch (error) {
    dependencies.output.stderr(`${localized('Error', '错误')}: ${error instanceof Error ? error.message : String(error)}`);
    return 1;
  }
  try {
    command = parseCommand(args);
  } catch (error) {
    dependencies.output.stderr(`${localized('Error', '错误')}: ${error instanceof Error ? error.message : String(error)}\n${localized('Run "miobridge --help" for usage.', '运行 miobridge --help 查看用法。')}`);
    return 2;
  }

  if (command.kind === 'help') {
    dependencies.output.stdout((cliLanguage() === 'zh' ? chineseHelpText : helpText).replace(CLI_VERSION, dependencies.version ?? CLI_VERSION));
    return 0;
  }
  if (command.kind === 'version') {
    dependencies.output.stdout(dependencies.version ?? CLI_VERSION);
    return 0;
  }

  try {
    if (command.kind === 'auth-credentials') {
      if (!dependencies.configureCredentials) throw new Error('Credential prompt is unavailable');
      await dependencies.configureCredentials(command.mode);
      dependencies.output.stdout(command.mode === 'init'
        ? localized('Administrator login initialized.', '管理员登录已初始化。')
        : localized('Administrator credentials reset. Sign in again on all browsers.', '管理员凭据已重置，请在所有浏览器中重新登录。'));
      return 0;
    }
    if (command.kind === 'setup') {
      if (!dependencies.setup) throw new Error('Setup adapters are unavailable');
      const dependenciesStatus = formatSetupStatus(await dependencies.setup.run({ assumeYes: command.assumeYes }));
      if (!dependencies.localNode) throw new Error('Local node configuration adapters are unavailable');
      const localStatus = await dependencies.localNode.configure({
        assumeYes: command.assumeYes,
        ...(command.localNode === undefined ? {} : { enabled: command.localNode }),
      });
      dependencies.output.stdout(`${dependenciesStatus}\n${formatLocalNodeConfiguration(localStatus)}`);
      return 0;
    }
    if (command.kind === 'nodes-configure') {
      if (!dependencies.localNode) throw new Error('Local node configuration adapters are unavailable');
      dependencies.output.stdout(formatLocalNodeConfiguration(await dependencies.localNode.configure(
        command.localNode === undefined ? {} : { enabled: command.localNode },
      )));
      return 0;
    }
    if (command.kind === 'nodes-agent-config') {
      if (!dependencies.localNode || !dependencies.writeTextFile) throw new Error('Local Agent configuration adapters are unavailable');
      await dependencies.writeTextFile(command.output, await dependencies.localNode.agentConfig());
      dependencies.output.stdout(`Agent configuration written to ${command.output}`);
      return 0;
    }
    if (command.kind === 'nodes-diagnose' || command.kind === 'nodes-repair' || command.kind === 'nodes-migrate-service') {
      if (!dependencies.nodeMaintenance) throw new Error('Node maintenance adapters are unavailable');
      const report = command.kind === 'nodes-migrate-service'
        ? await dependencies.nodeMaintenance.migrate(command.nodeId, command.user)
        : command.kind === 'nodes-repair'
          ? await dependencies.nodeMaintenance.repair(command.nodeId)
          : await dependencies.nodeMaintenance.diagnose(command.nodeId);
      dependencies.output.stdout(command.json ? JSON.stringify(report) : [
        `Node: ${report.nodeId} — ${report.healthy ? 'healthy' : 'needs attention'}`,
        `Service: ${report.serviceMode} · Runtime user: ${report.runtimeUser} · Agent: ${report.version || 'unknown'}`,
        `Checked: ${report.checkedAt}`,
        ...report.checks.map(check => `[${check.status}] ${check.label}: ${check.reason}${check.suggestion ? `\n  Suggestion: ${check.suggestion}` : ''}`),
      ].join('\n'));
      return report.healthy ? 0 : 1;
    }
    if (command.kind === 'nodes-proxy') {
      if (!dependencies.nodeProxy) throw new Error('Node subscription endpoint adapters are unavailable');
      const changed = command.clear || Object.keys(command.changes).length > 0;
      const view = !changed
        ? await dependencies.nodeProxy.read(command.nodeId)
        : await dependencies.nodeProxy.write(command.nodeId, current => command.clear ? undefined : mergeNodeProxyChanges(current, command.changes));
      dependencies.output.stdout(command.json
        ? JSON.stringify({ id: view.id, name: view.name, host: view.host, proxy: view.proxy ?? null })
        : `${formatNodeProxy(view)}${changed ? '\nSaved. Run "miobridge update" to regenerate the subscription artifacts.' : ''}`);
      return 0;
    }
    if (command.kind === 'upgrade') {
      if (!dependencies.maintenance) throw new Error('CLI maintenance adapters are unavailable');
      dependencies.output.stdout(await dependencies.maintenance.upgrade());
      return 0;
    }
    if (command.kind === 'uninstall') {
      if (!dependencies.maintenance) throw new Error('CLI maintenance adapters are unavailable');
      dependencies.output.stdout(await dependencies.maintenance.uninstall(command.purge));
      return 0;
    }
    if (command.kind === 'dashboard-foreground') {
      if (!dependencies.dashboard) throw new Error('Dashboard lifecycle adapters are unavailable');
      const result = await dependencies.dashboard.foreground();
      if (result.exitCode !== 0) dependencies.output.stderr(`Dashboard exited with status ${result.exitCode}`);
      return result.exitCode === 0 ? 0 : 1;
    }
    if (command.kind === 'dashboard-daemon') {
      const daemon = dependencies.dashboard?.daemon;
      if (!daemon) throw new Error('Dashboard daemon adapters are unavailable');
      const result = await daemon(command.action);
      dependencies.output.stdout(command.json ? JSON.stringify(result) : formatDashboardDaemonStatus(result));
      return result.state === 'unsupported' || result.state === 'broken' ? 1 : 0;
    }
    const core = dependencies.createCore();
    if (command.kind === 'update') {
      const result = await core.updateSubscription();
      dependencies.output.stdout(command.json ? JSON.stringify(result) : `${result.message}\nNodes: ${result.nodesCount}\nClash generated: ${formatBoolean(result.clashGenerated)}\nBackup: ${result.backupCreated}${result.warnings?.length ? `\nWarnings:\n${result.warnings.join("\n")}` : ""}`);
      return result.success && result.clashGenerated ? 0 : result.success ? 3 : 1;
    }
    if (command.kind === 'status') {
      const status = await core.getStatus();
      dependencies.output.stdout(command.json ? JSON.stringify(status) : formatStatus(status));
      return 0;
    }
    if (command.kind === 'config-path') dependencies.output.stdout(core.getConfigPath());
    else if (command.kind === 'config-show') {
      const config = core.getEffectiveConfig();
      dependencies.output.stdout(command.json ? JSON.stringify(config) : stringifyYaml(config).trimEnd());
    } else if (command.kind === 'config-get') {
      const value = core.getConfigValue(command.path);
      if (value === null || value === undefined) throw new Error(`配置字段不存在: ${command.path}`);
      dependencies.output.stdout(command.json ? JSON.stringify(value) : formatConfigValue(value));
    } else if (command.kind === 'config-set') {
      const result = await core.setConfigValue(command.path, command.value);
      dependencies.output.stdout(`${result.path} 已保存${result.restartRequired ? '，需要重启 Dashboard 生效' : '并生效'}`);
    } else if (command.kind === 'config-validate') {
      const source = command.file
        ? await (dependencies.readTextFile ? dependencies.readTextFile(command.file) : Promise.reject(new Error('File reader is unavailable')))
        : undefined;
      const validation = core.validateConfig(source);
      dependencies.output.stdout(command.json ? JSON.stringify(validation) : formatValidation(validation));
      return validation.valid ? 0 : 1;
    } else if (command.kind === 'logs') {
      const options = { lines: command.lines, ...(command.level ? { level: command.level } : {}), ...(dependencies.signal ? { signal: dependencies.signal } : {}) };
      if (command.follow) {
        for await (const entry of core.followLocalLogs(options)) dependencies.output.stdout(entry.content);
      } else {
        const result = await core.getLocalLogs(options);
        result.entries.forEach(entry => dependencies.output.stdout(entry.content));
      }
    } else if (command.kind === 'metrics') {
      const metrics = await core.getMetricsSnapshot();
      dependencies.output.stdout(command.json ? JSON.stringify(metrics) : formatMetrics(metrics));
    }
    return 0;
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    if ((command.kind === 'nodes-diagnose' || command.kind === 'nodes-repair' || command.kind === 'nodes-migrate-service' || command.kind === 'nodes-proxy') && command.json) {
      dependencies.output.stdout(JSON.stringify({ success: false, error: message }));
    } else dependencies.output.stderr(`${localized('Error', '错误')}: ${message}`);
    return 1;
  }
}

function formatConfigValue(value: unknown): string {
  if (typeof value === 'string') return value;
  if (typeof value === 'number' || typeof value === 'boolean') return String(value);
  return stringifyYaml(value).trimEnd();
}

function formatValidation(result: ConfigValidationResult): string {
  if (result.valid) return '配置有效';
  return ['配置无效:', ...result.issues.map(issue => `- ${issue.path}: ${issue.message}`)].join('\n');
}
