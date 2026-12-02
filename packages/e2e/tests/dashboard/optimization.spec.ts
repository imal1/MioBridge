import { test, expect } from '../../fixtures/e2e.js';

test('管理员登录建立 HttpOnly 会话；未登录 API 被拒绝', async ({ browser, baseURL }) => {
  const context = await browser.newContext({ baseURL: baseURL ?? 'http://127.0.0.1:4173', extraHTTPHeaders: {} });
  try {
    expect((await context.request.get('/api/status')).status()).toBe(401);
    const page = await context.newPage(); await page.goto('/');
    await expect(page.getByRole('heading', { name: '登录 MioBridge' })).toBeVisible();
    await page.getByLabel('账号').fill('dashboard-test');
    await page.getByLabel('密码').fill('incorrect');
    await page.getByRole('button', { name: '登录', exact: true }).click();
    await expect(page.getByRole('alert')).toContainText('账号或密码错误');
    await page.getByLabel('密码').fill('local-browser-test-password');
    await page.getByRole('button', { name: '登录', exact: true }).click();
    await expect(page.getByRole('heading', { name: '订阅', level: 1, exact: true })).toBeVisible();
    expect(await context.cookies()).toEqual(expect.arrayContaining([expect.objectContaining({ name: 'miobridge_session', httpOnly: true })]));
    expect(await page.evaluate(() => document.cookie)).not.toContain('miobridge_session');
    expect((await context.request.get('/api/status')).status()).toBe(200);
    await page.getByRole('button', { name: '退出登录' }).click();
    await expect(page.getByRole('heading', { name: '登录 MioBridge' })).toBeVisible();
  } finally { await context.close(); }
});

test('订阅分发使用公网地址并能生成二维码；重试输入允许第三个数', async ({ page, request }) => {
  const updated = await request.patch('/api/config', { data: { path: 'app.public_base_url', value: 'https://subscriptions.example' } });
  expect(updated.ok()).toBe(true);
  await page.goto('/subscription');
  await expect(page.getByRole('textbox', { name: '订阅地址' })).toHaveValue('https://subscriptions.example/clash.yaml');
  await page.getByRole('button', { name: '二维码', exact: true }).click();
  await expect(page.getByAltText('订阅地址二维码')).toBeVisible();
  await page.goto('/manage/policy');
  const retry = page.getByLabel('重试间隔（分钟）');
  await retry.fill('1, 5,'); await expect(retry).toHaveValue('1, 5,');
  await retry.pressSequentially(' 15');
  const saved = page.waitForResponse(response => response.url().endsWith('/api/subscription-policy') && response.request().method() === 'PUT');
  await page.getByRole('button', { name: '保存策略', exact: true }).click();
  expect((await saved).ok()).toBe(true);
  const policy = await (await request.get('/api/subscription-policy')).json();
  expect(policy.data.retryDelaysMinutes).toEqual([1, 5, 15]);
});
