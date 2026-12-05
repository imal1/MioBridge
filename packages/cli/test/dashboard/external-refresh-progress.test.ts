import { mkdtemp, rm } from 'node:fs/promises';
import { deferred } from '../../../core/test/helpers/deferred.js';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { expect, it, vi } from 'vitest';
import { createNodeCore } from '../../src/composition.js';
import { createDashboardApp } from '../../src/dashboard/server/nodeServer.js';
import { createNodeDashboardDependencies } from '../../src/dashboard/server/nodeDependencies.js';

it('serves live, redacted progress while the authenticated refresh request is still pending', async () => {
  const root = await mkdtemp(join(tmpdir(), 'mio-progress-api-'));
  const fetchGate = deferred<string>();
  const probeGate = deferred<void>();
  const fetch = vi.fn(() => fetchGate.promise);
  const composition = createNodeCore({ env: { MIOBRIDGE_CONFIG_DIR: root, PATH: '' }, fetchExternalSubscription: fetch,
    probeExternalLines: async ([first, second], finished) => {
      finished?.(first!.id, 'restricted-address');
      await probeGate.promise;
      finished?.(second!.id);
      return new Map([[first!.id, 'untested'], [second!.id, 'reachable']]);
    } });
  const app = createDashboardApp({ auth: composition.core.auth, root, fallbackToIndex: false, reservedPaths: ['/api'],
    dependencies: createNodeDashboardDependencies(composition) });
  try {
    const headers = { authorization: `Bearer ${(await composition.core.auth.ensure()).admin_token}` };
    const url = '/api/subscription-sources';
    const source = await composition.core.externalSources.create({ name: 'Feed', url: 'https://example.test/private-secret' });
    const status = async () => {
      const res = await app.inject({ url, headers });
      expect(res.statusCode).toBe(200);
      expect(res.body).not.toMatch(/private-secret|refreshToken/);
      return res.json().data.sources[0];
    };
    const refresh = app.inject({ method: 'POST', url: `${url}/${source.id}/refresh`, headers }).then(res => res.json().data);
    await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(1));
    expect((await app.inject({ url })).statusCode).toBe(401);
    expect(await status()).toMatchObject({ status: 'pending', refreshProgress: { phase: 'fetching' } });
    fetchGate.resolve('trojan://private-secret@one.example:443#One\ntrojan://private-secret@two.example:443#Two');
    await vi.waitFor(async () => expect((await status()).refreshProgress).toEqual({ phase: 'probing', completed: 1, total: 2 }));
    probeGate.resolve();
    const result = await refresh;
    expect(result.lines).toMatchObject([{ health: 'untested', checkedAt: null, untestedReason: 'restricted-address' }, { health: 'reachable' }]);
    expect((await app.inject({ url: `${url}/${source.id}/lines`, headers })).json().data.lines).toEqual(result.lines);
    expect(await status()).not.toHaveProperty('refreshProgress');
    expect(JSON.stringify(result)).not.toContain('private-secret');
  } finally {
    fetchGate.resolve('proxies: []');
    probeGate.resolve();
    await app.close();
    await rm(root, { recursive: true, force: true });
  }
});
