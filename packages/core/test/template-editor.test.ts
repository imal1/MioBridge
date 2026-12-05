import { access, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import YAML from 'yaml';
import { afterEach, describe, expect, it } from 'vitest';
import { ArtifactService, createRuntimePaths, ExternalSourceService, FileStateStore, MihomoAdapter, StatusService, type RuntimePaths } from '../src/index.js';
import { TemplateEditor } from '../src/config/templateEditor.js';

const roots: string[] = [];
afterEach(async () => { await Promise.all(roots.splice(0).map(path => rm(path, { recursive: true, force: true }))); });
const system = 'dns: {enable: true}\nproxy-groups:\n  - {name: Routes, type: select, proxies: [__MIOBRIDGE_NODES__]}\nrules: ["MATCH,Routes"]\n';
async function fixture(validate?: (source: string) => Promise<void>) {
  const root = await mkdtemp(join(tmpdir(), 'miobridge-template-'));
  roots.push(root);
  const paths = createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: root } });
  await writeFile(paths.templateFile, system);
  const editor = new TemplateEditor(paths, new FileStateStore(paths), async () => [{
    nodeId: 'local', location: '', kernel: 'sing-box', url: 'trojan://private-password@test.example:443#MyLine',
  }], { catalogSnapshot: async () => ({ sources: [], rows: [], removedIds: [], refreshedSourceIds: [] }) }, validate);
  return { paths, editor, user: join(root, 'template.user.yaml') };
}

function publicationFixture(paths: RuntimePaths, state: FileStateStore, external: ExternalSourceService, editor: TemplateEditor) {
  const logger = { debug() {}, info() {}, warn() {}, error() {} };
  const clash = new MihomoAdapter({ paths, runtimeDir: paths.dataDir, logger,
    fs: { exists: path => access(path).then(() => true, () => false), readFile: path => readFile(path, 'utf8'),
      mkdir: async path => { await mkdir(path, { recursive: true }); }, writeFile: (path, content) => writeFile(path, content),
      remove: path => rm(path, { force: true }) }, process: { which: async () => null, run: async () => { throw new Error('unexpected process'); } } });
  const config = { staticDir: paths.dataDir, logDir: paths.logDir, backupDir: paths.backupDir, clashFilename: 'clash.yaml' };
  const artifacts = new ArtifactService({ config, state, logger, external, clash, templateEditor: editor,
    local: { isAvailable: async () => false, extractNodeUrls: async () => [] },
    remote: { collectRemoteNodeSources: async () => ({ sources: [], errors: [] }) } });
  const status = new StatusService({ config, logger, mihomo: clash, metadata: { version: 'test' } });
  return { artifacts, clash, status };
}

describe('Dashboard template editor', () => {
  it('opens read-only, previews safely, and saves only managed fields onto the latest user file', async () => {
    const { editor, user, paths } = await fixture();
    const view = await editor.read();
    expect(view.origin).toBe('default');
    expect(view.lines).toMatchObject([{ selected: true, name: 'MyLine' }]);
    await expect(readFile(user)).rejects.toMatchObject({ code: 'ENOENT' });
    await writeFile(user, system.replace('dns: {enable: true}', 'secret: keep-only-on-server'));
    const input = { ...view.draft, rules: ['DOMAIN,example.com,DIRECT'] };
    const preview = await editor.preview(input);
    expect(JSON.stringify(preview)).not.toMatch(/private-password|keep-only-on-server/);
    expect(await readFile(user, 'utf8')).not.toContain('DOMAIN,example.com');
    await editor.save(input);
    expect(YAML.parse(await readFile(user, 'utf8'))).toMatchObject({ secret: 'keep-only-on-server', rules: ['DOMAIN,example.com,DIRECT','MATCH,Routes'] });
    expect(YAML.parse(await readFile(user, 'utf8'))).not.toHaveProperty('dns');
    expect(await readFile(paths.templateFile, 'utf8')).toBe(system);
  });

  it('rebases unmanaged fields changed on the server during save validation', async () => {
    let replaceDuringValidation: (() => Promise<void>) | undefined;
    const { editor, user } = await fixture(async () => {
      const replace = replaceDuringValidation;
      replaceDuringValidation = undefined;
      await replace?.();
    });
    const draft = (await editor.read()).draft;
    replaceDuringValidation = () => writeFile(user, system.replace('dns: {enable: true}', 'mixed-port: 9876'));
    await editor.save(draft);
    const document = YAML.parse(await readFile(user, 'utf8'));
    expect(document).toHaveProperty('mixed-port', 9876);
    expect(document).not.toHaveProperty('dns');
  });

  it('rejects malformed requests before reading or writing a template', async () => {
    const { editor, user } = await fixture();
    for (const invalid of [null, undefined, {}, { groups: [], overrides: null }]) {
      await expect(editor.preview(invalid)).rejects.toThrow('模板');
      await expect(editor.save(invalid)).rejects.toThrow('模板');
    }
    await expect(readFile(user)).rejects.toMatchObject({ code: 'ENOENT' });
  });

  it('publishes selected external lines, tracks credentials and names, and removes the last deleted line', async () => {
    const { paths, user } = await fixture();
    const state = new FileStateStore(paths);
    let upstream = 'trojan://one@first.example:443#Shared\ntrojan://two@second.example:443#Shared';
    const external = new ExternalSourceService(state, async () => upstream, undefined,
      async lines => new Map(lines.map(({ id, proxy }) => [id, proxy.server === 'first.example' ? 'reachable' : 'unreachable'])));
    const source = await external.create({ name: 'Feed', url: 'https://feed.example/sub' });
    const editor = new TemplateEditor(paths, state, async () => [], external);
    external.onLinesRemoved = ids => editor.pruneRemoved(ids);
    const { artifacts, clash } = publicationFixture(paths, state, external, editor);
    expect(await artifacts.preflight()).toMatchObject({ nodesEstimated: 2 });
    await external.refresh(source.id);
    expect(await artifacts.preflight()).toMatchObject({ nodesEstimated: 1 });
    await artifacts.updateSubscription();
    expect(YAML.parse((await artifacts.getFileContent('clash.yaml')).toString()).proxies)
      .toMatchObject([{ server: 'first.example' }]);
    await expect(readFile(user)).rejects.toMatchObject({ code: 'ENOENT' });
    const view = await editor.read();
    const kept = view.lines[1]!;
    const groups = [{ name: 'Pinned', type: 'select', enabled: true, members: [kept.id] }];
    await editor.save({ ...view.draft, overrides: { [kept.id]: true, [view.lines[0]!.id]: false }, groups, fallback: 'Pinned' });
    expect(await artifacts.preflight()).toMatchObject({ nodesEstimated: 1, ready: true });
    await artifacts.updateSubscription();
    async function published() { return YAML.parse((await artifacts.getFileContent('clash.yaml')).toString()); }
    expect(await published()).toMatchObject({ proxies: [{ name: kept.name, password: 'two' }], 'proxy-groups': [{ name: 'Pinned', proxies: [kept.name] }] });
    expect(await published()).not.toHaveProperty('x-miobridge-lines');
    const temporary = YAML.parse(await clash.convertToClashByContent('trojan://other@third.example:443#Third'));
    expect(temporary['proxy-groups'][0]).toMatchObject({ name: 'Routes', proxies: ['Third'] });
    upstream = 'trojan://rotated@second.example:443#Renamed';
    await external.refresh(source.id);
    expect((await editor.read()).lines).toMatchObject([{ id: kept.id, name: 'Renamed', selected: true }]);
    await artifacts.updateSubscription();
    expect(await published()).toMatchObject({ proxies: [{ name: 'Renamed', password: 'rotated' }], 'proxy-groups': [{ proxies: ['Renamed'] }] });
    await external.update(source.id, { enabled: false });
    const dormant = await editor.read();
    await editor.save({ ...dormant.draft, rules: ['DOMAIN,example.com,DIRECT'] });
    await external.update(source.id, { enabled: true });
    expect((await editor.read()).draft.groups[0]?.members).toEqual([kept.id]);
    upstream = 'proxies: []';
    await external.refresh(source.id);
    expect(await readFile(user, 'utf8')).not.toContain(kept.id);
    expect(await artifacts.preflight()).toMatchObject({ nodesEstimated: 0, ready: true });
    await artifacts.updateSubscription();
    const emptyGroup = (await published())['proxy-groups'][0];
    expect(emptyGroup.proxies).toEqual([]);
    expect(emptyGroup['include-all-proxies']).toBe(true);
    expect(new RegExp(emptyGroup.filter).test('an unrelated line')).toBe(false);
    expect(YAML.parse(await readFile(user, 'utf8'))['proxy-groups'][0]).not.toHaveProperty('include-all-proxies');
  });

  it.each(['automatic', 'manual'] as const)('publishes partial and zero matches for %s selections with safe diagnostic names', async mode => {
    const { paths } = await fixture();
    const state = new FileStateStore(paths);
    const links = ['North', 'South', 'East', 'trojan://private-value@private.example:443'].map((name, index) =>
      `trojan://fixture${index}@host${index}.example:443#${encodeURIComponent(name)}`);
    let upstream = links.join('\n');
    let now = 0;
    const external = new ExternalSourceService(state, async () => {
      if (!upstream) throw new Error('fetch failed');
      return upstream;
    }, () => new Date(now), async lines => new Map(lines.map(({ id }) => [id, mode === 'automatic' ? 'reachable' : 'unreachable'])));
    const source = await external.create({ name: 'feed', url: 'https://feed.example/sub' });
    await external.refresh(source.id);
    const editor = new TemplateEditor(paths, state, async () => [], external);
    const view = await editor.read();
    if (mode === 'manual') await editor.save({ ...view.draft, overrides: Object.fromEntries(view.lines.map(line => [line.id, true])) });
    const { artifacts, status } = publicationFixture(paths, state, external, editor);
    expect((await artifacts.updateSubscription()).nodesCount).toBe(4);

    upstream = links.slice(0, 2).join('\n');
    const partial = await artifacts.preflight();
    const partialWarning = '模板已选 4 条线路，本次匹配 2 条，缺失线路：East、名称已隐藏';
    expect(partial).toMatchObject({ ready: true, nodesEstimated: 2, warnings: [partialWarning] });
    const reduced = await artifacts.updateSubscription({ snapshot: partial.snapshot });
    expect(reduced.nodesCount).toBe(2);
    expect(reduced.warnings).toContain(partialWarning);
    expect(await status.getStatus()).toMatchObject({ nodesCount: 2 });
    const previous = await artifacts.getFileContent('clash.yaml');
    upstream = '';
    now += 73 * 3600_000;
    expect(await artifacts.preflight()).toMatchObject({ ready: false });
    await expect(artifacts.updateSubscription()).rejects.toThrow('没有找到有效');
    expect(await artifacts.getFileContent('clash.yaml')).toEqual(previous);

    upstream = 'trojan://replacement@unrelated.example:443#Unrelated';
    const empty = await artifacts.preflight();
    expect(empty).toMatchObject({ ready: true, nodesEstimated: 0 });
    expect(empty.warnings.join()).toContain('模板已选 4 条线路，本次匹配 0 条');
    expect(empty.warnings.join()).not.toContain('private-value');
    const published = await artifacts.updateSubscription({ snapshot: empty.snapshot });
    expect(published.nodesCount).toBe(0);
    expect(published.warnings).toContain(empty.warnings[0]);
    expect(YAML.parse((await artifacts.getFileContent('clash.yaml')).toString()).proxies).toEqual([]);
    expect(await status.getStatus()).toMatchObject({ clashExists: true, nodesCount: 0 });
    expect((await editor.read()).lines.filter(line => line.selected)).toHaveLength(4);
  });

  it('resolves an on-disk group to its original line when a new line takes its old name', async () => {
    const { paths } = await fixture();
    const state = new FileStateStore(paths);
    let feed = 'trojan://old@one.example:443#Original';
    const external = new ExternalSourceService(state, async () => feed, undefined,
      async lines => new Map(lines.map(({ id }) => [id, 'reachable'])));
    const source = await external.create({ name: 'feed', url: 'https://feed.example/sub' });
    await external.refresh(source.id);
    const editor = new TemplateEditor(paths, state, async () => [], external);
    const before = await editor.read();
    const id = before.lines[0]!.id;
    await editor.save({ ...before.draft, groups: [{ name: 'Routes', type: 'select', enabled: true, members: [id] }] });
    feed = 'trojan://new@one.example:443#Renamed\ntrojan://another@two.example:443#Original';
    await external.refresh(source.id);
    const after = await editor.read();
    expect(after.draft.groups[0]?.members).toEqual([id]);
    expect(YAML.parse(after.preview)['proxy-groups'][0].proxies).toEqual(['Renamed']);
  });

  it('blocks publication when a managed snapshot contains a proxy that cannot be converted', async () => {
    const { editor, paths } = await fixture();
    await editor.save((await editor.read()).draft);
    const service = new ArtifactService({
      config: { staticDir: paths.dataDir, logDir: paths.logDir, backupDir: paths.backupDir, clashFilename: 'clash.yaml' },
      logger: { debug() {}, info() {}, warn() {}, error() {} }, templateEditor: editor,
      local: { isAvailable: async () => false, extractNodeUrls: async () => [] },
      remote: { collectRemoteNodeSources: async () => ({ sources: [], errors: [] }) },
      clash: { checkHealth: async () => false, convertToClashByContent: async () => 'proxies: []',
        convertToClashByProxies: async proxies => YAML.stringify({ proxies }) } });
    await service.ensureDirectories();
    const published = join(paths.dataDir, 'clash.yaml');
    await writeFile(published, 'previous artifact');
    const snapshot = { sources: ['trojan://pw@ok.example:443#ok','ssr://token@bad.example:443#bad']
      .map(url => ({ nodeId: 'remote', kernel: 'xray' as const, location: '', url })), errors: [] };
    await expect(service.updateSubscription({ snapshot })).rejects.toThrow('无法转换');
    expect(await readFile(published,'utf8')).toBe('previous artifact');
  });

  it('keeps group membership while an automatically selected line is temporarily unreachable', async () => {
    const { paths } = await fixture();
    const state = new FileStateStore(paths);
    let health: 'reachable' | 'unreachable' = 'reachable';
    const external = new ExternalSourceService(state, async () => 'trojan://one@one.example:443#Line', undefined,
      async lines => new Map(lines.map(({ id }) => [id, health])));
    const source = await external.create({ name: 'feed', url: 'https://feed.example/sub' });
    await external.refresh(source.id);
    const editor = new TemplateEditor(paths, state, async () => [], external);
    const view = await editor.read();
    const members = [view.lines[0]!.id];
    const groups = [{ name: 'Routes', type: 'select', enabled: true, members }];
    await editor.save({ ...view.draft, groups });
    health = 'unreachable';
    await external.refresh(source.id);
    const offline = await editor.read();
    expect(offline.lines[0]?.selected).toBe(false);
    expect(offline.draft.groups[0]?.members).toEqual(members);
    const saved = await editor.save({ ...offline.draft, rules: ['DOMAIN,keep.example,DIRECT'] });
    expect(YAML.parse(saved.preview)['proxy-groups'][0].proxies).toEqual([]);
    expect((await editor.publication(await external.catalogSources()))?.sources).toEqual([]);
    health = 'reachable';
    await external.refresh(source.id);
    const online = await editor.read();
    expect(online.draft.groups[0]?.members).toEqual(members);
    expect(YAML.parse(online.preview)['proxy-groups'][0].proxies).toEqual(['Line']);
  });

  it('preserves same-name group ownership across temporarily disabled sources and saves', async () => {
    const { paths } = await fixture();
    const state = new FileStateStore(paths);
    const external = new ExternalSourceService(state, async url => url.includes('first')
      ? 'trojan://one@one.example:443#Shared' : 'trojan://two@two.example:443#Shared');
    const first = await external.create({ name: 'one', url: 'https://first.example/sub' });
    const second = await external.create({ name: 'two', url: 'https://second.example/sub' });
    await external.refresh(first.id);
    await external.refresh(second.id);
    const editor = new TemplateEditor(paths, state, async () => [], external);
    const view = await editor.read();
    const ids = view.lines.map(line => line.id);
    await editor.save({ ...view.draft, overrides: Object.fromEntries(ids.map(id => [id, true])),
      groups: [{ name: 'Routes', type: 'select', enabled: true, members: ids }] });
    await external.update(first.id, { enabled: false });
    await editor.save((await editor.read()).draft);
    await external.update(first.id, { enabled: true });
    expect((await editor.read()).draft.groups[0]!.members).toEqual(ids);
  });

  it('falls back to the system template after an invalid server edit and honors later edits to groups', async () => {
    const { editor, user } = await fixture();
    await writeFile(user, 'rules: [');
    const before = await editor.read();
    expect(before.origin).toBe('default');
    expect(await readFile(user, 'utf8')).toBe('rules: [');
    await editor.save(before.draft);
    const document = YAML.parse(await readFile(user, 'utf8'));
    document.rules = ['DOMAIN,manual.example,REJECT', 'MATCH,DIRECT'];
    await writeFile(user, YAML.stringify(document));
    expect((await editor.read()).draft).toMatchObject({ rules: ['DOMAIN,manual.example,REJECT'], fallback: 'DIRECT' });
  });
});
