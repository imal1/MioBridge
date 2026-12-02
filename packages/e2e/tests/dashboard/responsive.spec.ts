import { expect, test } from '../../fixtures/e2e.js';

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

  test('移动端订阅首页与总览不产生水平页面溢出', async ({ page }) => {
    for (const [path, heading] of [['/', '订阅可用'], ['/manage/status', '总览']] as const) {
      await page.goto(path);
      await expect(page.getByRole('heading', { name: heading, exact: true })).toBeVisible();
      const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
      expect(overflow, path).toBeLessThanOrEqual(1);
    }
  });
});
