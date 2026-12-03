import { readFileSync } from 'node:fs';
import { delimiter, join, resolve } from 'node:path';
import { describe, expect, it } from 'vitest';
import YAML from 'yaml';
import {
  MihomoAdapter,
  SingBoxAdapter,
  buildClashSubscription,
  buildClashSubscriptionResult,
  createRuntimePaths,
  type KernelFileSystem,
  type ProcessOptions,
  type ProcessRunner,
} from '../../src/index.js';

const logger = { debug() {}, info() {}, warn() {}, error() {} };
const defaultMihomoTemplate = readFileSync(
  resolve(import.meta.dirname, '../../resources/template.yaml'),
  'utf8',
);

class MemoryFs implements KernelFileSystem {
  readonly files = new Map<string, string>();
  readonly directories = new Set<string>();
  async exists(path: string) { return this.files.has(path); }
  async mkdir(path: string) { this.directories.add(path); }
  async readFile(path: string) { return this.files.get(path) ?? ''; }
  async writeFile(path: string, content: string) { this.files.set(path, content); }
  async remove(path: string) { this.files.delete(path); }
}

class FakeProcess implements ProcessRunner {
  readonly calls: Array<{ command: string; args: readonly string[]; options: ProcessOptions }> = [];
  constructor(private readonly found: string | null = null) {}
  async run(command: string, args: readonly string[], options: ProcessOptions) {
    this.calls.push({ command, args, options });
    if (args[0] === '-v') return { stdout: 'Mihomo v1.19.3', stderr: '' };
    if (args[0] === 'help') return { stdout: 'url [name] URL information', stderr: '' };
    if (args[0] === 'url') return { stdout: `${args[1]}://node\n`, stderr: '' };
    return { stdout: 'ok', stderr: '' };
  }
  async which() { return this.found; }
}

function seedMihomoTemplate(fs: MemoryFs, path: string): void {
  fs.files.set(path, defaultMihomoTemplate);
}

describe('source normalization', () => {
  it('preserves exact-url deduplication and collision-safe names', () => {
    const first = { url: 'vless://id@a:443#node', kernel: 'sing-box' as const, nodeId: 'a', location: '香港' };
    const second = { url: 'vless://id2@b:443#node', kernel: 'xray' as const, nodeId: 'b', location: '香港' };
    const output = decodeURIComponent(buildClashSubscription([first, first, second]));
    expect(output.split('\n')).toHaveLength(2);
    expect(output.split('\n').map(line => line.split('#')[1])).toEqual(['香港 node', '香港 node 2']);
    expect(output.split('\n').every(line => !line.split('#')[1]!.includes('://'))).toBe(true);
  });

  it('isolates malformed VMess without exposing unrelated sources', () => {
    const result = buildClashSubscriptionResult([
      { url: 'vmess://not-json', kernel: 'xray', nodeId: 'broken', location: '香港' },
      { url: 'trojan://secret@ok:443#usable', kernel: 'sing-box', nodeId: 'ok', location: '日本' },
    ]);
    expect(result.content).toContain('trojan://secret@ok:443');
    expect(result.errors[0]).toContain('broken');
  });
});

describe('kernel adapters', () => {
  it('runs sing-box with argument arrays and retains source ordering', async () => {
    const process = new FakeProcess();
    const adapter = new SingBoxAdapter({ process, logger, configs: ['a', 'b'], requestTimeout: 1234 });
    expect(await adapter.extractNodeUrls()).toEqual(['a://node', 'b://node']);
    expect(process.calls.map(call => call.args)).toEqual([['help'], ['url', 'a'], ['url', 'b']]);
  });

  it('uses RuntimePaths precedence when resolving sing-box', async () => {
    const paths = createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: '/state', PATH: '/one' }, applicationRoot: '/app' });
    const process = new FakeProcess();
    const adapter = new SingBoxAdapter({ process, logger, paths, configs: [], requestTimeout: 1234 });
    expect(await adapter.isAvailable()).toBe(true);
    expect(process.calls[0]?.command).toBe(paths.binaryCandidates('sing-box')[0]);
  });

  it('skips an official sing-box core that does not provide the 233boy url command', async () => {
    const paths = createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: '/state', PATH: '/usr/local/bin' } });
    const [managedSingBox, pathSingBox] = paths.binaryCandidates('sing-box');
    const calls: string[] = [];
    const process: ProcessRunner = {
      async run(command, args) {
        calls.push(`${command} ${args.join(' ')}`);
        if (command === managedSingBox) return { stdout: 'Usage: sing-box [command]', stderr: '' };
        return { stdout: 'url [name] URL information', stderr: '' };
      },
      async which() { return null; },
    };
    const adapter = new SingBoxAdapter({ process, logger, paths, configs: [], requestTimeout: 1234 });
    expect(await adapter.isAvailable()).toBe(true);
    expect(calls).toEqual([
      `${managedSingBox} help`,
      `${pathSingBox} help`,
    ]);
  });

  it.each(['/repo', '/tmp/unrelated'])('uses managed, explicit repository, then PATH candidates independent of cwd (%s)', async () => {
    const paths = createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: '/state', PATH: ['/one', '/two'].join(delimiter) }, applicationRoot: '/app' });
    const adapter = new MihomoAdapter({ paths, process: new FakeProcess(), fs: new MemoryFs(), logger, runtimeDir: '/runtime' });
    expect(adapter.binaryCandidates()).toEqual([
      join(resolve('/state'), 'bin', 'mihomo'),
      join(resolve('/app'), 'bin', 'mihomo'),
      join('/one', 'mihomo'),
      join('/two', 'mihomo'),
    ]);
  });

  it('validates generated YAML with unchanged mihomo arguments and removes the temporary file', async () => {
    const paths = createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: '/state', PATH: '' }, applicationRoot: '/app' });
    const fs = new MemoryFs();
    seedMihomoTemplate(fs, paths.templateFile);
    fs.files.set(paths.binaryCandidates('mihomo')[0]!, 'binary');
    const process = new FakeProcess();
    const adapter = new MihomoAdapter({ paths, process, fs, logger, runtimeDir: '/runtime' });
    const output = await adapter.convertToClashByContent('vless://id@example.com:443?type=tcp&security=tls#node');
    const tempConfig = process.calls.at(-1)!.args[4]!;
    expect(fs.directories.has('/runtime')).toBe(true);
    expect(tempConfig).toMatch(/mihomo[/\\]temp-config-[a-f0-9-]+\.yaml$/);
    expect(YAML.parse(output).proxies[0]).toMatchObject({ name: 'node', type: 'vless' });
    expect(fs.files.get(paths.templateFile)).toBe(defaultMihomoTemplate);
    expect(process.calls.at(-1)?.args).toEqual(['-d', '/runtime', '-t', '-f', tempConfig]);
    expect(fs.files.has(tempConfig)).toBe(false);
  });

  it('renders native objects through both adapter entry points and reuses a prepared template', async () => {
    const paths = createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: '/state', PATH: '' } });
    const fs = new MemoryFs();
    seedMihomoTemplate(fs, paths.templateFile);
    const process = new FakeProcess('/bin/mihomo');
    const adapter = new MihomoAdapter({ paths, process, fs, logger, runtimeDir: '/runtime' });
    const prepared = await adapter.prepareTemplate();
    const proxy = { name: 'tunnel', type: 'wireguard', peers: [{ 'allowed-ips': ['::/0'], endpoint: 'edge.example:51820' }] };
    const second = { name: 'tunnel', type: 'direct' };
    const nodes = [proxy, second];
    const direct = await adapter.convertToClashByProxies(nodes);
    fs.files.delete(paths.templateFile);
    const fromTemplate = await prepared.convertToClashByProxies(nodes);
    for (const output of [direct, fromTemplate]) {
      const config = YAML.parse(output);
      expect(config.proxies).toEqual([proxy, { ...second, name: 'tunnel 2' }]);
      expect(config['proxy-groups'].some((group: { proxies: string[] }) => group.proxies.includes('tunnel 2'))).toBe(true);
    }
    expect(second.name).toBe('tunnel');
    const next = YAML.parse(await prepared.convertToClashByProxies([{ name: 'next', type: 'direct' }]));
    expect(JSON.stringify(next['proxy-groups'])).not.toContain('tunnel');
    expect(process.calls.filter(call => call.args.includes('-t'))).toHaveLength(3);
    await expect(prepared.convertToClashByProxies([])).rejects.toThrow('未找到有效的代理节点');
  });

  it('protects referenced names when called directly with duplicates', async () => {
    const paths = createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: '/state', PATH: '' } });
    const fs = new MemoryFs();
    seedMihomoTemplate(fs, paths.templateFile);
    const adapter = new MihomoAdapter({ paths, fs, process: new FakeProcess(), logger, runtimeDir: '/runtime' });
    const first = { name: 'Hop', type: 'socks5', server: 'one.example', port: 1080 };
    const second = { ...first, server: 'two.example' };
    const target = { ...first, name: 'Hop 2', server: 'target.example' };
    const via = { ...first, name: 'Exit', 'dialer-proxy': 'Hop 2' };
    const output = YAML.parse(await adapter.convertToClashByProxies([first, second, target, via]));
    expect(output.proxies).toEqual([first, { ...second, name: 'Hop 3' }, target, via]);
    await expect(adapter.convertToClashByProxies([first, second, { ...via, 'dialer-proxy': 'Hop' }])).rejects.toThrow('重名');
  });

  it('reads user-maintained YAML rules and preserves template comments in the generated artifact', async () => {
    const paths = createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: '/state', PATH: '' }, applicationRoot: '/app' });
    const fs = new MemoryFs();
    const source = [
      '# 用户自定义规则',
      'mode: rule',
      'dns:',
      '  enable: false',
      'proxy-groups:',
      '  - name: custom',
      '    type: select',
      '    proxies:',
      '      - __MIOBRIDGE_NODES__',
      'rules:',
      '  - DOMAIN,custom.example,DIRECT',
      '  - MATCH,🐟 漏网之鱼',
      '',
    ].join('\n');
    fs.files.set(paths.templateFile, source);
    const adapter = new MihomoAdapter({ paths, process: new FakeProcess(), fs, logger, runtimeDir: '/runtime' });
    const output = await adapter.convertToClashByContent('trojan://secret@ok.example:443#ok');

    expect(output).toContain('# 用户自定义规则');
    expect(YAML.parse(output)).toMatchObject({
      dns: { enable: false },
      rules: ['DOMAIN,custom.example,DIRECT', 'MATCH,🐟 漏网之鱼'],
      proxies: [{ name: 'ok' }],
    });
    expect(fs.files.get(paths.templateFile)).toBe(source);
  });

  it('rejects invalid or dynamically managed fields in the Mihomo YAML template', async () => {
    const paths = createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: '/state', PATH: '' }, applicationRoot: '/app' });
    const fs = new MemoryFs();
    const adapter = new MihomoAdapter({ paths, process: new FakeProcess(), fs, logger, runtimeDir: '/runtime' });
    fs.files.set(paths.templateFile, 'rules: [MATCH,DIRECT\n');
    await expect(adapter.convertToClashByContent('trojan://secret@ok.example:443#ok')).rejects.toThrow('模板 YAML 无效');

    fs.files.set(paths.templateFile, 'rules:\n  - MATCH,DIRECT\nproxies: []\n');
    await expect(adapter.convertToClashByContent('trojan://secret@ok.example:443#ok')).rejects.toThrow('proxies 由 MioBridge 动态管理');
  });

  it('requires the installed template.yaml instead of generating rules in code', async () => {
    const paths = createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: '/state', PATH: '' }, applicationRoot: '/app' });
    const adapter = new MihomoAdapter({ paths, process: new FakeProcess(), fs: new MemoryFs(), logger, runtimeDir: '/runtime' });
    await expect(adapter.convertToClashByContent('trojan://secret@ok.example:443#ok'))
      .rejects.toThrow('template.yaml');
  });

  it('preserves Reality and WebSocket parameters and uses safe default routing rules', async () => {
    const paths = createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: '/state', PATH: '' }, applicationRoot: '/app' });
    const fs = new MemoryFs();
    seedMihomoTemplate(fs, paths.templateFile);
    fs.files.set('/state/bin/mihomo', 'binary');
    const adapter = new MihomoAdapter({ paths, process: new FakeProcess(), fs, logger, runtimeDir: '/runtime' });
    const output = YAML.parse(await adapter.convertToClashByContent(
      'vless://id@example.com:443?type=ws&security=reality&sni=ai.example&pbk=public&sid=abcd&flow=xtls-rprx-vision&path=%2Fws&host=cdn.example#reality',
    ));
    expect(output.proxies[0]).toMatchObject({
      type: 'vless', tls: true, flow: 'xtls-rprx-vision',
      'reality-opts': { 'public-key': 'public', 'short-id': 'abcd' },
      'ws-opts': { path: '/ws', headers: { Host: 'cdn.example' } },
    });
    expect(output.rules).toContain('GEOIP,CN,DIRECT,no-resolve');
    expect(output.rules).toContain('IP-CIDR6,fc00::/7,DIRECT,no-resolve');
    expect(output.rules).not.toContain('IP-CIDR,17.0.0.0/8,DIRECT');
  });

  it('renders every input node into the complete Clash template without replacing routing rules', async () => {
    const paths = createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: '/state', PATH: '' }, applicationRoot: '/app' });
    const fs = new MemoryFs();
    seedMihomoTemplate(fs, paths.templateFile);
    fs.files.set(paths.binaryCandidates('mihomo')[0]!, 'binary');
    const process = new FakeProcess();
    const adapter = new MihomoAdapter({ paths, process, fs, logger, runtimeDir: '/runtime' });
    const output = YAML.parse(await adapter.convertToClashByContent([
      'hysteria2://password@hy.example:443?sni=hy.example&alpn=h3#hy2',
      'trojan://password@trojan.example:443?sni=trojan.example#trojan',
    ].join('\n')));

    expect(output.proxies).toHaveLength(2);
    expect(output).toMatchObject({
      ipv6: true,
      dns: { enable: true, ipv6: true, 'enhanced-mode': 'fake-ip' },
      sniffer: {
        enable: true,
        'force-dns-mapping': true,
        'parse-pure-ip': true,
        'override-destination': true,
      },
    });
    expect(output['proxy-groups'].map((group: any) => group.name)).toEqual([
      '🚀 节点选择', '🤖 AI 服务', '🔎 Google / Gemini', '♻️ 自动选择', '🔯 故障转移', '🔮 负载均衡', '🎯 全球直连', '🐟 漏网之鱼',
    ]);
    expect(output['proxy-groups'][0].proxies).toEqual(expect.arrayContaining(['hy2', 'trojan']));
    expect(output.rules).toContain('GEOSITE,category-ai-!cn,🤖 AI 服务');
    expect(output.rules).toEqual(expect.arrayContaining([
      'DOMAIN-SUFFIX,anthropic.com,🤖 AI 服务',
      'DOMAIN-SUFFIX,claude.ai,🤖 AI 服务',
      'DOMAIN-SUFFIX,chatgpt.com,🤖 AI 服务',
      'DOMAIN-SUFFIX,gemini.google.com,🔎 Google / Gemini',
      'DOMAIN,appsgenaiserver-pa.googleapis.com,🔎 Google / Gemini',
      'DOMAIN,webchannel-alkalimakersuite-pa.clients6.google.com,🔎 Google / Gemini',
      'DOMAIN,cloudcode-pa.googleapis.com,🔎 Google / Gemini',
      'DOMAIN,aiplatform.googleapis.com,🔎 Google / Gemini',
      'DOMAIN,notebooklm-pa.googleapis.com,🔎 Google / Gemini',
      'DOMAIN,antigravity-pa.googleapis.com,🔎 Google / Gemini',
      'DOMAIN-SUFFIX,antigravity-unleash.goog,🔎 Google / Gemini',
      'GEOSITE,google,🔎 Google / Gemini',
      'GEOSITE,private,DIRECT',
      'GEOSITE,cn,DIRECT',
    ]));
    expect(output['proxy-groups'].find((group: { name: string }) => group.name === '🔎 Google / Gemini')).toMatchObject({
      type: 'select', proxies: ['♻️ 自动选择', '🔯 故障转移', '🚀 节点选择', 'hy2', 'trojan'],
    });
    expect(output.rules).not.toContain('AND,((GEOSITE,google),(GEOSITE,category-ai-!cn)),🔎 Google / Gemini');
    const orderedRules = [
      'DOMAIN-SUFFIX,local,DIRECT',
      'IP-CIDR,192.168.0.0/16,DIRECT,no-resolve',
      'IP-CIDR6,fe80::/10,DIRECT,no-resolve',
      'GEOSITE,category-ads-all,REJECT',
      'GEOSITE,private,DIRECT',
      'DOMAIN-SUFFIX,gemini.google.com,🔎 Google / Gemini',
      'GEOSITE,google,🔎 Google / Gemini',
      'GEOSITE,category-ai-!cn,🤖 AI 服务',
      'GEOSITE,microsoft@cn,DIRECT',
      'GEOSITE,apple-cn,DIRECT',
      'GEOSITE,steam@cn,DIRECT',
      'GEOSITE,category-games@cn,DIRECT',
      'GEOSITE,cn,DIRECT',
      'GEOIP,CN,DIRECT,no-resolve',
      'MATCH,🐟 漏网之鱼',
    ];
    expect(output.rules.filter((rule: string) => orderedRules.includes(rule))).toEqual(orderedRules);
    expect(output.rules.indexOf('DOMAIN-SUFFIX,claude.ai,🤖 AI 服务'))
      .toBeLessThan(output.rules.indexOf('GEOSITE,cn,DIRECT'));
    expect(output.rules.indexOf('GEOSITE,cn,DIRECT'))
      .toBeLessThan(output.rules.indexOf('GEOSITE,github,🚀 节点选择'));
    expect(output.rules.indexOf('GEOSITE,cn,DIRECT'))
      .toBeLessThan(output.rules.indexOf('GEOSITE,category-dev,🚀 节点选择'));
    expect(output.rules.indexOf('GEOSITE,cn,DIRECT'))
      .toBeLessThan(output.rules.indexOf('GEOIP,CN,DIRECT,no-resolve'));
    expect(output.rules.at(-1)).toBe('MATCH,🐟 漏网之鱼');
    // 首次校验可能要下载 geodata（GEOSITE 规则前置），30s 不够。
    expect(process.calls.at(-1)?.options.timeout).toBe(120_000);
  });

  it('suffixes duplicate proxy names so mihomo does not reject the whole config', async () => {
    const paths = createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: '/state', PATH: '' }, applicationRoot: '/app' });
    const fs = new MemoryFs();
    seedMihomoTemplate(fs, paths.templateFile);
    fs.files.set('/state/bin/mihomo', 'binary');
    const adapter = new MihomoAdapter({ paths, process: new FakeProcess(), fs, logger, runtimeDir: '/runtime' });
    // 同机多端口、ps 相同的 vmess 是真实场景（233boy 多协议脚本）——名字相同但确为不同代理。
    const vmess = (port: number, id: string) => `vmess://${Buffer.from(JSON.stringify({ v: 2, ps: 'same-name', add: 'dup.example', port: String(port), id, aid: '0', net: 'tcp' })).toString('base64')}`;
    const output = YAML.parse(await adapter.convertToClashByContent([vmess(3689, 'id-a'), vmess(41423, 'id-b'), 'trojan://secret@dup.example:443#same-name'].join('\n')));
    const names = output.proxies.map((proxy: any) => proxy.name);
    expect(names).toEqual(['same-name', 'same-name 2', 'same-name 3']);
    for (const group of output['proxy-groups'].filter((g: any) => g.proxies.includes('same-name'))) {
      expect(group.proxies).toEqual(expect.arrayContaining(names));
    }
  });

  it('keeps proxy groups acyclic — mihomo rejects mutually referencing groups as a loop', async () => {
    const paths = createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: '/state', PATH: '' }, applicationRoot: '/app' });
    const fs = new MemoryFs();
    seedMihomoTemplate(fs, paths.templateFile);
    fs.files.set('/state/bin/mihomo', 'binary');
    const adapter = new MihomoAdapter({ paths, process: new FakeProcess(), fs, logger, runtimeDir: '/runtime' });
    const output = YAML.parse(await adapter.convertToClashByContent('trojan://secret@ok.example:443#ok'));
    const groups = new Map<string, string[]>(output['proxy-groups'].map((g: any) => [g.name, g.proxies]));
    // AI 组引用主选组是刻意保留的回退方向；反向引用会成环，曾让 mihomo 拒绝整份配置。
    expect(groups.get('🤖 AI 服务')).toContain('🚀 节点选择');
    expect(groups.get('🚀 节点选择')).not.toContain('🤖 AI 服务');
    // 通用环检测：沿组间引用走一遍，任何组不可达自身。
    const reaches = (from: string, target: string, seen = new Set<string>()): boolean => {
      if (seen.has(from)) return false;
      seen.add(from);
      return (groups.get(from) ?? []).some(member => member === target || (groups.has(member) && reaches(member, target, seen)));
    };
    for (const name of groups.keys()) expect({ group: name, cyclic: reaches(name, name) }).toEqual({ group: name, cyclic: false });
  });

  it('rejects a partial conversion instead of publishing fewer proxies than the input', async () => {
    const paths = createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: '/state', PATH: '' }, applicationRoot: '/app' });
    const fs = new MemoryFs();
    fs.files.set('/state/bin/mihomo', 'binary');
    const adapter = new MihomoAdapter({ paths, process: new FakeProcess(), fs, logger, runtimeDir: '/runtime' });
    await expect(adapter.convertToClashByContent([
      'trojan://password@ok.example:443#ok',
      'wireguard://unsupported@example:443#not-silently-dropped',
    ].join('\n'))).rejects.toThrow('1/2 个代理节点无法转换');
  });

  it('falls back to PATH discovery and reports mihomo availability', async () => {
    const paths = createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: '/state', PATH: '' } });
    const process = new FakeProcess('/usr/bin/mihomo');
    const adapter = new MihomoAdapter({ paths, process, fs: new MemoryFs(), logger, runtimeDir: '/runtime' });
    expect(await adapter.ensureMihomoAvailable()).toBe(true);
    expect(process.calls[0]?.command).toBe('/usr/bin/mihomo');
  });
});
