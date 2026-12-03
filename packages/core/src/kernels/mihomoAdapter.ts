import { randomUUID } from 'node:crypto';
import { join } from 'node:path';
import YAML from 'yaml';
import { isCurrentDefaultTemplate, isPreviousDefaultTemplate } from '../config/templateVersions.js';
import type { RuntimePaths } from '../runtime/runtimePaths.js';
import type { KernelFileSystem, KernelLogger, ProcessRunner } from './ports.js';

export interface MihomoAdapterOptions {
  readonly paths: RuntimePaths;
  readonly process: ProcessRunner;
  readonly fs: KernelFileSystem;
  readonly logger: KernelLogger;
  readonly runtimeDir: string;
  readonly configuredPath?: string;
  readonly envPath?: string;
}
export type ClashProxy = { name: string; type: string; [key: string]: unknown };
interface ProxyConfig extends ClashProxy { server: string; port: number }
export const MIHOMO_RESERVED_NAMES = ['DIRECT', 'REJECT', 'REJECT-DROP', 'PASS', 'PASS-RULE', 'COMPATIBLE', 'GLOBAL'] as const;
const NODE_PLACEHOLDER = '__MIOBRIDGE_NODES__';
const referenceFields = new Set(['dialer-proxy', 'underlying-proxy']);

export function clashProxyReferences(proxy: Record<string, unknown>) {
  return Object.entries(proxy).filter(([field, value]) => value !== '' && referenceFields.has(field.toLowerCase().replaceAll('_', '-')));
}

// Mihomo's certificate verifier decodes a 32-byte hex digest with optional colons.
export function normalizeCertificateFingerprint(value: string): string | null {
  const hex = value.replaceAll(':', '').toLowerCase();
  return /^[0-9a-f]{64}$/.test(hex) ? hex : null;
}

function normalizedBinary(value: string | undefined): string | undefined {
  const trimmed = value?.trim();
  if (!trimmed) return undefined;
  return trimmed.endsWith('/mihomo') || trimmed === 'mihomo' ? trimmed : join(trimmed, 'mihomo');
}

export class MihomoAdapter {
  private executable?: string;
  constructor(private readonly options: MihomoAdapterOptions) {}

  binaryCandidates(): readonly string[] {
    return [...new Set([normalizedBinary(this.options.envPath), normalizedBinary(this.options.configuredPath), ...this.options.paths.binaryCandidates('mihomo')].filter((v): v is string => Boolean(v)))];
  }
  private async findExecutable(): Promise<string | null> {
    for (const candidate of this.binaryCandidates()) if (await this.options.fs.exists(candidate)) return candidate;
    return this.options.process.which('mihomo');
  }
  private processOptions(timeout: number) {
    const dir = this.options.runtimeDir;
    return { timeout, cwd: dir, env: { ...process.env, HOME: dir, XDG_CONFIG_HOME: dir, XDG_CACHE_HOME: dir, XDG_DATA_HOME: dir } };
  }
  async ensureMihomoAvailable(): Promise<boolean> {
    try {
      const executable = await this.findExecutable();
      if (!executable) return false;
      this.executable = executable;
      await this.options.fs.mkdir(this.options.runtimeDir);
      await this.options.process.run(executable, ['-v'], this.processOptions(5000));
      return true;
    } catch (error) {
      this.options.logger.error('检查本地 mihomo 失败', { error: error instanceof Error ? error.message : String(error) });
      return false;
    }
  }
  async checkHealth(): Promise<boolean> { return this.ensureMihomoAvailable(); }
  getTemplatePath(): string { return this.options.paths.templateFile; }
  async getVersion(): Promise<{ version: string; build_time: string; commit: string } | null> {
    try {
      const executable = await this.findExecutable();
      if (!executable) throw new Error('mihomo 不可用');
      const { stdout } = await this.options.process.run(executable, ['-v'], this.processOptions(5000));
      const version = stdout.match(/\bv?\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?\b/)?.[0]
        ?? stdout.match(/Mihomo\s+(?:Meta\s+)?(\S+)/i)?.[1] ?? 'unknown';
      return { version, build_time: new Date().toISOString(), commit: 'unknown' };
    } catch (error) { this.options.logger.error('获取 mihomo 版本失败', { error: String(error) }); return null; }
  }
  async prepareTemplate(source?: string) {
    const document = source === undefined ? await this.loadTemplate() : YAML.parseDocument(source);
    const groups = document.get('proxy-groups', true);
    if (!YAML.isSeq(groups)) throw new Error('Mihomo 模板 proxy-groups 必须是数组');
    const reservedNames: string[] = [...MIHOMO_RESERVED_NAMES];
    for (const group of groups.toJS(document, { maxAliasCount: 50 })) {
      if (typeof group?.name === 'string') reservedNames.push(group.name);
    }
    return {
      reservedNames,
      convertToClashByContent: (content: string) => this.renderContent(content, document.clone()),
      convertToClashByProxies: (proxies: ClashProxy[]) => this.renderClash(proxies, document.clone()),
    };
  }
  convertToClashByProxies(proxies: ClashProxy[]): Promise<string> { return this.renderClash(proxies); }
  convertToClashByContent(content: string): Promise<string> { return this.renderContent(content); }
  private async renderContent(content: string, template?: YAML.Document): Promise<string> {
    const lines = content.split('\n').map(line => line.trim()).filter(Boolean);
    const parsed = lines.map(line => ({ line, proxy: MihomoAdapter.parseProxyUri(line) }));
    const rejected = parsed.filter(item => item.proxy === null);
    if (rejected.length > 0) {
      const protocols = [...new Set(rejected.map(item => item.line.split('://')[0] || 'unknown'))];
      throw new Error(`有 ${rejected.length}/${lines.length} 个代理节点无法转换（协议: ${protocols.join(', ')}）`);
    }
    const proxies = parsed.map(item => item.proxy).filter((value): value is ProxyConfig => value !== null);
    return this.renderClash(proxies, template);
  }
  private async renderClash(input: ClashProxy[], template?: YAML.Document): Promise<string> {
    if (input.length === 0 && !template?.has('x-miobridge-lines')) throw new Error('未找到有效的代理节点');
    // 不同代理可能共用同一显示名（如同机多端口、ps 相同的 vmess），而 mihomo 把重名当非法配置直接拒绝；
    // 为后续重名追加序号，首个保留原名，保证全部节点都能进入产物。
    const used = new Set<string>();
    const nextSuffix = new Map<string, number>();
    const referenced = new Set(input.flatMap(proxy => clashProxyReferences(proxy).map(([, value]) => value)));
    const proxies = input.map(proxy => {
      let name = proxy.name;
      if (used.has(name)) {
        if (referenced.has(name)) throw new Error('代理引用指向了重名节点');
        let suffix = nextSuffix.get(proxy.name) ?? 2;
        do { name = `${proxy.name} ${suffix++}`; } while (used.has(name) || referenced.has(name));
        nextSuffix.set(proxy.name, suffix);
      }
      used.add(name);
      return name === proxy.name ? proxy : { ...proxy, name };
    });
    const names = proxies.map(proxy => proxy.name);
    const document = template ?? await this.loadTemplate(true);
    document.set('proxies', proxies);
    const edited = document.has('x-miobridge-lines');
    this.injectProxyNames(document, names, edited);
    document.delete('x-miobridge-lines');
    document.delete('x-miobridge-policy');
    const yaml = document.toString({ lineWidth: 0 });
    const output = `# Clash 配置文件\n# 由 miobridge 生成，mihomo 可用时自动验证\n# 生成时间: ${new Date().toISOString()}\n# 节点数量: ${proxies.length}\n\n${yaml}`;
    await this.validate(output);
    return output;
  }
  private async loadTemplate(temporaryConversion = false): Promise<YAML.Document.Parsed> {
    const userTemplate = join(this.options.paths.baseDir, 'template.user.yaml');
    let path = await this.options.fs.exists(userTemplate) ? userTemplate : this.getTemplatePath();
    if (!await this.options.fs.exists(path)) {
      throw new Error(`Mihomo YAML 模板不存在: ${path}；请重新安装 MioBridge 或创建该文件`);
    }
    let source = await this.options.fs.readFile(path);
    // A one-shot text conversion must not refer to the selected lines of the published subscription.
    if (temporaryConversion && path === userTemplate && YAML.parseDocument(source).has('x-miobridge-lines')) {
      path = this.getTemplatePath();
      source = await this.options.fs.readFile(path);
    }
    if (path !== userTemplate && isPreviousDefaultTemplate(source)) {
      const staged = `${path}.new`;
      if (await this.options.fs.exists(staged)) {
        const candidate = await this.options.fs.readFile(staged).catch(() => undefined);
        if (candidate !== undefined && isCurrentDefaultTemplate(candidate)) source = candidate;
      }
    }
    const document = YAML.parseDocument(source, { prettyErrors: true, uniqueKeys: true });
    if (document.errors.length > 0) throw new Error(`Mihomo 模板 YAML 无效: ${document.errors[0]?.message}`);
    const value = document.toJS({ maxAliasCount: 50 }) as unknown;
    if (!value || typeof value !== 'object' || Array.isArray(value)) throw new Error('Mihomo 模板根节点必须是对象');
    const config = value as Record<string, unknown>;
    if ('proxies' in config) throw new Error('Mihomo 模板字段 proxies 由 MioBridge 动态管理，请从模板中删除');
    if (!Array.isArray(config['proxy-groups']) || config['proxy-groups'].length === 0) {
      throw new Error('Mihomo 模板 proxy-groups 必须是非空数组');
    }
    if (!Array.isArray(config.rules) || config.rules.length === 0
      || config.rules.some(rule => typeof rule !== 'string' || !rule.trim())) {
      throw new Error('Mihomo 模板 rules 必须是非空字符串数组');
    }
    return document;
  }
  private injectProxyNames(document: YAML.Document, names: readonly string[], edited: boolean): void {
    const groups = document.get('proxy-groups', true);
    if (!YAML.isSeq(groups)) throw new Error('Mihomo 模板 proxy-groups 必须是数组');
    let placeholders = 0;
    for (const group of groups.items) {
      if (!YAML.isMap(group)) throw new Error('Mihomo 模板 proxy-groups 的每一项必须是对象');
      const members = group.get('proxies', true);
      if (!YAML.isSeq(members)) throw new Error('Mihomo 模板中每个策略组的 proxies 必须是数组');
      for (let index = members.items.length - 1; index >= 0; index -= 1) {
        const member = members.items[index];
        if (!YAML.isScalar(member) || member.value !== NODE_PLACEHOLDER) continue;
        members.items.splice(index, 1, ...names.map(name => document.createNode(name)));
        placeholders += 1;
      }
      // Mihomo rejects a static group with no members. Its dynamic group syntax accepts
      // an empty result. This filter cannot match any proxy, including future additions.
      if (edited && !members.items.length && !group.has('use') &&
          !['include-all', 'include-all-proxies', 'include-all-providers'].some(key => group.get(key) === true)) {
        group.set('include-all-proxies', true);
        group.set('filter', 'a^');
      }
    }
    if (!edited && placeholders === 0) {
      throw new Error(`Mihomo 模板至少需要一个 ${NODE_PLACEHOLDER} 节点占位符`);
    }
  }
  static parseProxyUri(line: string): ProxyConfig | null {
    try {
      if (line.startsWith('vmess://')) {
        const v = JSON.parse(Buffer.from(line.slice(8), 'base64').toString()) as Record<string, string>;
        const network = v.net || 'tcp';
        // vmess 分享 JSON 历来不带校验字段，缺省保持跳过校验；只有来源显式声明时才按声明执行。
        const declared: unknown = v.insecure ?? v.allowInsecure;
        const skipCertVerify = declared === undefined || declared === '' || ['1', 'true'].includes(String(declared));
        const proxy: ProxyConfig = { name: v.ps || `vmess-${v.add}`, type: 'vmess', server: v.add!, port: Number(v.port), uuid: v.id, alterId: Number(v.aid) || 0, cipher: v.scy || 'auto', network, tls: v.tls === 'tls', 'skip-cert-verify': skipCertVerify };
        if (v.sni) proxy.servername = v.sni;
        if (v.fp) proxy['client-fingerprint'] = v.fp;
        if (v.alpn) proxy.alpn = v.alpn.split(',');
        if (v.udp !== undefined) proxy.udp = ['1', 'true'].includes(String(v.udp));
        if (network === 'grpc') proxy['grpc-opts'] = { 'grpc-service-name': v.path || '' };
        if (network === 'ws') proxy['ws-opts'] = { path: v.path || '/', ...(v.host ? { headers: { Host: v.host } } : {}) };
        return proxy;
      }
      const protocol = line.split('://')[0];
      if (!['vless', 'trojan', 'hysteria2', 'hy2', 'tuic', 'ss'].includes(protocol!)) return null;
      const url = new URL(protocol === 'hy2' ? line.replace(/^hy2:/, 'hysteria2:') : line);
      const type = protocol === 'hy2' ? 'hysteria2' : protocol!;
      const proxy: ProxyConfig = { name: decodeURIComponent(url.hash.slice(1)) || `${type}-${url.hostname}`, type, server: url.hostname.replace(/^\[|\]$/g, ''), port: Number(url.port) || 443 };
      const insecure = ['insecure', 'allowInsecure', 'allow_insecure', 'skip-cert-verify'].some(key => ['1', 'true'].includes(url.searchParams.get(key) ?? ''));
      const network = url.searchParams.get('type') || 'tcp';
      if (type === 'vless') {
        const security = url.searchParams.get('security') || 'none';
        Object.assign(proxy, { uuid: decodeURIComponent(url.username), network, tls: security === 'tls' || security === 'reality', 'skip-cert-verify': insecure });
        const flow = url.searchParams.get('flow'); if (flow) proxy.flow = flow;
        if (security === 'reality') {
          proxy['client-fingerprint'] = url.searchParams.get('fp') || 'chrome';
          proxy['reality-opts'] = { 'public-key': url.searchParams.get('pbk') || '', 'short-id': url.searchParams.get('sid') || '' };
        }
      }
      else if (type === 'tuic') Object.assign(proxy, { uuid: decodeURIComponent(url.username), password: decodeURIComponent(url.password), 'skip-cert-verify': insecure });
      else if (type === 'ss') {
        const credentials = url.password ? `${decodeURIComponent(url.username)}:${decodeURIComponent(url.password)}`
          : Buffer.from(decodeURIComponent(url.username), 'base64').toString();
        const separator = credentials.indexOf(':');
        if (separator < 1) return null;
        Object.assign(proxy, { cipher: credentials.slice(0, separator), password: credentials.slice(separator + 1) });
      }
      else {
        const credential = type === 'hysteria2' && url.password ? `${url.username}:${url.password}` : url.username;
        Object.assign(proxy, { password: decodeURIComponent(credential), ...(type === 'trojan' ? { network } : {}), 'skip-cert-verify': insecure });
      }
      if (url.searchParams.has('udp')) proxy.udp = ['1', 'true'].includes(url.searchParams.get('udp')!);
      const fingerprint = url.searchParams.get('fp');
      if (fingerprint && (type === 'trojan' || type === 'vless')) proxy['client-fingerprint'] = fingerprint;
      const sni = url.searchParams.get('sni') ?? (type === 'vless' ? url.searchParams.get('servername') : null);
      if (sni) proxy[type === 'vless' ? 'servername' : 'sni'] = sni;
      const alpn = url.searchParams.get('alpn'); if (alpn) proxy.alpn = alpn.split(',').filter(Boolean);
      if (type === 'hysteria2') {
        if (url.searchParams.has('mport')) proxy.ports = url.searchParams.get('mport');
        const pins = url.searchParams.getAll('pinSHA256');
        if (pins.length) {
          // Hysteria share links also permit hyphen-separated certificate bytes.
          const pin = normalizeCertificateFingerprint(pins[0]!.replaceAll('-', ''));
          if (pins.length !== 1 || !pin) return null;
          proxy.fingerprint = pin;
        }
        const obfs = url.searchParams.get('obfs'); if (obfs) proxy.obfs = obfs;
        const obfsPassword = url.searchParams.get('obfs-password') || url.searchParams.get('obfs_password'); if (obfsPassword) proxy['obfs-password'] = obfsPassword;
        const up = url.searchParams.get('up') || url.searchParams.get('upmbps'); if (up) proxy.up = up;
        const down = url.searchParams.get('down') || url.searchParams.get('downmbps'); if (down) proxy.down = down;
      }
      if (type === 'tuic') {
        const relay = url.searchParams.get('udp_relay_mode'); if (relay) proxy['udp-relay-mode'] = relay;
        const congestion = url.searchParams.get('congestion_control') || url.searchParams.get('congestion-controller'); if (congestion) proxy['congestion-controller'] = congestion;
      }
      if (network === 'ws') proxy['ws-opts'] = { path: url.searchParams.get('path') || '/', ...(url.searchParams.get('host') ? { headers: { Host: url.searchParams.get('host')! } } : {}) };
      if (network === 'grpc') proxy['grpc-opts'] = { 'grpc-service-name': url.searchParams.get('serviceName') || url.searchParams.get('service_name') || '' };
      return proxy;
    } catch { return null; }
  }
  private async validate(config: string): Promise<void> {
    const executable = this.executable ?? await this.findExecutable();
    // 校验是可选增强，不是生成的前置：mihomo 不存在就跳过校验、保留已生成的配置，
    // 而非让整个 Clash 生成失败。mihomo 存在却校验不过（配置真非法）才向上抛错。
    if (!executable) { this.options.logger.warn('mihomo 不可用，跳过 Clash 配置校验'); return; }
    const configDir = this.options.paths.managedPath('mihomo');
    const temp = join(configDir, 'temp-config-' + randomUUID() + '.yaml');
    await this.options.fs.mkdir(this.options.runtimeDir);
    if (configDir !== this.options.runtimeDir) await this.options.fs.mkdir(configDir);
    await this.options.fs.writeFile(temp, config);
    // 首次校验需下载 geodata（GEOSITE/GEOIP 规则的前置），30s 常不够；下载完成后有缓存，后续校验秒回。
    try { await this.options.process.run(executable, ['-d', this.options.runtimeDir, '-t', '-f', temp], this.processOptions(120_000)); }
    catch (error) { throw new Error(`配置验证失败: ${error instanceof Error ? error.message : String(error)}`); }
    finally { await this.options.fs.remove(temp); }
  }

  async testConversion(): Promise<{ success: boolean; message: string; version?: string }> {
    try {
      const available = await this.ensureMihomoAvailable();
      if (!available) return { success: false, message: 'mihomo 不可用' };
      const versionInfo = await this.getVersion();
      return { success: true, message: 'mihomo 转换正常', ...(versionInfo?.version ? { version: versionInfo.version } : {}) };
    } catch (error) {
      return { success: false, message: `测试失败: ${error instanceof Error ? error.message : String(error)}` };
    }
  }
}
