import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { SubscriptionJobService, createNodeCore } from '../src/index.js';
import { createNodeDashboardDependencies } from '../src/dashboard/server/nodeDependencies.js';
import { createDashboardApp } from '../src/dashboard/server/nodeServer.js';

const roots: string[] = [];
afterEach(async () => Promise.all(roots.splice(0).map(root => rm(root, { recursive: true, force: true }))));

async function fixture(options: { sources?: string[]; remoteErrors?: string[]; now?: () => Date } = {}) {
  const root = await mkdtemp(join(tmpdir(), 'miobridge-subscription-jobs-'));
  roots.push(root);
  const composition = createNodeCore({
    env: { MIOBRIDGE_CONFIG_DIR: root, PATH: '' },
    metadata: { version: 'test' },
    local: { isAvailable: async () => true, extractNodeUrls: async () => options.sources ?? ['vless://id@source.example:443#source'] },
    remote: { collectRemoteNodeSources: async () => ({ sources: [], errors: options.remoteErrors ?? [] }) },
    mihomo: {
      checkHealth: async () => true,
      getVersion: async () => ({ version: 'test' }),
      convertToClashByContent: async () => 'proxies:\n  - name: source\n',
    },
  });
  return { root, composition, service: new SubscriptionJobService(composition, options.now) };
}

async function terminal(service: SubscriptionJobService, jobId: string) {
  for (let attempt = 0; attempt < 100; attempt += 1) {
    const job = await service.get(jobId);
    if (job && ['succeeded', 'partial', 'failed'].includes(job.status)) return job;
    await new Promise(resolve => setTimeout(resolve, 10));
  }
  throw new Error('subscription job did not finish');
}

describe('SubscriptionJobService', () => {
  it('persists step events, publishes validated artifacts, and restores history', async () => {
    const { composition, service } = await fixture();
    const { jobId } = await service.start({ idempotencyKey: 'same-request' });
    expect((await service.start({ idempotencyKey: 'same-request' })).jobId).toBe(jobId);
    const job = await terminal(service, jobId);
    expect(job).toMatchObject({ status: 'succeeded', step: 'done', progress: 100, nodesGenerated: 1, actorRole: 'admin' });
    expect((await service.events(jobId)).map(event => event.step)).toEqual(expect.arrayContaining(['collect', 'convert', 'validate', 'publish', 'backup', 'done']));
    expect(await service.artifacts()).toEqual([expect.objectContaining({ name: 'clash.yaml', valid: true })]);
    for (const name of ['raw.txt', 'subscription.txt']) {
      await expect(service.preview(name)).rejects.toThrow('不支持的产物');
      await expect(service.validateArtifact(name)).rejects.toThrow('不支持的产物');
    }
    const restored = new SubscriptionJobService(composition);
    expect(await restored.get(jobId)).toMatchObject({ status: 'succeeded', clashGenerated: true });
  });

  it('distinguishes source warnings from a failed Clash conversion even with a valid previous artifact', async () => {
    const { composition, service } = await fixture({ remoteErrors: ['node offline'] });
    const partial = await terminal(service, (await service.start()).jobId);
    expect(partial).toMatchObject({ status: 'partial', clashGenerated: true });
    expect(partial.warnings.join(' ')).toContain('节点');

    const published = await service.preview('clash.yaml');
    vi.spyOn(composition.mihomo, 'convertToClashByContent').mockRejectedValueOnce(new Error('conversion failed'));
    const failedClash = await terminal(service, (await service.start()).jobId);
    expect(failedClash).toMatchObject({ status: 'failed', clashGenerated: false, errors: ['conversion failed'] });
    expect(await service.preview('clash.yaml')).toEqual(published);
    expect(await service.validateArtifact('clash.yaml')).toMatchObject([{ valid: true }]);
    await vi.waitFor(async () => expect(await composition.core.state.get(`subscription-retries/${failedClash.id}.json`)).not.toBeNull());
  });

  it('persists one rejected manual start with safe source details and replays the rejection after restart', async () => {
    const { composition, service } = await fixture({ sources: [] });
    const report = await service.preflight();
    expect(report.ready).toBe(false);
    expect(await service.list()).toEqual([]);
    const source = { id: 'upstream', name: 'Upstream', enabled: true, maskedUrl: 'https://source.example/…', status: 'failed' as const,
      lastAttemptAt: '2026-01-01T00:00:00Z', lastSuccessAt: null, nodeCount: 0, usedCache: false, error: 'timeout', skippedCount: 0, skipReasons: [] };
    const preflight = vi.spyOn(composition.core, 'preflightSubscription').mockResolvedValue({ ...report,
      sourcesTotal: 1, sourcesSucceeded: 0, externalSources: [source], warnings: ['来源 Upstream：timeout'],
      snapshot: { sources: [], errors: [], externalReads: [{ id: source.id, revision: 'private-revision', attemptedAt: source.lastAttemptAt }] } });
    const update = vi.spyOn(composition.core, 'updateSubscription');
    const input = { idempotencyKey: 'rejected-request' };
    await Promise.all([0, 1].map(() => expect(service.start(input)).rejects.toThrow('零个可读代理来源')));
    service.close();
    const restored = new SubscriptionJobService(composition);
    try {
      await expect(restored.start(input)).rejects.toThrow('零个可读代理来源');
      const jobs = await restored.list();
      expect(jobs).toMatchObject([{ status: 'failed', step: 'done', progress: 100, sourcesTotal: 1, sourcesSucceeded: 0,
        externalSources: [source], warnings: ['来源 Upstream：timeout'], errors: ['零个可读代理来源'], finishedAt: expect.any(String) }]);
      expect(JSON.stringify(jobs)).not.toContain('private-revision');
      expect(jobs[0]).not.toHaveProperty('clashGenerated');
      expect(await restored.events(jobs[0]!.id)).toMatchObject([{ status: 'failed', step: 'done', progress: 100 }]);
      expect(preflight).toHaveBeenCalledTimes(1);
      expect(update).not.toHaveBeenCalled();
    } finally { restored.close(); }
  });

  it('returns the passive report and preserves HTTP 400 on a rejected start and its replay', async () => {
    const { root, composition, service } = await fixture({ sources: [] });
    service.close();
    const app = createDashboardApp({ auth: composition.core.auth, root, fallbackToIndex: false, reservedPaths: ['/api'],
      dependencies: createNodeDashboardDependencies(composition) });
    try {
      const url = '/api/subscription-jobs';
      const headers = { authorization: `Bearer ${(await composition.core.auth.ensure()).admin_token}`, 'idempotency-key': 'empty' };
      const report = await app.inject({ method: 'POST', url: `${url}/preflight`, headers });
      expect(report.statusCode).toBe(200);
      expect(report.json().data).toMatchObject({ ready: false, blockingErrors: ['零个可读代理来源'] });
      expect((await app.inject({ url, headers })).json().data.jobs).toEqual([]);
      for (let attempt = 0; attempt < 2; attempt++) {
        const response = await app.inject({ method: 'POST', url, headers });
        expect(response.statusCode).toBe(400);
        expect(response.json()).toMatchObject({ success: false, error: { code: 'REQUEST_FAILED', message: '零个可读代理来源', retryable: false } });
      }
      expect((await app.inject({ url, headers })).json().data.jobs).toMatchObject([{ status: 'failed', idempotencyKey: 'empty' }]);
    } finally { await app.close(); }
  });

  it('preserves thrown preflight errors for callers and records a failed manual retry', async () => {
    const { composition, service } = await fixture();
    const failure = new Error('上游不可用 https://source.example/private-link\nAuthorization: Bearer private-token\nauthorization: Basic dXNlcjpwYXNz\nHTTP 401');
    vi.spyOn(composition.core, 'preflightSubscription').mockRejectedValue(failure);
    const update = vi.spyOn(composition.core, 'updateSubscription');
    await expect(service.preflight()).rejects.toBe(failure);
    expect(await service.list()).toEqual([]);
    await expect(service.start()).rejects.toBe(failure);
    const [first] = await service.list();
    await expect(service.retry(first!.id)).rejects.toBe(failure);
    const jobs = await service.list();
    expect(jobs).toHaveLength(2);
    expect(jobs.find(job => job.retryOf === first!.id)).toBeDefined();
    for (const job of jobs) {
      expect(job).toMatchObject({ status: 'failed', step: 'done', sourcesTotal: 0,
        errors: ['上游不可用 [地址已隐藏]\nAuthorization: [redacted]\nauthorization: [redacted]\nHTTP 401'] });
      expect(await service.events(job.id)).toMatchObject([{ status: 'failed', step: 'done' }]);
    }
    expect(update).not.toHaveBeenCalled();
  });

  it('records scheduled preflight failures and exhausts the configured retry after restart', async () => {
    const { service, composition } = await fixture({ sources: [], remoteErrors: ['node offline'], now: () => new Date('2026-01-01T00:00:00Z') });
    service.close();
    await service.updatePolicy({ enabled: true, cron: '0 * * * *', retryDelaysMinutes: [1] });
    await composition.core.setConfigValues([{ path: 'app.timezone', value: 'UTC' }]);
    const publish = vi.spyOn(composition.core, 'updateSubscription');
    let scheduler = new SubscriptionJobService(composition, () => new Date('2026-01-01T01:00:00Z'));
    try {
      const failed = await vi.waitFor(async () => {
        const [job] = await scheduler.list();
        expect(job).toMatchObject({ status: 'failed', progress: 100, step: 'done', idempotencyKey: 'schedule:2026-01-01T01:00',
          errors: ['零个可读代理来源'], finishedAt: expect.any(String) });
        expect(job!.warnings.join(' ')).toContain('node offline');
        expect(await composition.core.state.get(`subscription-retries/${job!.id}.json`)).not.toBeNull();
        return job!;
      });
      expect((await scheduler.events(failed.id)).map(event => event.status)).toEqual(['queued', 'running', 'failed']);
      scheduler.close();
      scheduler = new SubscriptionJobService(composition, () => new Date('2026-01-01T01:01:00Z'));
      await vi.waitFor(async () => {
        const jobs = await scheduler.list();
        expect(jobs).toHaveLength(2);
        expect(jobs[0]).toMatchObject({ status: 'failed', retryOf: failed.id, retryRootId: failed.id, retryAttempt: 1 });
        expect(await composition.core.state.listKeys('subscription-retries/')).toEqual([]);
      });
      expect(publish).not.toHaveBeenCalled();
    } finally { scheduler.close(); }
  });

  it('validates and persists the disabled-by-default schedule policy', async () => {
    const { service } = await fixture();
    expect(await service.policy()).toMatchObject({ enabled: false, cron: '0 */6 * * *', freshnessHours: 24, nodeDropPercent: 30, retryDelaysMinutes: [1, 5, 15] });
    const updated = await service.updatePolicy({ enabled: true, cron: '15 */6 * * *', freshnessHours: 12, nodeDropPercent: 20, retryDelaysMinutes: [1, 5], backupRetention: 10 });
    expect(updated).toMatchObject({ enabled: true, freshnessHours: 12, backupRetention: 10 });
    await expect(service.updatePolicy({ enabled: true, cron: '* *', freshnessHours: 12, nodeDropPercent: 20, retryDelaysMinutes: [], backupRetention: 10 })).rejects.toThrow('Cron');
  });
});
