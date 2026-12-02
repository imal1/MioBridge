import { describe, expect, it, vi } from 'vitest';
import { AuthService, RedisStateStore, type AuthConfig, type StateStore } from '../src/index.js';

function fixture() {
  const values = new Map<string, string>();
  const connect = () => ({
    kind: 'redis' as const,
    get: async (key: string) => values.get(key) ?? null,
    set: async (key: string, value: string) => { values.set(key, value); },
    compareAndSet: async (key: string, expected: string | null, value: string) => {
      if ((values.get(key) ?? null) !== expected) return false;
      values.set(key, value);
      return true;
    },
    del: async (key: string) => { values.delete(key); },
    listKeys: async (prefix: string) => [...values.keys()].filter(key => key.startsWith(prefix)),
    // An expired Redis lease allows another client to finish while this one is paused.
    withLock: async <T>(_key: string, fn: () => Promise<T>) => fn(),
  });
  const state = connect();
  return { state, first: new AuthService(state), second: new AuthService(connect()) };
}

function afterNextRead(state: StateStore, action: () => Promise<unknown>) {
  const get = state.get.bind(state);
  vi.spyOn(state, 'get').mockImplementationOnce(async key => {
    const snapshot = await get(key);
    await action();
    return snapshot;
  });
}

describe('concurrent Redis auth state', () => {
  it('returns the winning credentials when two clients initialize missing state', async () => {
    const { state, first, second } = fixture();
    let winner: AuthConfig | undefined;
    afterNextRead(state, async () => { winner = await second.ensure(false); });
    const config = await first.ensure(true);
    expect(config).toEqual(winner);
    expect(await second.ensure()).toEqual(config);
  });

  it('preserves both revocations when logouts read the same state', async () => {
    const { state, first, second } = fixture();
    const { admin_token } = await first.ensure(true);
    const cookie = async () => `miobridge_session=${await first.login(admin_token)}`;
    const [a, b, active] = await Promise.all([cookie(), cookie(), cookie()]);
    afterNextRead(state, () => second.logout(b));
    await first.logout(a);
    expect(await second.authorized(a)).toBe(false);
    expect(await second.authorized(b)).toBe(false);
    expect(await second.authorized(active)).toBe(true);
  });

  it('keeps a completed password reset when a subscription token rotation resumes', async () => {
    const { state, first, second } = fixture();
    await first.setCredentials('admin', 'before', 'init');
    const cookie = `miobridge_session=${await first.loginWithPassword('admin', 'before')}`;
    afterNextRead(state, () => second.setCredentials('admin', 'after', 'reset'));
    const rotated = await first.rotate(true);
    expect(await second.authorized(cookie)).toBe(false);
    expect(await second.loginWithPassword('admin', 'before')).toBeNull();
    expect(await second.loginWithPassword('admin', 'after')).toBeTruthy();
    expect((await second.ensure()).subscription_token).toBe(rotated.subscription_token);
  });

  it('rejects persistent conflicts without an unconditional write', async () => {
    const { state, first } = fixture();
    const before = await first.ensure(true);
    vi.spyOn(state, 'compareAndSet').mockResolvedValue(false);
    await expect(first.rotate()).rejects.toThrow(/重试/);
    expect(await first.ensure()).toEqual(before);
  });

  it('uses Redis conditional creation and compares the exact stored bytes on replacement', async () => {
    const redis = new RedisStateStore('https://redis.test', 'test-token');
    const fetch = vi.spyOn(globalThis, 'fetch');
    try {
      const key = 'auth.yaml';
      const previous = 'subscription_required: false\n';
      const next = '{"subscription_required":true}';
      for (const result of ['OK', null, 1, 0]) {
        fetch.mockResolvedValueOnce(Response.json({ result }));
      }
      expect(await redis.compareAndSet(key, null, previous)).toBe(true);
      expect(await redis.compareAndSet(key, null, previous)).toBe(false);
      expect(await redis.compareAndSet(key, previous, next)).toBe(true);
      expect(await redis.compareAndSet(key, previous, next)).toBe(false);
      const commands = fetch.mock.calls.map(([, init]) => JSON.parse(String(init?.body)));
      expect(commands.slice(0, 2)).toEqual(Array(2).fill(['SET', 'miobridge:auth.yaml', previous, 'NX']));
      expect(commands.slice(2)).toEqual(Array(2).fill(['EVAL', expect.any(String), 1, 'miobridge:auth.yaml', previous, next]));
    } finally { fetch.mockRestore(); }
  });
});
