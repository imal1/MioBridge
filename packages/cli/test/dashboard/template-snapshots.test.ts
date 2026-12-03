import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { expect, it, vi } from 'vitest';
import { createNodeCore } from '../../src/composition.js';
import { createDashboardApp } from '../../src/dashboard/server/nodeServer.js';
import { createNodeDashboardDependencies } from '../../src/dashboard/server/nodeDependencies.js';

it('opens, previews and saves templates from existing node snapshots without contacting Agents or writing collection state', async () => {
  const root = await mkdtemp(join(tmpdir(), 'mio-template-node-snapshots-'));
  const composition = createNodeCore({ env: { MIOBRIDGE_CONFIG_DIR: root, PATH: '' },
    local: { isAvailable: async () => false, extractNodeUrls: async () => [] } });
  const { core, agent, repository, paths } = composition;
  const cached = { nodeId: 'remote', location: '旧区域', kernel: 'xray', url: 'trojan://password@127.0.0.1:443#origin' };
  const raw = JSON.stringify({ collectedAt: Date.now(), sources: [cached,
    { ...cached, kernel: 'v2ray', url: 'trojan://password@inactive.example:443#inactive' }], errors: [] });
  const key = 'node-sources/remote.json';
  const app = createDashboardApp({ auth: core.auth, root, fallbackToIndex: false, reservedPaths: ['/api'],
    dependencies: createNodeDashboardDependencies(composition) });
  try {
    const node = { id: 'remote', name: '当前服务器', host: 'remote.example', location: '新区域', enabled: true,
      secret: 'test-secret', kernels: [{ type: 'xray' as const }], proxy: { server: 'public.example' } };
    await repository.save([node, { ...node, id: 'new', host: 'new.example' }]);
    await core.state.set(key, raw);
    await writeFile(paths.templateFile, 'proxy-groups: [{name: Select, type: select, proxies: [__MIOBRIDGE_NODES__]}]\nrules: ["MATCH,Select"]\n');
    const headers = { authorization: 'Bearer ' + (await core.auth.ensure()).admin_token };
    const request = vi.spyOn(agent, 'get').mockRejectedValue(new Error('unexpected Agent request'));
    const store = vi.spyOn(core.state, 'set');
    const read = await app.inject({ url: '/api/template', headers });
    expect(request).not.toHaveBeenCalled();
    expect(read.statusCode).toBe(200);
    const view = read.json().data;
    expect(view.lines).toMatchObject([{ name: '新区域 origin', ownerName: '当前服务器', selected: true }]);
    expect((await app.inject({ method: 'POST', url: '/api/template/preview', payload: view.draft, headers })).statusCode).toBe(200);
    expect((await app.inject({ method: 'PUT', url: '/api/template', payload: view.draft, headers })).statusCode).toBe(200);
    expect(request).not.toHaveBeenCalled();
    expect(store.mock.calls.filter(([key]) => key.startsWith('node-sources/'))).toEqual([]);
    expect(await readFile(join(root, key), 'utf8')).toBe(raw);
  } finally {
    await app.close();
    await rm(root, { recursive: true, force: true });
  }
});
