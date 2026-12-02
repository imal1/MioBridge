import type { DashboardRouteRegistrar, DashboardServerDependencies } from './composition.js';
import { contentDisposition } from './http.js';

export function registerCompatRoutes(
  registrar: DashboardRouteRegistrar,
  deps: DashboardServerDependencies,
): void {
  registrar.register({
    method: 'GET',
    path: '/clash.yaml',
    handler: async (req, res) => {
      try {
        const content = String(await deps.core.artifacts.getFileContent('clash.yaml'));
        res.header('Content-Type', 'text/yaml; charset=utf-8');
        res.header('Cache-Control', 'private, no-store');
        res.header('profile-update-interval', '6');
        res.header('Content-Disposition', contentDisposition(req.query, 'MioBridge.yaml'));
        res.text(content);
      } catch {
        res.status(404).text('Not Found');
      }
    },
  });
}
