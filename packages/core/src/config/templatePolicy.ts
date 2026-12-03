import { isIP } from 'node:net';
import { createHash } from 'node:crypto';
import { MIHOMO_RESERVED_NAMES } from '../kernels/mihomoAdapter.js';

export interface TemplateGroup { name: string; type: string; enabled: boolean; members: string[] }
export interface RulePack { id: string; name: string; target: string; rules: string[] }
export interface TemplateDraft {
  resetGroups?: boolean;
  overrides: Record<string, boolean>;
  groups: TemplateGroup[];
  rules: string[];
  packs: { id: string; target: string }[];
  fallback: string;
}
type Document = Record<string, unknown>;
type Line = { id: string; name: string };
const builtins = new Set<string>(MIHOMO_RESERVED_NAMES);
const placeholder = '__MIOBRIDGE_NODES__';
const metadataKey = 'x-miobridge-policy';
const isObject = (value: unknown): value is Document => typeof value === 'object' && value !== null && !Array.isArray(value);
const isText = (value: unknown): value is string => typeof value === 'string' && value.trim().length > 0 && !/[\r\n\0]/.test(value);

function parseRule(rule: string) {
  const fields = rule.split(',').map(field => field.trim());
  let targetIndex = fields.length - 1;
  while (targetIndex > 1 && ['no-resolve', 'src'].includes(fields[targetIndex]!)) targetIndex--;
  const type = fields[0]!;
  if (!/^[A-Z][A-Z0-9-]*$/.test(type) || !isText(fields[targetIndex]) ||
      (type === 'MATCH' ? fields.length !== 2 : targetIndex < 2 || fields.slice(1, targetIndex).some(field => !field))) {
    throw new Error('规则格式无效，请检查类型、匹配值和目标');
  }
  return { type, fields, targetIndex, target: fields[targetIndex]! };
}

function retarget(rule: string, target: string) {
  const parsed = parseRule(rule);
  parsed.fields[parsed.targetIndex] = target;
  return parsed.fields.join(',');
}

function scenario(rule: string, target: string) {
  if (target.includes('Gemini')) return 'Google 与 Gemini';
  if (target.includes('AI')) return 'AI 服务';
  if (target === 'REJECT') return '广告拦截';
  if (rule.startsWith('GEOIP,')) return '地区 IP 分流';
  if (rule.startsWith('IP-CIDR') || rule.includes(',local,')) return '本地网络';
  if (rule.startsWith('GEOSITE,private,')) return '私有域名';
  if (rule.startsWith('GEOSITE,category-dev,')) return '开发服务';
  if (rule.startsWith('GEOSITE,apple,')) return 'Apple 服务';
  return target === 'DIRECT' ? '直连服务' : '代理服务';
}

// Keep consecutive rules together so unpacking every preset preserves the shipped ordering.
export function buildRulePacks(defaults: Document): RulePack[] {
  const packs: RulePack[] = [];
  for (const raw of Array.isArray(defaults.rules) ? defaults.rules : []) {
    if (!isText(raw)) continue;
    const { type, target } = parseRule(raw);
    if (type === 'MATCH') continue;
    const name = scenario(raw, target);
    let pack = packs.at(-1);
    if (!pack || pack.name !== name || pack.target !== target) {
      const id = createHash('sha256').update(raw).digest('hex').slice(0, 16);
      pack = { id, name, target, rules: [] };
      packs.push(pack);
    }
    pack.rules.push(raw);
  }
  return packs;
}

function rawGroups(document: Document): Document[] {
  return Array.isArray(document['proxy-groups']) ? document['proxy-groups'].filter(isObject) : [];
}

export function decodePolicy(document: Document, lines: readonly Line[], packs: readonly RulePack[]): Omit<TemplateDraft, 'overrides'> {
  const metadata = document[metadataKey];
  const enabled = rawGroups(document);
  const names = new Set(enabled.map(group => group.name));
  const disabled = isObject(metadata) && Array.isArray(metadata.disabled)
    ? metadata.disabled.filter((group): group is Document => isObject(group) && !names.has(group.name)) : [];
  const ids = new Map(lines.map(line => [line.name, line.id]));
  const groups = [...enabled, ...disabled].map(group => ({
    name: String(group.name ?? ''), type: String(group.type ?? 'select'), enabled: names.has(group.name),
    members: (Array.isArray(group.proxies) ? group.proxies : []).filter(isText)
      .map(member => member === placeholder ? '*' : names.has(member) || builtins.has(member) ? member : ids.get(member) ?? member),
  }));
  const rules = Array.isArray(document.rules) ? document.rules.filter(isText) : [];
  let fallback = 'DIRECT';
  if (rules.at(-1)?.startsWith('MATCH,')) fallback = parseRule(rules.pop()!).target;
  const selected: TemplateDraft['packs'] = [];
  // Recognize a suffix from the actual YAML. An operator's edits to any rule take precedence.
  while (rules.length) {
    const target = parseRule(rules.at(-1)!).target;
    const match = packs.find(pack => pack.rules.length > 0 && pack.rules.length <= rules.length &&
      !selected.some(item => item.id === pack.id) &&
      pack.rules.every((rule, index) => retarget(rule, target) === rules[rules.length - pack.rules.length + index]));
    if (!match) break;
    rules.splice(rules.length - match.rules.length);
    selected.unshift({ id: match.id, target });
  }
  return { groups, rules, packs: selected, fallback };
}

function validateRule(rule: string, targets: Set<string>) {
  const { type, fields, target } = parseRule(rule);
  if (type === 'MATCH') throw new Error('请在兜底规则中设置 MATCH');
  if (!targets.has(target)) throw new Error('规则目标不存在或未启用：' + target);
  if (['IP-CIDR', 'IP-CIDR6', 'SRC-IP-CIDR'].includes(type)) {
    const [address, bits, extra] = fields[1]!.split('/');
    const version = isIP(address ?? '');
    if (!version || extra !== undefined || !/^\d+$/.test(bits ?? '') || Number(bits) > (version === 4 ? 32 : 128)) {
      throw new Error('规则中的 CIDR 地址无效');
    }
  }
}

function checkCycles(edges: Map<string, string[]>) {
  const visited = new Set<string>();
  const visiting = new Set<string>();
  function visit(name: string) {
    if (visited.has(name)) return;
    if (visiting.has(name)) throw new Error('策略组成员存在循环引用：' + name);
    visiting.add(name);
    for (const member of edges.get(name) ?? []) if (edges.has(member)) visit(member);
    visiting.delete(name);
    visited.add(name);
  }
  for (const name of edges.keys()) visit(name);
}

export function compilePolicy(draft: TemplateDraft, lines: readonly Line[], latest: Document, packs: readonly RulePack[], system: Document = {}) {
  if (!isObject(draft) || !Array.isArray(draft.groups) || !Array.isArray(draft.packs) || !Array.isArray(draft.rules)) {
    throw new Error('模板需要节点、策略组和规则');
  }
  if (draft.resetGroups !== undefined && typeof draft.resetGroups !== 'boolean') throw new Error('策略组重置参数无效');
  const base = draft.resetGroups ? system : latest;
  const meta = base[metadataKey];
  const previous = new Map([...rawGroups(base), ...(isObject(meta) && Array.isArray(meta.disabled) ? meta.disabled.filter(isObject) : [])]
    .map(group => [group.name, group]));
  const lineNames = new Map(lines.map(line => [line.id, line.name]));
  const reserved = new Set([...builtins, '*', placeholder, ...lineNames.values(), ...lineNames.keys()]);
  const targets = new Set(builtins);
  for (const group of draft.groups) {
    if (!isObject(group) || !isText(group.name) || /,/.test(group.name) || reserved.has(group.name) ||
      !isText(group.type) || typeof group.enabled !== 'boolean' || !Array.isArray(group.members) || !group.members.every(isText)) {
      throw new Error('策略组名称、工作方式或成员无效；名称必须唯一');
    }
    if (!['select', 'url-test', 'fallback', 'load-balance', 'relay'].includes(group.type) && group.type !== previous.get(group.name)?.type) {
      throw new Error('不支持的策略组工作方式');
    }
    reserved.add(group.name);
    if (group.enabled) targets.add(group.name);
  }
  const groups: Document[] = [];
  const disabled: Document[] = [];
  const edges = new Map<string, string[]>();
  for (const group of draft.groups) {
    const members = [...new Set(group.members)].map(member => {
      if (member === '*') return placeholder;
      if (lineNames.has(member)) return lineNames.get(member)!;
      if (!group.enabled || targets.has(member)) return member;
      throw new Error('策略组成员不存在或未启用：' + member);
    });
    const raw: Document = { ...previous.get(group.name), name: group.name, type: group.type, proxies: members };
    if (['url-test', 'fallback', 'load-balance'].includes(group.type)) {
      raw.url ??= 'http://cp.cloudflare.com/generate_204';
      raw.interval ??= 300;
    }
    if (group.enabled) {
      groups.push(raw);
      edges.set(group.name, members);
    } else disabled.push(raw);
  }
  checkCycles(edges);
  if (!isText(draft.fallback) || !targets.has(draft.fallback)) throw new Error('兜底规则目标不存在或未启用');
  const rules = [...draft.rules];
  if (!rules.every(isText)) throw new Error('规则不能为空');
  for (const rule of rules) validateRule(rule, targets);
  const selected = new Set<string>();
  for (const choice of draft.packs) {
    const pack = packs.find(item => item.id === choice?.id);
    if (!pack || selected.has(pack.id) || !targets.has(choice.target)) throw new Error('规则包或目标无效');
    selected.add(pack.id);
    rules.push(...pack.rules.map(rule => retarget(rule, choice.target)));
  }
  rules.push('MATCH,' + draft.fallback);
  return { 'proxy-groups': groups, rules, [metadataKey]: { disabled } };
}
