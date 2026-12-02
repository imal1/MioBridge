import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { parse } from 'yaml';
import { createNodeCore, type NodeCoreComposition } from '../../src/index.js';
import { createNodeDashboardDependencies } from '../../src/dashboard/server/nodeDependencies.js';

const roots: string[] = [];
afterEach(async () => Promise.all(roots.splice(0).map(root => rm(root, { recursive: true, force: true }))));

// 233boy 管理脚本的导出：公网 IP + 固定跳过校验。
const TROJAN = 'trojan://secret@203.0.113.7:8443?type=tcp&security=tls&allowInsecure=1&insecure=1#233boy-trojan-203.0.113.7';
const HYSTERIA2 = 'hysteria2://secret@203.0.113.7:8444?alpn=h3&insecure=1#233boy-hysteria2-203.0.113.7';

function compose(baseDir: string) {
  const composition: NodeCoreComposition = createNodeCore({
    platformBaseDir: baseDir,
    env: { PATH: '' },
    // 本机节点登记后，来源经由它的 Agent 采集而不再直接读取本机内核；这里代替 Agent，
    // 并按聚合层的约定为每条来源附上该节点当前的出口设置。
    remote: {
      async collectRemoteNodeSources() {
        const node = (await composition.repository.list()).find(item => item.id === 'local');
        return {
          sources: node ? [TROJAN, HYSTERIA2].map(url => ({
            url, kernel: 'sing-box' as const, nodeId: node.id, location: node.location, ...(node.proxy ? { proxy: node.proxy } : {}),
          })) : [],
          errors: [],
        };
      },
    },
  });
  return { composition, operations: createNodeDashboardDependencies(composition).operations };
}

describe('node subscription endpoint settings (issue #48)', () => {
  it('persists domain, SNI, verification policy and display name across updates and restarts without touching the Agent address', async () => {
    const baseDir = await mkdtemp(join(tmpdir(), 'miobridge-node-proxy-'));
    roots.push(baseDir);
    const first = compose(baseDir);
    await first.composition.repository.configureLocalNode(true);
    await writeFile(first.composition.paths.templateFile, 'proxy-groups: [{name: Select, type: select, proxies: [__MIOBRIDGE_NODES__]}]\nrules: ["MATCH,DIRECT"]\n');
    const proxies = async () => parse(await readFile(join(first.composition.paths.dataDir, 'clash.yaml'), 'utf8')).proxies;
    const original = [
      { name: '本机 233boy-trojan-203.0.113.7', server: '203.0.113.7', port: 8443, 'skip-cert-verify': true },
      { name: '本机 233boy-hysteria2-203.0.113.7', server: '203.0.113.7', port: 8444, 'skip-cert-verify': true },
    ];

    await first.composition.core.updateSubscription();
    expect(await proxies()).toMatchObject(original);

    const saved = await first.operations.updateNode('local', {
      proxy: { server: 'ht.example.com', sni: 'ht.example.com', certVerify: 'strict', displayName: 'HT' },
    });
    expect(saved.data).toMatchObject({
      id: 'local', host: '127.0.0.1',
      proxy: { server: 'ht.example.com', sni: 'ht.example.com', certVerify: 'strict', displayName: 'HT' },
    });

    const expected = [
      { name: 'HT Trojan', server: 'ht.example.com', port: 8443, sni: 'ht.example.com', 'skip-cert-verify': false },
      { name: 'HT Hysteria2', server: 'ht.example.com', port: 8444, sni: 'ht.example.com', 'skip-cert-verify': false },
    ];
    await first.composition.core.updateSubscription();
    expect(await proxies()).toMatchObject(expected);
    await first.composition.core.updateSubscription();
    expect(await proxies()).toMatchObject(expected);

    const restarted = compose(baseDir);
    await restarted.composition.core.updateSubscription();
    expect(await proxies()).toMatchObject(expected);
    const status = await restarted.operations.getClusterStatus();
    expect((status.data as { nodes: unknown[] }).nodes[0]).toMatchObject({ host: '127.0.0.1', proxy: { server: 'ht.example.com', displayName: 'HT' } });

    // 无关的档案编辑保留出口设置；重命名显示名称后产物随之更新。
    await restarted.operations.updateNode('local', { name: '主控机' });
    expect((await restarted.composition.repository.list())[0]).toMatchObject({ name: '主控机', proxy: { certVerify: 'strict' } });
    await restarted.operations.updateNode('local', { proxy: { server: 'ht.example.com', certVerify: 'insecure', displayName: 'HT-2', protocols: ['hy2'] } });
    await restarted.composition.core.updateSubscription();
    expect(await proxies()).toMatchObject([
      { ...original[0], name: 'HT-2 Trojan' },
      { ...original[1], name: 'HT-2 Hysteria2', server: 'ht.example.com' },
    ]);

    await expect(restarted.operations.updateNode('local', { proxy: { server: 'bad host' } })).rejects.toThrow('连接域名');
    await expect(restarted.operations.updateNode('local', { proxy: { certVerify: 'auto' } })).rejects.toThrow('证书校验策略');

    const cleared = await restarted.operations.updateNode('local', { proxy: null });
    expect(cleared.data).not.toHaveProperty('proxy');
    await restarted.composition.core.updateSubscription();
    expect(await proxies()).toMatchObject(original);
  });
});
