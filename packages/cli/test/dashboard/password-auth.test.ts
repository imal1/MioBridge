import { mkdtemp, rm, stat } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, expect, it } from 'vitest';
import { createNodeCore } from '../../src/composition.js';
import { createDashboardApp } from '../../src/dashboard/server/nodeServer.js';
import { createNodeDashboardDependencies } from '../../src/dashboard/server/nodeDependencies.js';

const roots: string[] = [];
afterEach(async () => { await Promise.all(roots.splice(0).map(root => rm(root, { recursive: true, force: true }))); });

async function loginFixture() {
  const root = await mkdtemp(join(tmpdir(), 'miobridge-login-limit-'));
  roots.push(root);
  const composition = createNodeCore({ env: { MIOBRIDGE_CONFIG_DIR: root } });
  const { auth } = composition.core;
  const { admin_token } = await auth.ensure();
  const app = createDashboardApp({ auth, root, fallbackToIndex: false, reservedPaths: ['/api'], dependencies: createNodeDashboardDependencies(composition) });
  const login = (remoteAddress: string, headers: Record<string, string | string[]>, token = admin_token) =>
    app.inject({ method: 'POST', url: '/api/auth/login', remoteAddress, headers, payload: { token } });
  return { app, login };
}

it.each(['127.0.0.1', '::1', '::ffff:127.0.0.1'])('isolates client login limits behind the loopback proxy %s', async peer => {
  const { app, login } = await loginFixture();
  try {
    const first = { 'x-real-ip': '2001:db8::1' };
    const second = { 'x-real-ip': '192.0.2.2' };
    for (let i = 0; i < 10; i++) expect((await login(peer, first, 'incorrect')).statusCode).toBe(401);
    expect((await login(peer, first)).statusCode).toBe(429);
    expect((await login(peer, {})).statusCode).toBe(200);
    expect((await login(peer, second)).statusCode).toBe(200);
    expect((await login(peer, first)).statusCode).toBe(429);
  } finally { await app.close(); }
});

it.each(['127.0.0.1', '192.0.2.10'])('falls back to the socket peer %s without a trusted single client IP', async peer => {
  const { app, login } = await loginFixture();
  try {
    for (let i = 0; i < 10; i++) expect((await login(peer, {}, 'incorrect')).statusCode).toBe(401);
    expect((await login(peer, { 'x-forwarded-for': '192.0.2.2' })).statusCode).toBe(429);
    for (const invalid of ['unknown', '192.0.2.2, 192.0.2.3', ['192.0.2.2', '192.0.2.3']]) {
      expect((await login(peer, { 'x-real-ip': invalid })).statusCode).toBe(429);
    }
    const validHeader = await login(peer, { 'x-real-ip': '192.0.2.2' });
    expect(validHeader.statusCode).toBe(peer === '127.0.0.1' ? 200 : 429);
  } finally { await app.close(); }
});

it.each(['fresh', 'token-only'])('authenticates and revokes sessions for a %s installation', async installation => {
  const root = await mkdtemp(join(tmpdir(), 'miobridge-password-'));
  roots.push(root);
  const composition = createNodeCore({ env: { MIOBRIDGE_CONFIG_DIR: root } });
  const { auth, state } = composition.core;
  if (installation === 'token-only') {
    await state.set('auth.yaml', JSON.stringify({ admin_token: 'a'.repeat(64), subscription_token: 'b'.repeat(64), subscription_required: false }));
  }
  const old = await auth.ensure(installation === 'fresh');
  const legacy = await auth.login(old.admin_token);
  const username = 'test-admin';
  const password = 'first-test-password';
  await auth.setCredentials(username, password, 'init');
  const initial = await auth.ensure();
  expect(initial).toMatchObject(old);
  expect(await state.get('auth.yaml')).not.toContain(password);
  expect((await stat(join(root, 'auth.yaml'))).mode & 0o777).toBe(0o600);
  await expect(auth.setCredentials(username, 'replace-test-password', 'init')).rejects.toThrow();
  const app = createDashboardApp({ auth, root, fallbackToIndex: false, reservedPaths: ['/api'], dependencies: createNodeDashboardDependencies(composition) });
  const login = (name: string, secret: string) => app.inject({ method: 'POST', url: '/api/auth/login', payload: { username: name, password: secret } });
  const cookieFor = async (secret: string) => {
    const response = await login(username, secret);
    expect(response.statusCode).toBe(200);
    return String(response.headers['set-cookie']).split(';')[0]!;
  };
  const session = (cookie: string) => app.inject({ url: '/api/auth/session', headers: { cookie } });
  try {
    expect((await session(`miobridge_session=${legacy}`)).statusCode).toBe(401);
    expect((await login('another-account', password)).statusCode).toBe(401);
    expect((await login(username, 'incorrect')).statusCode).toBe(401);
    const first = await cookieFor(password);
    const second = await cookieFor(password);
    expect((await session(first)).json().expiresAt).toBeGreaterThan(Date.now());
    const logout = await app.inject({ method: 'POST', url: '/api/auth/logout', headers: { cookie: first } });
    expect(logout.headers['set-cookie']).toContain('Max-Age=0');
    expect((await session(first)).statusCode).toBe(401);
    expect((await session(second)).statusCode).toBe(200);
    await expect(auth.setCredentials('wrong-account', password, 'reset')).rejects.toThrow();
    const nextPassword = 'second-test-password';
    await auth.setCredentials(username, nextPassword, 'reset');
    expect((await auth.ensure()).administrator?.salt).not.toBe(initial.administrator?.salt);
    expect((await session(second)).statusCode).toBe(401);
    expect((await login(username, password)).statusCode).toBe(401);
    expect((await session(await cookieFor(nextPassword))).statusCode).toBe(200);
    expect(await auth.authorized('', `Bearer ${old.admin_token}`)).toBe(true);
    expect(await auth.subscriptionAuthorized('')).toBe(!old.subscription_required);
    expect(await auth.subscriptionAuthorized(old.subscription_token)).toBe(true);
    for (let i = 0; i < 10; i++) expect((await login(username, '')).statusCode).toBe(401);
    const limited = await login(username, nextPassword);
    expect(limited.statusCode).toBe(429);
    expect(limited.headers['retry-after']).toBe('60');
  } finally { await app.close(); }
});
