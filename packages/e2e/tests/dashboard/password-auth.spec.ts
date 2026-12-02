import { expect, test } from '@playwright/test';

test.use({ extraHTTPHeaders: {} });

test('管理员使用键盘登录原页面，退出后恢复登录表单', async ({ page, context }) => {
  const path = '/manage?from=login#dashboard';
  expect((await context.request.get('/api/status')).status()).toBe(401);
  await page.goto(path);
  const username = page.getByRole('textbox', { name: '账号' });
  const password = page.getByLabel('密码');
  await expect(username).toHaveAttribute('autocomplete', 'username');
  await expect(password).toHaveAttribute('autocomplete', 'current-password');
  await username.fill('dashboard-test');
  await username.press('Tab');
  await expect(password).toBeFocused();
  await password.fill('incorrect-test-password');
  await password.press('Enter');
  await expect(page.getByRole('alert')).toContainText('账号或密码错误');
  await password.fill('local-browser-test-password');
  await password.press('Enter');
  const logout = page.getByRole('button', { name: '退出登录' });
  await expect(logout).toBeVisible();
  expect(new URL(page.url()).href).toContain(path);
  expect((await context.request.get('/api/status')).status()).toBe(200);
  await logout.click();
  await expect(username).toBeVisible();
  expect((await context.request.get('/api/status')).status()).toBe(401);
});

test('连接失败可重试，提交中禁止重复登录并提示限流', async ({ page }) => {
  const sessionRequest = page.waitForRequest('**/api/auth/session');
  let failSession!: () => void;
  const offline = new Promise<void>(resolve => { failSession = resolve; });
  await page.route('**/api/auth/session', async route => { await offline; await route.abort(); });
  await page.goto('/manage');
  await sessionRequest;
  try { await expect(page.getByRole('status')).toContainText('正在连接控制台'); }
  finally { failSession(); }
  await expect(page.getByRole('alert')).toContainText('无法连接');
  await page.unroute('**/api/auth/session');
  await page.getByRole('button', { name: '重试' }).click();
  await page.getByLabel('账号').fill('dashboard-test');
  await page.getByLabel('密码').fill('test-password');
  const pending = page.waitForEvent('request', request => request.url().endsWith('/api/auth/login'));
  let release!: () => void;
  const ready = new Promise<void>(resolve => { release = resolve; });
  await page.route('**/api/auth/login', async route => { await ready; await route.fulfill({ status: 429 }); });
  await page.getByRole('button', { name: '登录', exact: true }).click();
  await pending;
  try { await expect(page.getByRole('button', { name: '正在登录…' })).toBeDisabled(); }
  finally { release(); }
  await expect(page.getByRole('alert')).toContainText('尝试次数过多');
});

test('已登录页面在会话到期时要求重新登录', async ({ page }) => {
  const login = await page.request.post('/api/auth/login', { data: { username: 'dashboard-test', password: 'local-browser-test-password' } });
  expect(login.status()).toBe(200);
  const now = new Date();
  await page.clock.install({ time: now });
  await page.route('**/api/auth/session', async route => {
    const response = await route.fetch();
    await route.fulfill({ json: { ...await response.json(), expiresAt: now.getTime() + 60_000 } });
  });
  await page.goto('/manage');
  await expect(page.getByRole('button', { name: '退出登录' })).toBeVisible();
  await page.clock.fastForward(60_000);
  await expect(page.getByRole('alert')).toContainText('会话已过期');
  await expect(page.getByLabel('密码')).toBeVisible();
});
