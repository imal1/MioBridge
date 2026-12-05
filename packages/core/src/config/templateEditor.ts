import { createHash, randomUUID } from 'node:crypto';
import { readFile, rename, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import YAML from 'yaml';
import { mergeSubscriptionSources, type CollectedProxySource } from '../artifacts/sources.js';
import { MihomoAdapter, MIHOMO_RESERVED_NAMES, clashProxyReferences, type ClashProxy } from '../kernels/mihomoAdapter.js';
import type { RuntimePaths } from '../runtime/runtimePaths.js';
import type { StateStore } from '../state/stateStore.js';
import { isCurrentDefaultTemplate, isPreviousDefaultTemplate } from './templateVersions.js';
import { buildRulePacks, compilePolicy, decodePolicy, type TemplateDraft, type TemplateGroup } from './templatePolicy.js';

type Health = 'reachable' | 'unreachable' | 'untested';
interface ExternalCatalogRow {
  id: string; sourceId: string; sourceName: string; health: Health; checkedAt: string | null;
}
interface ExternalCatalog {
  catalogSnapshot(): Promise<{ sources: CollectedProxySource[]; rows: ExternalCatalogRow[]; removedIds: string[]; refreshedSourceIds: string[] }>;
}
export interface TemplateLine {
  id: string; name: string; protocol: string; ownerId: string; ownerName: string;
  kind: 'server' | 'external'; health: Health; checkedAt: string | null; selected: boolean; defaultSelected: boolean;
}
export interface TemplateEditorView {
  origin: 'user' | 'default';
  lines: TemplateLine[];
  draft: TemplateDraft;
  presets: TemplateGroup[];
  rulePacks: ReturnType<typeof buildRulePacks>;
  preview: string;
}
export type TemplateView = TemplateEditorView;

const marker = 'x-miobridge-lines';

function record(value: unknown): value is Record<string, unknown> {
  return !!value && typeof value === 'object' && !Array.isArray(value);
}

function assertDraft(value: unknown): asserts value is TemplateDraft {
  if (!record(value) || !record(value.overrides) || !Array.isArray(value.groups) || !Array.isArray(value.rules) ||
      !Array.isArray(value.packs) || typeof value.fallback !== 'string') throw new Error('模板需要线路选择、策略组和规则');
}

function proxyOf(source: CollectedProxySource): ClashProxy | null {
  return source.clashProxy ?? MihomoAdapter.parseProxyUri(source.url);
}

function metadata(document: Record<string, unknown>) {
  const value = document[marker];
  const overrides: Record<string, boolean> = Object.create(null);
  const names: Record<string, string> = Object.create(null);
  if (record(value)) {
    if (record(value.overrides)) for (const [id, selected] of Object.entries(value.overrides)) {
      if (typeof selected === 'boolean') overrides[id] = selected;
    }
    if (record(value.names)) for (const [id, name] of Object.entries(value.names)) {
      if (typeof name === 'string') names[id] = name;
    }
  }
  return { names, overrides };
}

function parseTemplate(source: string) {
  const doc = YAML.parseDocument(source, { prettyErrors: false, uniqueKeys: true });
  if (doc.errors.length || !YAML.isMap(doc.contents)) throw new Error('模板 YAML 无效');
  const data: unknown = doc.toJS({ maxAliasCount: 50 });
  if (!record(data)) throw new Error('模板必须是映射');
  return { doc, data, source };
}

function lineKey(source: CollectedProxySource, proxy: ClashProxy, includeCredentials: boolean) {
  const { name: _name, ...connection } = proxy;
  if (!includeCredentials) {
    delete connection.uuid;
    delete connection.password;
  }
  const serialized = JSON.stringify([source.nodeId, source.kernel, connection], (_key, value) => record(value)
    ? Object.fromEntries(Object.keys(value).sort().map(key => [key, value[key]])) : value);
  return 'server:' + createHash('sha256').update(serialized).digest('hex');
}

function tagManaged(sources: readonly CollectedProxySource[], requireConvertible: boolean): CollectedProxySource[] {
  const lines = sources.flatMap<{ source: CollectedProxySource; proxy: ClashProxy | null; id: string | undefined }>(source => {
    if (source.kernel === 'external') return [{ source, proxy: null, id: source.lineId }];
    const proxy = proxyOf(source);
    if (!proxy && requireConvertible) throw new Error('纳管服务器含有无法转换的代理线路');
    return proxy ? [{ source, proxy, id: lineKey(source, proxy, false) }] : [];
  });
  const credentials = new Map<string, Set<string>>();
  for (const { id, source, proxy } of lines) if (proxy && id) {
    const variants = credentials.get(id) ?? new Set<string>();
    variants.add(lineKey(source, proxy, true));
    credentials.set(id, variants);
  }
  return lines.flatMap(({ source, proxy, id }) => {
    if (!id) return [];
    return [{ ...source, lineId: proxy && credentials.get(id)!.size > 1 ? lineKey(source, proxy, true) : id }];
  });
}

interface NamedLine { line: TemplateLine; source: CollectedProxySource }

function catalog(candidates: CollectedProxySource[], rows: ExternalCatalogRow[], groups: string[],
  priorNames: Record<string, string>, removed: Set<string>, requireConvertible: boolean): NamedLine[] {
  const external = new Map(rows.map(row => [row.id, row]));
  const tagged = tagManaged(candidates, requireConvertible).filter(source => source.kernel !== 'external' || external.has(source.lineId!));
  const present = new Set(tagged.map(source => source.lineId));
  // A temporary outage must not let a different line claim a name still used by the saved template.
  const dormantNames = Object.entries(priorNames).filter(([id]) => !present.has(id) && !removed.has(id)).map(([, name]) => name);
  const merged = mergeSubscriptionSources(tagged, [], [...groups, ...dormantNames], true);
  if (merged.blockingErrors.length) throw new Error('线路含有无效或不唯一的上游引用');
  return merged.sources.flatMap(source => {
    const proxy = proxyOf(source);
    if (!proxy || !source.lineId) return [];
    const id = source.lineId;
    const row = external.get(id);
    const defaultSelected = !row || row.health === 'reachable';
    return [{ source, line: {
      id, name: proxy.name, protocol: proxy.type,
      ownerId: row?.sourceId ?? source.nodeId, ownerName: row?.sourceName ?? source.nodeName ?? (source.nodeId === 'local' ? '本机' : source.nodeId),
      kind: row ? 'external' : 'server', health: row?.health ?? 'untested', checkedAt: row?.checkedAt ?? null,
      defaultSelected, selected: defaultSelected,
    } }];
  });
}

function groupNames(data: Record<string, unknown>): string[] {
  const groups = data['proxy-groups'];
  return Array.isArray(groups) ? groups.flatMap(group => record(group) && typeof group.name === 'string' ? [group.name] : []) : [];
}

function missingSelectionWarning(candidates: CollectedProxySource[], snapshot: Awaited<ReturnType<ExternalCatalog['catalogSnapshot']>>,
  document: Record<string, unknown>, matched: CollectedProxySource[]) {
  const { names, overrides } = metadata(document);
  const seen = new Set(tagManaged(candidates, false).map(source => source.lineId));
  const missing = new Map<string, string>();
  for (const [id, name] of Object.entries(names)) {
    if (id.startsWith('server:') && overrides[id] !== false && !seen.has(id)) missing.set(id, name);
  }
  // Compare against the same deduplicated catalog shown in the editor. A second
  // feed can contain a copy which was never a separate selectable line.
  if (snapshot.rows.some(row => !seen.has(row.id) && (overrides[row.id] ?? row.health === 'reachable'))) {
    const managed = candidates.filter(source => source.kernel !== 'external');
    const expected = catalog([...managed, ...snapshot.sources], snapshot.rows, groupNames(document), names, new Set(snapshot.removedIds), false);
    for (const { line, source } of expected) {
      if (line.kind !== 'external' || seen.has(line.id) || !(overrides[line.id] ?? line.defaultSelected)) continue;
      const proxy = proxyOf(source);
      const sensitive = proxy && Object.entries(proxy).some(([field, value]) =>
        /password|uuid|token|private-key|client-key/i.test(field) && typeof value === 'string' && value && line.name.includes(value));
      missing.set(line.id, sensitive ? '名称已隐藏' : line.name);
    }
  }
  if (!missing.size) return;
  const labels = [...missing.values()].map(name =>
    /:\/\/|@|(?:password|token|secret|authorization|uuid|private.key)\s*[:=]|-----BEGIN|[\r\n\0]/i.test(name) ? '名称已隐藏' : name);
  return `模板已选 ${matched.length + missing.size} 条线路，本次匹配 ${matched.length} 条，缺失线路：${labels.join('、')}`;
}

function decode(data: Record<string, unknown>, lines: TemplateLine[], packs: ReturnType<typeof buildRulePacks>): TemplateDraft {
  const { names, overrides } = metadata(data);
  // Resolve the names actually written to the file, even if two current lines have swapped their export suffixes.
  const references = [...lines, ...Object.entries(names).map(([id, name]) => ({ id, name }))];
  return { ...decodePolicy(data, references, packs), overrides };
}

function applyDraft(draft: TemplateDraft, entries: NamedLine[], removed: Set<string>, latest: Record<string, unknown>,
  packs: ReturnType<typeof buildRulePacks>, defaults: Record<string, unknown>, validateSelection: boolean) {
  if (!record(draft) || !record(draft.overrides) || !Array.isArray(draft.groups)) throw new Error('模板编辑内容无效');
  const priorNames = metadata(latest).names;
  const available = new Set(entries.map(entry => entry.line.id));
  const overrides: Record<string, boolean> = Object.create(null);
  for (const [id, value] of Object.entries(draft.overrides)) {
    if (!available.has(id) && !Object.hasOwn(priorNames, id) && !removed.has(id)) throw new Error('所选线路不存在，请刷新清单');
    if (typeof value !== 'boolean') throw new Error('线路选择必须为布尔值');
    if (!removed.has(id)) overrides[id] = value;
  }
  const lines = entries.map(({ line }) => ({ ...line, selected: overrides[line.id] ?? line.defaultSelected }));
  const selected = lines.filter(line => line.selected);
  const selectedNames = new Set<string>([...MIHOMO_RESERVED_NAMES, ...selected.map(line => line.name)]);
  if (validateSelection) for (const { source, line } of entries) {
    if (!source.clashProxy || !selectedNames.has(line.name)) continue;
    if (clashProxyReferences(source.clashProxy).some(([, name]) => typeof name !== 'string' || !selectedNames.has(name))) {
      throw new Error('已选择的线路依赖未勾选的代理，请一并勾选');
    }
  }
  const excluded = new Set([...removed, ...Object.keys(overrides).filter(id => overrides[id] === false)]);
  const groups = draft.groups.map(group => {
    if (!record(group) || !Array.isArray(group.members)) throw new Error('策略组格式无效');
    return { ...group, members: group.members.filter(member => !excluded.has(member)) };
  });
  const normalized = { ...draft, overrides, groups };
  const dormant = [
    ...lines.filter(line => !line.selected && !excluded.has(line.id)),
    ...Object.entries(priorNames).filter(([id]) => !available.has(id) && !excluded.has(id)).map(([id, name]) => ({ id, name })),
  ];
  const dormantIds = new Set(dormant.map(line => line.id));
  const visibleGroups = groups.map(group => ({ ...group, members: group.members.filter(member => !dormantIds.has(member)) }));
  const policy = compilePolicy({ ...normalized, groups: visibleGroups }, selected, latest, packs, defaults);
  const savedPolicy = dormant.length ? compilePolicy(normalized, [...selected, ...dormant], latest, packs, defaults) : policy;
  return { lines, draft: normalized, policy, savedPolicy, selected };
}

export class TemplateEditor {
  private readonly userFile: string;
  constructor(private readonly paths: RuntimePaths, private readonly state: StateStore,
    private readonly managedSources: () => Promise<CollectedProxySource[]>, private readonly external: ExternalCatalog,
    private readonly validate?: (document: string, proxies: ClashProxy[]) => Promise<void>) {
    this.userFile = join(paths.baseDir, 'template.user.yaml');
  }

  private async defaults() {
    let source = await readFile(this.paths.templateFile, 'utf8');
    if (isPreviousDefaultTemplate(source)) {
      const staged = await readFile(this.paths.templateFile + '.new', 'utf8').catch(() => '');
      if (isCurrentDefaultTemplate(staged)) source = staged;
    }
    return parseTemplate(source);
  }
  private async user() {
    try { return parseTemplate(await readFile(this.userFile, 'utf8')); }
    catch { return null; }
  }

  private async edit(input?: TemplateDraft, save = false): Promise<TemplateEditorView> {
    const [system, managed] = await Promise.all([this.defaults(), this.managedSources()]);
    const packs = buildRulePacks(system.data);
    const work = async (attempt = 0): Promise<TemplateEditorView> => {
      const [user, snapshot] = await Promise.all([this.user(), this.external.catalogSnapshot()]);
      const { sources: external, rows, removedIds } = snapshot;
      const latest = user ?? { ...system, doc: system.doc.clone() };
      const draftGroupNames = input && Array.isArray(input.groups) ? input.groups.flatMap(g => g?.enabled && typeof g.name === 'string' ? [g.name] : []) : groupNames(latest.data);
      const removed = new Set(removedIds);
      const entries = catalog([...managed, ...external], rows, draftGroupNames, metadata(latest.data).names, removed, Boolean(input));
      const lines = entries.map(entry => entry.line);
      const draft = input ?? decode(latest.data, lines, packs);
      const applied = applyDraft(draft, entries, removed, latest.data, packs, system.data, Boolean(input));
      if (input) {
        for (const [key, value] of Object.entries(applied.policy)) latest.doc.set(key, value);
        latest.doc.delete('proxies');
        const names = metadata(latest.data).names;
        for (const id of removed) delete names[id];
        for (const line of applied.lines) names[line.id] = line.name;
        latest.doc.set(marker, { overrides: applied.draft.overrides, names });
        const selected = new Set(applied.selected.map(line => line.id));
        const proxies = entries.filter(({ line }) => selected.has(line.id)).map(({ source }) => proxyOf(source)!);
        if (this.validate) {
          try { await this.validate(latest.doc.toString({ lineWidth: 0 }), proxies); }
          catch { throw new Error('模板未通过 mihomo 校验，请检查线路、策略组和规则'); }
        }
        if (save) {
          for (const [key, value] of Object.entries(applied.savedPolicy)) latest.doc.set(key, value);
          if (!await this.write(latest.doc, user?.source)) {
            if (attempt >= 2) throw new Error('服务器模板正被其他操作持续修改，请重新保存');
            return work(attempt + 1);
          }
        }
      }
      if (save) delete applied.draft.resetGroups;
      return {
        origin: user || save ? 'user' : 'default', lines: applied.lines, draft: applied.draft,
        presets: decodePolicy(system.data, lines, packs).groups, rulePacks: packs,
        preview: YAML.stringify({ proxies: applied.selected.map(({ name, protocol }) => ({ name, type: protocol })),
          'proxy-groups': applied.policy['proxy-groups'].map(group => ({
            name: group.name, type: group.type, proxies: Array.isArray(group.proxies)
              ? group.proxies.flatMap(member => member === '__MIOBRIDGE_NODES__' ? applied.selected.map(line => line.name) : [member]) : [],
          })), rules: applied.policy.rules }),
      };
    };
    return save ? this.state.withLock('subscription-publication', work) : work();
  }

  private async write(document: YAML.Document, expected: string | undefined) {
    const temporary = this.userFile + '.' + randomUUID() + '.tmp';
    try {
      await writeFile(temporary, document.toString({ lineWidth: 0 }), { mode: 0o600 });
      if ((await this.user())?.source !== expected) return false;
      await rename(temporary, this.userFile);
      return true;
    } finally { await rm(temporary, { force: true }); }
  }

  read() { return this.edit(); }
  async preview(input: unknown) { assertDraft(input); return this.edit(input); }
  async save(input: unknown) { assertDraft(input); return this.edit(input, true); }

  async publication(candidates: CollectedProxySource[]) {
    const [user, snapshot] = await Promise.all([this.user(), this.external.catalogSnapshot()]);
    const { rows, removedIds, refreshedSourceIds } = snapshot;
    if (!user || !record(user.data[marker])) {
      if (!refreshedSourceIds.length && !removedIds.length) return null;
      const latest = user ?? await this.defaults();
      const refreshed = new Set(refreshedSourceIds);
      const reachable = new Set(rows.filter(row => row.health === 'reachable').map(row => row.id));
      const filtered = candidates.filter(source => !source.externalSourceId || !refreshed.has(source.externalSourceId) ||
        (source.lineId && reachable.has(source.lineId)));
      const merged = mergeSubscriptionSources(filtered, [], groupNames(latest.data), true);
      if (merged.blockingErrors.length) throw new Error(merged.blockingErrors.join('；'));
      if (!merged.sources.length) latest.doc.set(marker, {});
      return { document: latest.doc.toString({ lineWidth: 0 }), sources: merged.sources, knownCandidates: candidates.length,
        selectionWarning: missingSelectionWarning(candidates, snapshot, latest.data, merged.sources),
        removedIds: new Set(removedIds), legacyCatalogDefaults: true };
    }
    const system = await this.defaults();
    const packs = buildRulePacks(system.data);
    const entries = catalog(candidates, rows, groupNames(user.data), metadata(user.data).names, new Set(removedIds), true);
    const draft = decode(user.data, entries.map(entry => entry.line), packs);
    // A transient source outage can withhold a line without removing it from the template on disk.
    const present = new Set(entries.map(entry => entry.line.id));
    const unavailable = Object.keys(metadata(user.data).names).filter(id => !present.has(id));
    const applied = applyDraft(draft, entries, new Set([...removedIds, ...unavailable]), user.data, packs, system.data, true);
    for (const [key, value] of Object.entries(applied.policy)) user.doc.set(key, value);
    const selected = new Set(applied.selected.map(line => line.id));
    const sources = entries.filter(entry => selected.has(entry.line.id)).map(entry => entry.source);
    return { document: user.doc.toString({ lineWidth: 0 }), removedIds: new Set(removedIds), knownCandidates: candidates.length,
      selectionWarning: missingSelectionWarning(candidates, snapshot, user.data, sources), legacyCatalogDefaults: false, sources };
  }

  async pruneRemoved(ids: readonly string[]) {
    if (!ids.length) return;
    const removed = new Set(ids);
    const prune = async (attempt = 0): Promise<void> => {
      const user = await this.user();
      if (!user || !record(user.data[marker])) return;
      const { names, overrides } = metadata(user.data);
      const staleNames = new Set<string>();
      let dirty = false;
      for (const id of removed) {
        if (names[id] !== undefined) { staleNames.add(names[id]!); delete names[id]; dirty = true; }
        if (overrides[id] !== undefined) { delete overrides[id]; dirty = true; }
      }
      if (!dirty) return;
      const pruneGroups = (groups: unknown[]) => groups.map(group => record(group) && Array.isArray(group.proxies)
        ? { ...group, proxies: group.proxies.filter(member => !staleNames.has(member) && !removed.has(member)) } : group);
      const groups = user.data['proxy-groups'];
      if (Array.isArray(groups)) user.doc.set('proxy-groups', pruneGroups(groups));
      const policy = user.data['x-miobridge-policy'];
      if (record(policy) && Array.isArray(policy.disabled)) {
        user.doc.set('x-miobridge-policy', { ...policy, disabled: pruneGroups(policy.disabled) });
      }
      user.doc.set(marker, { names, overrides });
      if (!await this.write(user.doc, user.source)) {
        if (attempt >= 2) throw new Error('服务器模板正被其他操作持续修改，请重新刷新来源');
        await prune(attempt + 1);
      }
    };
    await this.state.withLock('subscription-publication', prune);
  }
}
