import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, vi } from 'vitest';
import { ArtifactService, ExternalSourceService, FileStateStore, MihomoAdapter, createRuntimePaths } from '../../src/index.js';

const roots: string[] = [];
afterEach(async () => { await Promise.all(roots.splice(0).map(root => rm(root, { recursive: true, force: true }))); });
const logger = { debug() {}, info() {}, warn() {}, error() {} };

export async function externalPublicationFixture(managedUrls: string[] = []) {
  const root = await mkdtemp(join(tmpdir(), 'mio-feed-publication-'));
  roots.push(root);
  const paths = createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: root } });
  const templates = new Map([[paths.templateFile, await readFile(new URL('../../resources/template.yaml', import.meta.url), 'utf8')]]);
  const fetch = vi.fn<(url: string) => Promise<string>>();
  let time = 0;
  const open = () => {
    const state = new FileStateStore(paths);
    const external = new ExternalSourceService(state, fetch, () => new Date(++time * 1000),
      async lines => new Map(lines.map(line => [line.id, 'reachable'])));
    const clash = new MihomoAdapter({ paths, runtimeDir: root, logger,
      fs: { exists: async path => templates.has(path), readFile: async path => templates.get(path)!, mkdir: vi.fn(), writeFile: vi.fn(), remove: vi.fn() },
      process: { which: async () => null, run: vi.fn() },
    });
    const artifacts = new ArtifactService({ config: { staticDir: paths.dataDir, logDir: paths.logDir, backupDir: paths.backupDir, clashFilename: 'clash.yaml' },
      state, logger, external, clash, local: { isAvailable: async () => false, extractNodeUrls: async () => [] },
      remote: { collectRemoteNodeSources: async () => ({
        sources: managedUrls.map(url => ({ url, nodeId: 'managed', location: '', kernel: 'sing-box' as const })), errors: [],
      }) },
    });
    return { external, artifacts };
  };
  const services = open();
  await services.external.create({ name: 'feed', url: 'https://feed.example/sub' });
  return { ...services, paths, templates, fetch, open };
}
