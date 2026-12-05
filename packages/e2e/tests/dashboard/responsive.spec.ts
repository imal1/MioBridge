import type { Locator } from '@playwright/test';
import { expect, test } from '../../fixtures/e2e.js';

async function expectWithinWidth(action: Locator) {
  await expect(action).toBeVisible();
  await expect.poll(() => action.evaluate(element => {
    const { left, right } = element.getBoundingClientRect();
    return left >= 0 && right <= document.documentElement.clientWidth;
  })).toBe(true);
}

test.describe('E00 · 移动端导航与响应式壳层', () => {
  test('页头的两个一级入口可往返订阅与管理', async ({ page }) => {
    await page.goto('/');
    const nav = page.locator('header').getByRole('navigation', { name: '一级导航' });
    await expect(nav.getByRole('link')).toHaveCount(2);
    for (const [path, name] of [['/manage', '管理'], ['/', '订阅']] as const) {
      await nav.getByRole('link', { name, exact: true }).click();
      await expect(page).toHaveURL(path);
      await expect(page.getByRole('heading', { level: 1, name, exact: true })).toBeVisible();
      await expect(nav.getByRole('link', { name, exact: true })).toHaveAttribute('aria-current', 'page');
      if (path === '/manage') {
        await page.getByRole('main').getByRole('link', { name: /^服务器/ }).click();
        await expect(page).toHaveURL('/nodes');
        await expect(page.getByRole('heading', { level: 1, name: '服务器' })).toBeVisible();
      }
    }
  });

  test('总览的 Clash 订阅均可直接复制、预览和下载', async ({ page }) => {
    await page.goto('/manage/status');
    const row = page.getByRole('row').filter({ hasText: '/clash.yaml' });
    await expectWithinWidth(row.getByRole('button', { name: '复制 URL' }));
    await expectWithinWidth(row.getByRole('button', { name: '预览' }));
    await expectWithinWidth(row.getByRole('link', { name: '下载' }));
  });

  test('任务历史在手机上保留重试、日志和唯一的顶栏生成入口', async ({ page, control }) => {
    for (const status of ['failed', 'blocked'] as const) {
      await control({ subscriptionJobStatus: status });
      await page.goto('/manage/jobs');
      const history = page.getByRole('table', { name: '任务历史' });
      await expectWithinWidth(page.getByRole('banner').getByRole('button', { name: '生成订阅' }));
      if (status === 'failed') await expectWithinWidth(history.getByRole('button', { name: '重试' }));
      else await expectWithinWidth(history.getByText('可从顶栏重新生成订阅。'));
      await expect(history.getByRole('button', { name: '强制发布' })).toHaveCount(0);
      await expectWithinWidth(history.getByRole('link', { name: '日志' }));
    }
  });

  test('移动端订阅首页与总览不产生水平页面溢出', async ({ page }) => {
    for (const [path, heading] of [['/', '订阅可用'], ['/manage/status', '总览']] as const) {
      await page.goto(path);
      await expect(page.getByRole('heading', { name: heading, exact: true })).toBeVisible();
      const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
      expect(overflow, path).toBeLessThanOrEqual(1);
    }
  });
});
