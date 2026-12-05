import { expect, test } from '../../fixtures/e2e.js';

const pages = [
  ['/', '订阅'],
  ['/subscription', '订阅'],
  ['/manage', '管理'],
  ['/sources', '外部订阅源'],
  ['/help', '开始使用 MioBridge'],
  ['/manage/jobs', '订阅生成'],
  ['/manage/policy', '定时策略'],
  ['/manage/status', '总览'],
  ['/nodes', '服务器'],
  ['/logs', '日志'],
  ['/api-docs', 'API'],
] as const;

const redirects = [
  ['/config', '/manage', '管理'],
  ['/deploy', '/nodes?tab=deploy', '服务器'],
  ['/agents', '/nodes?tab=agent', '服务器'],
  ['/runtimes', '/nodes?tab=runtime', '服务器'],
  ['/outputs', '/', '订阅'],
  ['/subscription-status', '/subscription', '订阅'],
  ['/actions', '/manage/jobs', '订阅生成'],
] as const;

test.describe('E00–E01 · 全局壳层与总览', () => {
  for (const [path, heading] of pages) {
    test(`直接访问 ${path} 可加载对应页面`, async ({ page }) => {
      await page.goto(path);
      await expect(page.getByRole('heading', { level: 1, name: heading })).toBeVisible();
      await expect(page.locator('#main-content')).toBeVisible();
    });
  }

  for (const [path, target, heading] of redirects) {
    test(`${path} 兼容入口重定向到 ${target}`, async ({ page }) => {
      await page.goto(path);
      await expect(page).toHaveURL(target);
      await expect(page.getByRole('heading', { level: 1, name: heading })).toBeVisible();
    });
  }

  test('反代子路径下的旧配置书签返回同一前缀的管理页', async ({ page }) => {
    const prefix = '/miobridge';
    // 模拟反代转发：去除路径前缀，并告知 Dashboard 对外的挂载路径。
    await page.route('**/miobridge/**', async route => {
      const url = new URL(route.request().url());
      url.pathname = url.pathname.slice(prefix.length);
      const response = await route.fetch({ url: url.href, headers: { ...route.request().headers(), 'x-forwarded-prefix': prefix } });
      await route.fulfill({ response });
    });
    await page.goto(prefix + '/config');
    await expect(page).toHaveURL(prefix + '/manage');
    await expect(page.getByRole('heading', { level: 1, name: '管理' })).toBeVisible();
    await expect(page.locator('a[href$="/config"]')).toHaveCount(0);
  });

  test('订阅与帮助页为本机地址提供公网地址设置命令', async ({ page }) => {
    for (const path of ['/subscription', '/help']) {
      await page.goto(path);
      await expect(page.getByText('miobridge config set app.public_base_url https://subscriptions.example.com', { exact: true })).toBeVisible();
      await expect(page.locator('a[href$="/config"]')).toHaveCount(0);
    }
  });

  test('桌面侧栏在订阅与管理之间切换并标记当前页', async ({ page }) => {
    await page.goto('/subscription');
    const nav = page.getByRole('navigation', { name: '一级导航' });
    await expect(nav.getByRole('link')).toHaveCount(2);
    await expect(nav.getByRole('link', { name: '订阅' })).toHaveAttribute('aria-current', 'page');
    const management = nav.getByRole('link', { name: '管理', exact: true });
    for (const [path, heading, advanced] of [
      ['/nodes', '服务器', false],
      ['/logs', '日志', true], ['/api-docs', 'API', true], ['/manage/status', '总览', true],
    ] as const) {
      await management.click();
      await expect(page).toHaveURL('/manage');
      const main = page.getByRole('main');
      await expect(main.getByRole('heading', { level: 1, name: '管理' })).toBeVisible();
      if (advanced) await main.locator('summary', { hasText: '高级' }).click();
      await main.locator(`a[href="${path}"]`).click();
      await expect(page).toHaveURL(path);
      await expect(main.getByRole('heading', { level: 1, name: heading })).toBeVisible();
      await expect(management).toHaveAttribute('aria-current', 'page');
    }
    const subscription = nav.getByRole('link', { name: '订阅', exact: true });
    await subscription.click();
    await expect(page).toHaveURL('/');
    await expect(subscription).toHaveAttribute('aria-current', 'page');
  });

  test('baseline 页面没有浏览器 JS 异常或 console.error', async ({ page }) => {
    const pageErrors: string[] = [];
    const consoleErrors: string[] = [];
    page.on('pageerror', error => pageErrors.push(error.stack ?? error.message));
    page.on('console', message => {
      // 夹具会切断所有跨源请求（见 fixtures/e2e.ts），浏览器为此产生的
      // 资源加载错误来自隔离守卫本身，不是产品缺陷；真正的 JS 异常仍会被捕获。
      if (message.type() === 'error' && /ERR_BLOCKED_BY_CLIENT/.test(message.text())) return;
      if (message.type() === 'error') consoleErrors.push(message.text());
    });

    for (const [path, heading] of pages) {
      await page.goto(path);
      await expect(page.getByRole('heading', { level: 1, name: heading })).toBeVisible();
      await page.waitForTimeout(100);
    }

    expect(pageErrors).toEqual([]);
    expect(consoleErrors).toEqual([]);
  });

  test('主题切换写入持久化设置，刷新后保持', async ({ page }) => {
    await page.goto('/');
    // 桌面壳层的切换在侧栏底部，按钮文案即目标模式。
    await page.getByRole('button', { name: '深色模式', exact: true }).click();
    await expect(page.locator('html')).toHaveClass(/dark/);
    await page.reload();
    await expect(page.locator('html')).toHaveClass(/dark/);
    await expect(page.getByRole('button', { name: '浅色模式', exact: true })).toBeVisible();
  });

  test('总览 24h/7d/30d 指标窗口均命中真实路由', async ({ page, snapshot }) => {
    await page.goto('/manage/status');
    await expect(page.getByRole('heading', { level: 1, name: '总览' })).toBeVisible();
    await page.getByRole('button', { name: '7d', exact: true }).click();
    await page.getByRole('button', { name: '30d', exact: true }).click();

    await expect.poll(async () => {
      const state = await snapshot();
      return state.requests.filter(request => request.path.startsWith('/api/metrics')).map(request => request.path);
    }).toEqual(expect.arrayContaining([
      expect.stringContaining('range=24h'),
      expect.stringContaining('range=7d'),
      expect.stringContaining('range=30d'),
    ]));
  });

  test('总览准确呈现就绪度、节点计数和Clash 订阅文件', async ({ page }) => {
    await page.goto('/manage/status');
    const main = page.locator('#main-content');

    await expect(main.getByText('1 台服务器待部署', { exact: true })).toBeVisible();
    await expect(main.getByText('1/1 可用', { exact: true })).toBeVisible();
    await expect(main.getByText('v1.19.0-e2e', { exact: true })).toBeVisible();
    await expect(main.getByText('Clash 订阅文件可用', { exact: true })).toBeVisible();
    await expect(main.getByText('服务器在线').locator('..')).toContainText('1/2');

    const artifacts = page.getByRole('table');
    const row = artifacts.locator('tbody tr');
    await expect(row).toHaveCount(1);
    await expect(row).toContainText('/clash.yaml');
    await expect(row).toContainText('新鲜');
    await expect(row.getByRole('link', { name: '下载' })).toBeVisible();
  });

  test('总览页头导航只做上下文跳转，不产生写请求', async ({ page, snapshot }) => {
    const workflow = [
      ['添加服务器', '/nodes', '服务器'],
      ['生成订阅', '/subscription', '订阅'],
    ] as const;

    for (const [label, href, heading] of workflow) {
      await page.goto('/manage/status');
      const link = page.getByRole('link', { name: label, exact: true });
      await expect(link).toHaveAttribute('href', href);
      await link.click();
      await expect(page.getByRole('heading', { level: 1, name: heading })).toBeVisible();
      const current = new URL(page.url());
      expect(`${current.pathname}${current.search}`).toBe(href);
    }

    // /api/subscription-jobs/preflight 是只读探测，只因需要请求体才用 POST，
    // 不会改动任何状态，所以不算「写请求」。
    const readOnlyProbes = ['/api/subscription-jobs/preflight'];
    const state = await snapshot();
    expect(state.requests.filter(request =>
      ['POST', 'PUT', 'PATCH', 'DELETE'].includes(request.method)
      && !readOnlyProbes.includes(request.path))).toEqual([]);
  });

  test('健康端点与 SPA fallback 保持服务边界', async ({ request }) => {
    const health = await request.get('/health');
    expect(health.ok()).toBeTruthy();
    expect(await health.json()).toMatchObject({ status: 'healthy' });

    const deepLink = await request.get('/nodes');
    expect(deepLink.ok()).toBeTruthy();
    expect(deepLink.headers()['content-type']).toContain('text/html');

    const favicon = await request.get('/favicon.svg');
    expect(favicon.ok()).toBeTruthy();
    expect(favicon.headers()['content-type']).toContain('image/svg+xml');
    expect(await favicon.text()).toContain('<svg');

    const missingApi = await request.get('/api/not-a-real-route');
    expect(missingApi.status()).toBe(404);
  });
});
