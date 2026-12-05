import type { APIRequestContext } from '@playwright/test';
import { expect, test } from '../../fixtures/e2e.js';

type EffectiveConfigResponse = {
  readonly data: { readonly config: Readonly<Record<string, unknown>> };
};

type ErrorEnvelope = {
  readonly success: boolean;
  readonly error?: { readonly code: string; readonly message: string };
};

async function effectiveConfig(request: APIRequestContext) {
  const response = await request.get('/api/config/effective');
  expect(response.ok()).toBeTruthy();
  return (await response.json() as EffectiveConfigResponse).data.config;
}

test.describe('E16 · 配置失败边界', () => {
  test('原子保存失败后生效配置不变', async ({ request, control }) => {
    const before = await effectiveConfig(request);
    await control({ configSaveFailure: true });
    const response = await request.patch('/api/config', {
      data: { changes: [{ path: 'app.port', value: 4401 }] },
    });
    expect(response.ok()).toBe(false);
    expect((await response.json() as ErrorEnvelope).success).toBe(false);
    expect(await effectiveConfig(request)).toEqual(before);
  });
});

test.describe('E17 · 配置导入与恢复边界', () => {
  test('非法 YAML 导入被拒绝且不改变生效配置', async ({ request }) => {
    const before = await effectiveConfig(request);
    const response = await request.post('/api/config/import/preview', {
      data: { source: 'app: [unterminated' },
    });
    expect(response.status()).toBe(400);
    const body = await response.json() as ErrorEnvelope;
    expect(body.success).toBe(false);
    // 错误必须来自解析器本身并定位到出错位置，而不是笼统的“导入失败”。
    expect(body.error?.message).toMatch(/line \d+, column \d+/);
    expect(await effectiveConfig(request)).toEqual(before);
  });

  test('恢复失败不改变 effective 配置', async ({ request, control }) => {
    const changed = await request.patch('/api/config', {
      data: { changes: [{ path: 'app.port', value: 4403 }] },
    });
    expect(changed.ok()).toBeTruthy();
    const before = await effectiveConfig(request);
    await control({ configRestoreFailure: true });
    const response = await request.post('/api/config/restore');
    expect(response.ok()).toBe(false);
    expect((await response.json() as ErrorEnvelope).success).toBe(false);
    expect(await effectiveConfig(request)).toEqual(before);
  });
});

test.describe('E18 · Webhook 禁用、网络与空历史', () => {
  test('Webhook 未启用时拒绝发送且不产生投递记录', async ({ request, snapshot }) => {
    const disabled = await request.patch('/api/config', {
      data: { changes: [{ path: 'notifications.webhook.enabled', value: false }] },
    });
    expect(disabled.ok()).toBeTruthy();

    const response = await request.post('/api/notifications/test');
    expect(response.status()).toBe(400);
    expect((await response.json() as ErrorEnvelope).error?.message).toContain('Webhook 尚未启用');
    expect((await snapshot()).webhooks).toEqual([]);
  });

  test('Webhook 网络失败被隔离守卫拦截并呈现错误', async ({ request, snapshot }) => {
    const external = await request.patch('/api/config', {
      data: { changes: [{ path: 'notifications.webhook.url', value: 'https://blocked.e2e.invalid/hook' }] },
    });
    expect(external.ok()).toBeTruthy();

    const response = await request.post('/api/notifications/test');
    expect(response.status()).toBe(502);
    // The harness blocks any egress off its own origin; nothing may be delivered.
    expect((await response.json()).data).toMatchObject({ ok: false, attempts: 4 });
    expect((await snapshot()).webhooks).toEqual([]);
  });

  test('空通知历史返回明确空集合', async ({ request }) => {
    const response = await request.get('/api/notifications/history');
    expect(response.ok()).toBeTruthy();
    const body = await response.json() as { data: { records: unknown[] } };
    expect(body.data.records).toEqual([]);
  });
});
