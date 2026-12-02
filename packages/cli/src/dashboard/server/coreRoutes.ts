import type { DashboardRouteRegistrar, DashboardServerDependencies } from './composition.js';
import { contentDisposition, type DashboardRequest, type DashboardResponse } from './http.js';

const NOW = () => new Date().toISOString();

/**
 * Register core status, update, health, and artifact-file routes.
 * Method/status/body/header contracts implement the stable dashboard API.
 */
export function registerCoreRoutes(
  registrar: DashboardRouteRegistrar,
  deps: DashboardServerDependencies,
): void {
  // GET /api/status
  registrar.register({
    method: 'GET',
    path: '/api/status',
    handler: async (_req: DashboardRequest, res: DashboardResponse) => {
      try {
        const status = await deps.core.getStatus();
        res.json({ success: true, data: status, timestamp: NOW() });
      } catch (error: unknown) {
        const msg = error instanceof Error ? error.message : 'Unknown error';
        res.status(500).json({ success: false, error: msg, timestamp: NOW() });
      }
    },
  });

  registrar.register({ method: 'GET', path: '/api/update', handler: (_req, res) => { res.header('Allow', 'POST'); res.status(405).json({ success: false, error: 'Use POST /api/update', timestamp: NOW() }); } });
  // POST /api/update
  registrar.register({
    method: 'POST',
    path: '/api/update',
    handler: async (_req: DashboardRequest, res: DashboardResponse) => {
      try {
        const result = await deps.core.updateSubscription();
        if (!result.success || !result.clashGenerated) {
          res.status(500).json({ success: false, error: result.errors?.join('；') || result.message, timestamp: NOW() });
          return;
        }
        res.json({ success: true, data: result, message: '订阅更新成功', timestamp: NOW() });
      } catch (error: unknown) {
        const msg = error instanceof Error ? error.message : 'Unknown error';
        res.status(500).json({ success: false, error: msg, timestamp: NOW() });
      }
    },
  });

  // GET /health
  registrar.register({
    method: 'GET',
    path: '/health',
    handler: async (_req: DashboardRequest, res: DashboardResponse) => {
      try {
        const status = await deps.core.getStatus();
        res.json({
          status: 'healthy',
          timestamp: NOW(),
          uptime: process.uptime(),
          memory: process.memoryUsage(),
          version: status.version,
        });
      } catch (error: unknown) {
        const msg = error instanceof Error ? error.message : 'Unknown error';
        res.status(503).json({ status: 'unhealthy', error: msg, timestamp: NOW() });
      }
    },
  });

  registrar.register({
    method: 'GET',
    path: '/api/file/clash',
    handler: async (req, res) => {
      try {
        const content = String(await deps.core.artifacts.getFileContent('clash.yaml'));
        res.header('Content-Type', 'text/yaml; charset=utf-8');
        res.header('Content-Disposition', contentDisposition(req.query, 'clash.yaml'));
        res.text(content);
      } catch (error: unknown) {
        const msg = error instanceof Error ? error.message : 'Unknown error';
        res.status(404).text(`获取文件失败: ${msg}`);
      }
    },
  });
}
