import { mkdtemp, rm } from 'node:fs/promises';
import { deferred } from './helpers/deferred.js';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, expect, it, vi } from 'vitest';
import { ExternalSourceService, FileStateStore, createRuntimePaths } from '../src/index.js';

const roots: string[] = [];
const feed = 'https://feed.example/sub';
const line = 'trojan://password@one.example:443#One';
async function store() {
  const root = await mkdtemp(join(tmpdir(), 'mio-refresh-state-'));
  roots.push(root);
  return new FileStateStore(createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: root } }));
}
afterEach(async () => { await Promise.all(roots.splice(0).map(root => rm(root, { recursive: true, force: true }))); });

it('isolates overlapping refreshes of the same source by token, including late probe completions', async () => {
  const oldProbe = deferred<void>();
  const newFetch = deferred<string>();
  const fetch = vi.fn(async () => line).mockResolvedValueOnce(line).mockImplementationOnce(() => newFetch.promise);
  const service = new ExternalSourceService(await store(), fetch, undefined, async (entries, finished) => {
    await oldProbe.promise;
    entries.forEach(entry => finished?.(entry.id));
    return new Map(entries.map(entry => [entry.id, 'reachable']));
  });
  const { id } = await service.create({ name: 'First', url: feed });
  await service.create({ name: 'Second', url: feed });
  const older = service.refresh(id);
  await vi.waitFor(async () => expect((await service.list())[0]?.refreshProgress).toEqual({ phase: 'probing', completed: 0, total: 1 }));
  const newer = service.refresh(id);
  await vi.waitFor(() => expect(fetch).toHaveBeenCalledTimes(2));
  oldProbe.resolve();
  await expect(older).rejects.toThrow('来源在刷新期间已变更');
  const [first, second] = await service.list();
  expect(first?.refreshProgress).toEqual({ phase: 'fetching' });
  expect(second?.refreshProgress).toBeUndefined();
  newFetch.resolve(line.replace('#One', '#New'));
  expect((await newer)?.lines).toMatchObject([{ name: 'New', health: 'reachable' }]);
  expect((await service.list())[0]?.refreshProgress).toBeUndefined();
});

it('keeps the failed directory attempt distinct from newer background cache and collection results', async () => {
  const state = await store();
  let clock = Date.parse('2026-08-01T12:00:00Z');
  const now = () => new Date(++clock);
  const fetch = vi.fn(async () => line);
  const service = new ExternalSourceService(state, fetch, now);
  const { id } = await service.create({ name: 'Feed', url: feed });
  const first = (await service.refresh(id))!;
  const publication = await service.collect();
  await service.publishIfActive([], async () => {}, publication.reads);
  const upstream = deferred<string>();
  fetch.mockImplementationOnce(() => upstream.promise);
  const manual = service.refresh(id);
  await vi.waitFor(async () => expect((await service.list())[0]?.refreshProgress?.phase).toBe('fetching'));
  fetch.mockRejectedValueOnce(new Error('offline'));
  const automatic = (await service.collect()).externalSources[0]!;
  expect(automatic).toMatchObject({ status: 'cached', usedCache: true });
  expect(automatic).not.toHaveProperty('refreshProgress');
  upstream.reject(new Error('offline'));
  const failure = (await manual)!;
  expect(failure.source).toMatchObject({ status: 'failed', usedCache: false, catalogUpdatedAt: first.source.catalogUpdatedAt });
  expect(failure.lines).toEqual(first.lines);
  const marker = failure.source.catalogRefreshFailedAt;
  expect(marker).toBe(failure.source.lastAttemptAt);
  const reopened = new ExternalSourceService(state, fetch, now);
  expect((await reopened.list())[0]).toMatchObject({ catalogRefreshFailedAt: marker, status: 'cached', usedCache: true, lastAttemptAt: automatic.lastAttemptAt });
  expect((await reopened.collect()).externalSources[0]).toMatchObject({ catalogRefreshFailedAt: marker, status: 'success', usedCache: false });
  expect(await reopened.sourceLines(id)).toEqual(first.lines);
  expect((await reopened.refresh(id))?.source).not.toHaveProperty('catalogRefreshFailedAt');
});

it('distinguishes a first failed refresh from a previously saved empty directory', async () => {
  const fetch = vi.fn(async () => 'proxies: []').mockRejectedValueOnce(new Error('offline'));
  const service = new ExternalSourceService(await store(), fetch);
  const { id } = await service.create({ name: 'Feed', url: feed });
  const failed = (await service.refresh(id))!;
  expect(failed.source.catalogRefreshFailedAt).toBeTruthy();
  expect(failed.source.catalogUpdatedAt).toBeUndefined();
  const empty = (await service.refresh(id))!;
  expect(empty.lines).toEqual([]);
  fetch.mockRejectedValueOnce(new Error('offline'));
  const retained = (await service.refresh(id))!;
  expect(retained.source).toMatchObject({ status: 'failed', catalogUpdatedAt: empty.source.catalogUpdatedAt });
  expect(retained.lines).toEqual([]);
  expect((await service.update(id, { url: feed + '/replacement' }))?.catalogRefreshFailedAt).toBeUndefined();
});
