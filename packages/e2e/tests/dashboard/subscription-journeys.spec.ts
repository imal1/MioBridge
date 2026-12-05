import type { Page } from '@playwright/test';
import { expect, test } from '../../fixtures/e2e.js';

async function openManagement(page: Page) {
  await page.goto('/');
  const navigation = page.getByRole('navigation', { name: '一级导航' });
  await expect(navigation.getByRole('link')).toHaveText(['订阅', '管理']);
  await navigation.getByRole('link', { name: '管理' }).click();
  await expect(page).toHaveURL(/\/manage$/);
}

test('订阅首页可直接复制 Clash 地址，操作始终在视口宽度内', async ({ page, context, baseURL }) => {
  await context.grantPermissions(['clipboard-read', 'clipboard-write']);
  await page.goto('/');
  const address = page.getByRole('region', { name: '订阅地址' });
  const copy = address.getByRole('button', { name: '复制订阅地址', exact: true });
  await expect(address.getByText('Clash / mihomo', { exact: true })).toBeVisible();
  await expect(page.getByRole('heading', { name: '订阅可用' })).toBeInViewport();
  await expect(page.locator('time[datetime]')).toBeInViewport();
  await expect(copy).toBeInViewport({ ratio: 1 });

  const expected = new URL('/clash.yaml', baseURL).href;
  await expect(address.getByRole('textbox', { name: '订阅地址' })).toHaveValue(expected);
  for (const action of [copy, address.getByRole('button', { name: '二维码' }), address.getByRole('button', { name: '预览' }), address.getByRole('link', { name: '下载' })]) {
    await expect(action).toBeVisible();
    const withinWidth = await action.evaluate(element => {
      const { left, right } = element.getBoundingClientRect();
      return left >= 0 && right <= document.documentElement.clientWidth;
    });
    expect(withinWidth).toBe(true);
  }
  await copy.click();
  await expect.poll(() => page.evaluate(() => navigator.clipboard.readText())).toBe(expected);
});

test('生成失败后仍可复制旧订阅并查看该任务日志', async ({ page, control, snapshot }) => {
  await control({ subscriptionJobStatus: 'failed' });
  await page.goto('/');
  await expect(page.getByText('上次生成失败，旧订阅仍可用。', { exact: false })).toBeVisible();
  await expect(page.getByRole('button', { name: '复制订阅地址' })).toBeEnabled();
  const job = (await snapshot()).subscriptionJobs?.find(item => item.status === 'failed');
  expect(job?.id).toBeTruthy();
  await page.getByRole('link', { name: '查看原因' }).click();
  await expect(page.getByRole('textbox', { name: '任务 ID' })).toHaveValue(String(job?.id));
  await expect(page.locator('figure pre')).toContainText('FIXTURE_FAILURE');
});

test('历史部分成功任务保留上次 Clash 配置，并显示脱敏后的失败原因', async ({ page, control }) => {
  await control({ subscriptionJobStatus: 'partial', clashGenerationFailed: true, artifactStale: 'clash.yaml' });
  await page.goto('/');
  const reason = page.getByRole('link', { name: '查看原因' });
  await expect(page.getByText('上次生成失败，旧订阅仍可用。', { exact: false })).toBeVisible();
  await expect(page.getByRole('button', { name: '复制订阅地址' })).toBeEnabled();
  await expect(page.locator('time[datetime]')).toHaveAttribute('datetime', '2026-01-01T00:00:00.000Z');
  await reason.click();
  const log = page.locator('figure pre');
  await expect(log).toContainText('配置验证失败，策略组不存在');
  await expect(log).toContainText('一个远端来源不可用');
  await expect(log).not.toContainText('private-path');
  await expect(log).not.toContainText('fixture-token');
});

test('订阅首页一键生成首份 Clash 配置，并保留任务历史入口', async ({ page, control, snapshot }) => {
  await control({ artifactsMissing: true });
  await page.goto('/');
  await expect(page.getByRole('heading', { name: '尚未生成订阅' })).toBeVisible();
  const submitted = page.waitForResponse(response =>
    new URL(response.url()).pathname === '/api/subscription-jobs' && response.request().method() === 'POST');
  await page.getByRole('banner').getByRole('button', { name: '生成订阅', exact: true }).click();
  const response = await submitted;
  expect(response.status()).toBe(202);
  const { data: { jobId } } = await response.json();
  await expect(page).toHaveURL(/\/$/);
  await expect(page.getByRole('heading', { name: '订阅可用' })).toBeVisible();
  await expect(page.getByRole('link', { name: '下载' })).toHaveAttribute('href', /\/clash\.yaml\?download=1$/);
  const state = await snapshot();
  expect(state.subscriptionJobs).toEqual(expect.arrayContaining([expect.objectContaining({ id: jobId })]));
  const requests = state.requests.filter(request => request.method === 'POST' && request.path === '/api/subscription-jobs');
  expect(requests).toHaveLength(1);
  expect(requests[0]?.headers?.['idempotency-key']).toBeTruthy();
  await page.getByRole('link', { name: '任务历史' }).click();
  await expect(page).toHaveURL(/\/manage\/jobs$/);
});

test('首次未生成时保留添加来源入口，并显示生成被拒的原因', async ({ page, control }) => {
  await control({ artifactsMissing: true, subscriptionReady: false });
  await page.goto('/');
  await expect(page.getByRole('heading', { name: '尚未生成订阅' })).toBeVisible();
  await expect(page.getByRole('button', { name: '复制订阅地址' })).toBeDisabled();
  await expect(page.getByRole('link', { name: '添加外部订阅源' })).toHaveAttribute('href', '/sources');
  await expect(page.getByRole('link', { name: '添加服务器' })).toHaveAttribute('href', '/nodes?intent=add');
  const update = page.getByRole('banner').getByRole('button', { name: '生成订阅', exact: true });
  await update.click();
  await expect(page.getByRole('alert')).toContainText('提交生成任务失败：没有可读来源');
  await expect(update).toBeEnabled();
  await expect(page).toHaveURL(/\/$/);
});

test('从管理添加外部源，刷新后保留名称与脱敏地址', async ({ page }) => {
  await openManagement(page);
  await page.getByRole('link', { name: /外部订阅源/ }).click();
  await expect(page).toHaveURL(/\/sources$/);
  await page.getByRole('button', { name: '添加外部源' }).click();
  const dialog = page.getByRole('dialog', { name: '添加外部源' });
  await dialog.getByLabel('来源名称').fill('旅程测试源');
  await dialog.getByLabel('上游订阅地址').fill('https://feed.example.test/subscription?token=journey-test');
  await dialog.getByRole('button', { name: '保存' }).click();
  const source = page.getByRole('listitem').filter({ has: page.getByRole('heading', { name: '旅程测试源' }) });
  await expect(source).toBeVisible();
  await page.reload();
  await expect(source).toContainText('feed.example.test');
  await expect(source).toContainText('已启用');
  await expect(source).not.toContainText('journey-test');
});

test('从管理找到心跳中断的服务器并查看失败的体检项', async ({ page, request }) => {
  // 只停止本次测试夹具内的 Agent，让列表状态与体检结果来自同一台离线服务器。
  const stopped = await request.post('/api/cluster/agent/stop', { data: { nodeId: 'node-ready' } });
  expect(stopped.ok()).toBeTruthy();
  await openManagement(page);
  await page.getByRole('link', { name: /^服务器/ }).click();
  await expect(page).toHaveURL(/\/nodes$/);
  const offline = page.getByRole('row').filter({ hasText: /心跳中断|离线/ });
  await offline.getByRole('link', { name: '上海边缘节点' }).click();
  await expect(page).toHaveURL(/\/nodes\/node-ready$/);
  await page.reload();
  await expect(page.getByRole('heading', { name: '上海边缘节点' })).toBeVisible();
  await page.getByRole('tab', { name: 'Agent', exact: true }).click();
  await page.getByRole('button', { name: '开始体检' }).click();
  const check = page.getByRole('list', { name: '体检结果' }).getByRole('listitem').filter({ hasText: '公开健康接口' });
  await expect(check).toContainText('失败');
  await expect(check).toContainText('公开健康接口不可达');
  await expect(page.getByRole('list', { name: '体检结果' })).toContainText('服务未运行');
});

test('外部源编辑弹窗支持键盘进入、取消并将焦点还给触发按钮', async ({ page }) => {
  await page.goto('/sources');
  const add = page.getByRole('button', { name: '添加外部源' });
  await add.focus();
  await page.keyboard.press('Enter');
  const dialog = page.getByRole('dialog', { name: '添加外部源' });
  await expect(dialog.getByLabel('来源名称')).toBeFocused();
  await page.keyboard.press('Tab');
  await expect(dialog.getByLabel('上游订阅地址')).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(dialog).toHaveCount(0);
  await expect(add).toBeFocused();
});
