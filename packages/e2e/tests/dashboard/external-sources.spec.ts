import { devices, expect, test, type Page } from '@playwright/test';
import { createDashboardApp, createNodeCore } from '@miobridge/cli';
import { copyFile, mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parse } from 'yaml';
import { createNodeDashboardDependencies } from '../../../cli/dist/dashboard/server/nodeDependencies.js';

const file = (path: string) => fileURLToPath(new URL(path, import.meta.url));
const secret = 'fixture-token-57';
const node = (name: string) => `trojan://fixture@${name}.example.test:443#${name}`;

async function addSource(page: Page, name: string, host: string) {
  await page.getByRole('button', { name: '添加外部源' }).click();
  const form = page.getByRole('dialog');
  await form.getByLabel('来源名称').fill(name);
  await form.getByLabel('上游订阅地址').fill(`https://${host}/subscription?token=${secret}`);
  await form.getByRole('button', { name: '保存' }).click();
  await expect(form).toHaveCount(0);
}

test('管理外部源后发布 Clash 订阅，支持缓存回退、恢复、停用和删除', async ({ page, browser }, info) => {
  test.setTimeout(90_000);
  const dir = await mkdtemp(join(tmpdir(), 'miobridge-external-e2e-'));
  let primary: string | null = node('primary');
  const composition = createNodeCore({
    env: { MIOBRIDGE_CONFIG_DIR: dir },
    local: { isAvailable: async () => true, extractNodeUrls: async () => [node('local')] },
    remote: { collectRemoteNodeSources: async () => ({ sources: [], errors: [] }) },
    probeExternalLines: async lines => new Map(lines.map(line => [line.id, 'reachable'])),
    fetchExternalSubscription: async url => {
      if (new URL(url).hostname === 'backup.example.test') return node('backup');
      if (primary === null) throw new Error('模拟上游暂时不可用');
      return primary;
    },
  });
  const app = createDashboardApp({
    auth: composition.core.auth, root: file('../../../frontend/dist/'), fallbackToIndex: true,
    reservedPaths: ['/api', '/health', '/clash.yaml', '/subscription.txt', '/raw.txt'],
    dependencies: createNodeDashboardDependencies(composition),
  });
  try {
    await copyFile(file('../../../core/resources/template.yaml'), composition.paths.templateFile);
    const auth = await composition.core.auth.ensure(false);
    const origin = await app.listen({ host: '127.0.0.1', port: 0 });
    const login = await page.request.post(`${origin}/api/auth/login`, { data: { token: auth.admin_token } });
    expect(login.ok()).toBe(true);
    await page.goto(`${origin}/manage`);
    await page.getByRole('link', { name: /外部订阅源/ }).click();
    await expect(page.getByText(/暂无外部订阅源/)).toBeVisible();
    await addSource(page, '主来源', 'primary.example.test');
    await addSource(page, '备用来源', 'backup.example.test');
    await page.reload();
    const card = page.getByRole('listitem').filter({ has: page.getByRole('heading', { name: '主来源' }) });
    await expect(card).toContainText('尚未刷新');

    await expect(page.getByRole('main').getByRole('button', { name: '生成订阅' })).toHaveCount(0);
    await card.getByRole('button', { name: '刷新线路', exact: true }).click();
    await expect(card.getByText(/主控线路检测/)).toBeVisible();
    await expect(card).toContainText('连通');
    expect((await page.request.get(`${origin}/clash.yaml`)).status()).toBe(404);
    await page.getByRole('button', { name: '粘贴节点链接' }).click();
    const batch = page.getByRole('dialog');
    await batch.getByLabel('来源名称').fill('临时链接');
    await batch.getByLabel('原始订阅文本').fill(node('pasted'));
    await batch.getByRole('button', { name: '保存' }).click();
    await expect(batch).toHaveCount(0);
    await page.reload();
    const pasted = page.getByRole('listitem').filter({ has: page.getByRole('heading', { name: '临时链接' }) });
    await pasted.getByRole('button', { name: '查看线路' }).click();
    await expect(pasted).toContainText('未检测');
    await pasted.getByRole('button', { name: '删除' }).click();
    await page.getByRole('button', { name: '确认删除' }).click();
    await expect(pasted).toHaveCount(0);

    async function generateAndRead(expected: string[]) {
      const submitted = page.waitForResponse(response => response.url().endsWith('/api/subscription-jobs') && response.request().method() === 'POST');
      await page.getByRole('banner').getByRole('button', { name: '生成订阅', exact: true }).click();
      const result = await (await submitted).json();
      expect(result.data?.jobId).toBeTruthy();
      await expect.poll(async () => (await (await page.request.get(`${origin}/api/subscription-jobs/${result.data.jobId}`)).json()).data?.status).toMatch(/^(succeeded|partial)$/);
      await expect(page).toHaveURL(origin + '/sources');
      await page.getByRole('navigation', { name: '一级导航' }).getByRole('link', { name: '订阅', exact: true }).click();
      await expect(page.getByRole('status').filter({ hasText: '最近任务' })).toContainText(`${expected.length} 个节点`);
      await expect(page.getByRole('heading', { name: '订阅可用' })).toBeVisible();
      const response = await page.request.get(`${origin}/clash.yaml`);
      expect(response.ok()).toBe(true);
      const clash = await response.text();
      const hosts = expected.map(name => `${name}.example.test`).sort();
      expect(parse(clash).proxies.map((proxy: { server: string }) => proxy.server).sort()).toEqual(hosts);
      await expect(page.locator('body')).not.toContainText(secret);
      await page.goBack();
      await expect(page.getByRole('heading', { name: '外部订阅源' })).toBeVisible();
    }

    await generateAndRead(['local', 'primary', 'backup']);
    await expect(card).toContainText('刷新成功');
    primary = null;
    await generateAndRead(['local', 'primary', 'backup']);
    await expect(card).toContainText('刷新失败，已使用缓存');
    await expect(card).toContainText('读取上游订阅失败');
    await page.evaluate(() => scrollTo(0, 0));
    await page.screenshot({ path: info.outputPath('external-sources-desktop.png'), scale: 'css' });
    const mobile = await browser.newContext({ ...devices['Pixel 7'], viewport: { width: 390, height: 844 }, locale: 'zh-CN', timezoneId: 'Asia/Shanghai', storageState: await page.context().storageState() });
    try {
      const phone = await mobile.newPage();
      await phone.goto(`${origin}/sources`);
      await expect(phone.getByText('刷新失败，已使用缓存', { exact: true })).toBeVisible();
      await expect(phone.locator('body')).not.toContainText(secret);
      expect(await phone.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
      await phone.screenshot({ path: info.outputPath('external-sources-mobile.png'), scale: 'css' });
    } finally { await mobile.close(); }

    primary = node('recovered');
    await card.getByRole('button', { name: '刷新线路', exact: true }).click();
    await expect(card.getByText('recovered', { exact: true })).toBeVisible();
    await generateAndRead(['local', 'recovered', 'backup']);
    await expect(card).toContainText('刷新成功');
    await expect(card.getByText('未使用', { exact: true })).toBeVisible();
    await card.getByRole('button', { name: '停用' }).click();
    await expect(card.getByRole('button', { name: '重新启用' })).toBeVisible();
    await generateAndRead(['local', 'backup']);
    await card.getByRole('button', { name: '重新启用' }).click();
    await generateAndRead(['local', 'recovered', 'backup']);
    await card.getByRole('button', { name: '删除' }).click();
    await page.getByRole('button', { name: '确认删除' }).click();
    await expect(card).toHaveCount(0);
    await generateAndRead(['local', 'backup']);
  } finally {
    await app.close();
    await rm(dir, { recursive: true, force: true });
  }
});
