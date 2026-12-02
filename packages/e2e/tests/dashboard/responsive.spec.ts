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

  test('总览的每个订阅文件均可直接复制、预览和下载', async ({ page }) => {
    await page.goto('/manage/status');
    for (const file of ['raw.txt', 'subscription.txt', 'clash.yaml']) {
      const row = page.getByRole('row').filter({ hasText: `/${file}` });
      await expectWithinWidth(row.getByRole('button', { name: '复制 URL' }));
      await expectWithinWidth(row.getByRole('button', { name: '预览' }));
      await expectWithinWidth(row.getByRole('link', { name: '下载' }));
    }
  });

  test('任务历史的重试、强制发布和日志操作均在屏幕宽度内', async ({ page, control }) => {
    for (const [status, action] of [['failed', '重试'], ['blocked', '强制发布']] as const) {
      await control({ subscriptionJobStatus: status });
      await page.goto('/manage/jobs');
      const history = page.getByRole('table', { name: '任务历史' });
      await expectWithinWidth(history.getByRole('button', { name: action }));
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
