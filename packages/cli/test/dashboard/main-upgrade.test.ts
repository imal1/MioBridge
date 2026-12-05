import { createNodeCore } from '../../src/composition.js';
import { createDashboardApp } from '../../src/dashboard/server/nodeServer.js';
import { createNodeDashboardDependencies } from '../../src/dashboard/server/nodeDependencies.js';
import { createRuntimePaths, FileStateStore } from '@miobridge/core';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { MainUpgradeJobs } from '../../src/self/upgradeJobs.js';

describe('Dashboard main upgrade jobs', () => {
  let root: string;
  const latest = '2.1.5';
  const resolveTarget = vi.fn(async () => latest);
  const launch = vi.fn(async (_id: string, _target: string) => process.pid);

  const jobs = (currentVersion = '2.1.4') => {
    const paths = createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: root } });
    return new MainUpgradeJobs(new FileStateStore(paths), currentVersion, resolveTarget, launch);
  };

  beforeEach(async () => {
    root = await mkdtemp(join(tmpdir(), 'miobridge-upgrade-jobs-'));
    resolveTarget.mockReset().mockResolvedValue(latest);
    launch.mockClear();
  });
  afterEach(async () => { await rm(root, { recursive: true, force: true }); });

  it('launches one worker when two dashboard processes confirm the same release', async () => {
    const responses = await Promise.all([jobs().start(latest), jobs().start(latest)]);
    expect(responses[0].task?.id).toBe(responses[1].task?.id);
    const { task } = await jobs().get();
    expect(task).toMatchObject({ targetVersion: latest, state: 'running' });
    expect(launch.mock.calls).toEqual([[task!.id, latest]]);
  });

  it('rejects a release that changed since the dialog was opened', async () => {
    const service = jobs();
    const confirmed = await service.check();
    resolveTarget.mockResolvedValue('2.1.6');
    await expect(service.start(confirmed.targetVersion)).rejects.toThrow();
    expect(launch).not.toHaveBeenCalled();
    expect((await service.get()).task).toBeNull();
  });

  it('preserves a partial installation and its log across process restarts', async () => {
    const { task } = await jobs().start(latest);
    const reason = 'Agent health check failed';
    const run = jobs().run(task!.id, latest, async (progress, observe) => {
      progress('Installing release');
      observe('partial', reason);
      throw new Error(reason);
    });
    await expect(run).rejects.toThrow(reason);
    const reopened = await jobs().get();
    expect(reopened.currentVersion).toBe('2.1.4');
    expect(reopened.task).toMatchObject({ id: task!.id, state: 'partial', message: expect.stringContaining(reason) });
    expect(reopened.task?.log.join('\n')).toContain('Installing release');
    expect(reopened.task?.log.join('\n')).toContain(reason);
  });

  it('offers the release again after a later CLI rollback supersedes the Web receipt', async () => {
    const { task } = await jobs().start(latest);
    await jobs().run(task!.id, latest, async (_progress, observe) => {
      observe('installed', 'Installed');
      return 'Installed';
    });
    const paths = createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: root } });
    const rolledBack = new MainUpgradeJobs(new FileStateStore(paths), '2.1.4', resolveTarget, launch, async () => '2.1.4');
    expect((await rolledBack.get()).task).toBeNull();
    expect((await rolledBack.start(latest)).task?.id).not.toBe(task!.id);
  });

  it('recovers an interrupted worker and allows a retry for the same target', async () => {
    const { task } = await jobs().start(latest);
    const store = new FileStateStore(createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: root } }));
    const key = 'jobs/main-upgrade.json';
    const receipt = JSON.parse((await store.get(key))!);
    await store.set(key, JSON.stringify({ ...receipt, pid: 2147483647 }));
    expect((await jobs().get()).task).toMatchObject({ id: task!.id, state: 'failed' });
    expect((await jobs(latest).start(latest)).task?.id).not.toBe(task!.id);
    expect(launch).toHaveBeenCalledTimes(2);
  });

  it('reads the running version from the new process and restores the completed task', async () => {
    const { task } = await jobs().start(latest);
    await jobs().run(task!.id, latest, async (progress, observe) => {
      progress('Release verified');
      observe('installed', 'Dashboard restarted');
      return 'Dashboard restarted';
    });
    expect((await jobs().get()).currentVersion).toBe('2.1.4');
    const reopened = await jobs(latest).get();
    expect(reopened).toMatchObject({ currentVersion: latest, task: { id: task!.id, state: 'installed' } });
    expect(reopened.task?.log.join('\n')).toContain('Release verified');
  });
});

it('requires admin authentication and a confirmed target on the Dashboard upgrade API', async () => {
  const root = await mkdtemp(join(tmpdir(), 'miobridge-upgrade-http-'));
  const composition = createNodeCore({ env: { MIOBRIDGE_CONFIG_DIR: root } });
  const { auth } = composition.core;
  const launch = vi.fn(async () => process.pid);
  const jobs = new MainUpgradeJobs(composition.core.state, '2.1.4', async () => '2.1.5', launch);
  const app = createDashboardApp({ auth, root, fallbackToIndex: false, reservedPaths: ['/api'],
    dependencies: { ...createNodeDashboardDependencies(composition), upgrade: jobs } });
  try {
    const url = '/api/main-upgrade';
    const headers = { authorization: 'Bearer ' + (await auth.ensure()).admin_token };
    const start = { method: 'POST' as const, url, payload: { targetVersion: '2.1.5' } };
    expect((await app.inject(start)).statusCode).toBe(401);
    expect((await app.inject({ ...start, headers: { ...headers, origin: 'https://foreign.example' } })).statusCode).toBe(403);
    expect((await app.inject({ ...start, headers, payload: {} })).statusCode).toBe(400);
    expect((await app.inject({ url: url + '/check', headers })).json().data).toEqual({ targetVersion: '2.1.5' });
    expect(launch).not.toHaveBeenCalled();
    expect((await app.inject({ ...start, headers })).statusCode).toBe(202);
    const response = await app.inject({ url, headers });
    expect(response.headers['cache-control']).toBe('no-store');
    expect(response.json().data).toMatchObject({ currentVersion: '2.1.4', task: { state: 'running' } });
  } finally { await app.close(); await rm(root, { recursive: true, force: true }); }
});
