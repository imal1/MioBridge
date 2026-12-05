import { expect, test } from '@playwright/test';
import { createDashboardApp, createNodeCore } from '@miobridge/cli';
import { copyFile, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parse, stringify } from 'yaml';
import { createNodeDashboardDependencies } from '../../../cli/dist/dashboard/server/nodeDependencies.js';

const file = (path: string) => fileURLToPath(new URL(path, import.meta.url));

test('从管理页勾选线路、查看规则、保存模板，再发布同一份 Clash 订阅', async ({ page, playwright }) => {
  test.setTimeout(60_000);
  const dir = await mkdtemp(join(tmpdir(), 'mio-template-e2e-'));
  const user = join(dir, 'template.user.yaml');
  let refreshes = 0;
  let hosts = ['one', 'two'];
  let password = 'first-test-password';
  const composition = createNodeCore({
    env: { MIOBRIDGE_CONFIG_DIR: dir },
    local: { isAvailable: async () => false, extractNodeUrls: async () => [] },
    remote: { collectRemoteNodeSources: async () => ({ sources: [], errors: [] }) },
    fetchExternalSubscription: async () => {
      refreshes++;
      return hosts.map(host => `trojan://${password}@${host}.example.test:443#same`).join('\n');
    },
    probeExternalLines: async entries => new Map(entries.map(({ id, proxy }) => [id,
      proxy.server === 'one.example.test' ? 'reachable' : 'unreachable'])),
  });
  const app = createDashboardApp({ auth: composition.core.auth, root: file('../../../frontend/dist/'),
    fallbackToIndex: true, reservedPaths: ['/api', '/health', '/clash.yaml', '/raw.txt', '/subscription.txt'],
    dependencies: createNodeDashboardDependencies(composition) });
  const anonymous = await playwright.request.newContext();
  try {
    await copyFile(file('../../../core/resources/template.yaml'), composition.paths.templateFile);
    const system = await readFile(composition.paths.templateFile, 'utf8');
    const auth = await composition.core.auth.ensure(false);
    const origin = await app.listen({ host: '127.0.0.1', port: 0 });
    const api = origin + '/api';
    expect((await anonymous.get(api + '/template')).status()).toBe(401);
    expect((await anonymous.post(api + '/template/preview', { data: {} })).status()).toBe(401);
    expect((await anonymous.put(api + '/template', { data: {} })).status()).toBe(401);
    expect((await page.request.post(api + '/auth/login', { data: { token: auth.admin_token } })).ok()).toBe(true);
    expect((await page.request.put(api + '/template', { data: {} })).status()).toBe(400);
    const source = await page.request.post(api + '/subscription-sources', { data: { name: '远端测试源', url: 'https://source.example.test/catalog' } });
    const sourceId = (await source.json()).data.source.id;
    const refresh = () => page.request.post(api + '/subscription-sources/' + sourceId + '/refresh');
    expect((await refresh()).ok()).toBe(true);
    const before = refreshes;
    await page.goto(origin + '/manage');
    await page.getByRole('link', { name: /订阅模板/ }).click();
    await expect(page.getByText('已选 1 / 2 条线路')).toBeVisible();
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
    await page.getByRole('checkbox', { name: '选择远端测试源的全部线路' }).click();
    await expect(page.getByText('已选 2 / 2 条线路')).toBeVisible();
    await page.getByRole('tab', { name: '规则', exact: true }).click();
    const showPack = page.getByRole('button', { name: /^查看.+的规则$/ }).first();
    await showPack.click();
    await expect(page.getByRole('dialog').getByRole('listitem').first()).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(showPack).toBeFocused();
    await page.getByLabel('匹配值').fill('priority.example.test');
    await page.getByLabel('例外规则目标').selectOption('DIRECT');
    await page.getByRole('button', { name: '添加例外' }).click();
    await page.getByRole('button', { name: '校验并预览' }).click();
    const preview = page.getByRole('dialog', { name: '模板预览' });
    await expect(preview).toContainText('DOMAIN,priority.example.test,DIRECT');
    await expect(preview).not.toContainText(password);
    await expect(readFile(user)).rejects.toMatchObject({ code: 'ENOENT' });
    await page.keyboard.press('Escape');
    // A server-side edit between opening the page and saving controls all unmanaged fields.
    const modified = parse(system);
    delete modified.dns;
    modified['mixed-port'] = 9876;
    await writeFile(user, stringify(modified));
    await page.getByRole('button', { name: '保存模板', exact: true }).click();
    await expect(page.getByText('模板已保存。', { exact: true })).toBeVisible();
    const saved = parse(await readFile(user, 'utf8'));
    expect(saved.dns).toBeUndefined();
    expect(saved['mixed-port']).toBe(9876);
    expect(saved.rules[0]).toBe('DOMAIN,priority.example.test,DIRECT');
    expect(saved.rules.at(-1)).toMatch(/^MATCH,/);
    expect(refreshes).toBe(before);
    expect((await page.request.get(origin + '/clash.yaml')).status()).toBe(404);
    password = 'rotated-test-password';
    await page.reload();
    await expect(page.getByText('已选 2 / 2 条线路')).toBeVisible();
    await page.getByRole('tab', { name: '规则', exact: true }).click();
    await page.getByLabel('匹配值').fill('next.example.test');
    await page.getByLabel('例外规则目标').selectOption('DIRECT');
    await page.getByRole('button', { name: '添加例外' }).click();
    await expect(page.getByText('有未保存的修改')).toBeVisible();
    await expect(page.getByRole('button', { name: '保存并更新订阅' })).toHaveCount(0);
    await page.getByRole('navigation', { name: '一级导航' }).getByRole('link', { name: '订阅', exact: true }).click();
    hosts = ['one'];
    const writes: string[] = [];
    page.on('request', request => {
      const path = new URL(request.url()).pathname;
      if ((path === '/api/template' && request.method() === 'PUT') ||
          (path === '/api/subscription-jobs' && request.method() === 'POST')) writes.push(path);
    });
    const posted = page.waitForResponse(r => r.url().endsWith('/api/subscription-jobs') && r.request().method() === 'POST');
    await page.getByRole('banner').getByRole('button', { name: '生成订阅' }).click();
    const job = (await (await posted).json()).data.jobId;
    expect(writes).toEqual(['/api/template', '/api/subscription-jobs']);
    await expect.poll(async () => (await (await page.request.get(api + '/subscription-jobs/' + job)).json()).data.status).toMatch(/^(succeeded|partial)$/);
    const published = parse(await (await page.request.get(origin + '/clash.yaml')).text());
    expect(published.proxies).toHaveLength(1);
    expect(published.proxies.every((line: { password: string }) => line.password === password)).toBe(true);
    expect(published.rules).toContain('DOMAIN,next.example.test,DIRECT');
    expect(published.rules).toEqual(parse(await readFile(user, 'utf8')).rules);
    expect(published['mixed-port']).toBe(9876);
    const warning = /已选 2 条线路，本次匹配 1 条，缺失线路：.+/;
    await expect(page.getByRole('list', { name: '任务提示' })).toContainText(warning);
    await page.getByRole('link', { name: '任务历史' }).click();
    const record = page.getByRole('row').filter({ has: page.getByRole('link', { name: '日志', exact: true }) });
    await record.getByText(/^任务提示/).click();
    await expect(record.getByText(warning)).toBeVisible();
    expect(await readFile(composition.paths.templateFile, 'utf8')).toBe(system);
  } finally {
    await anonymous.dispose();
    await app.close();
    await rm(dir, { recursive: true, force: true });
  }
});
