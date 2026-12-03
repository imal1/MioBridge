import { readFile } from 'node:fs/promises';
import { describe, expect, it } from 'vitest';
import YAML from 'yaml';
import { buildRulePacks, compilePolicy, decodePolicy } from '../src/config/templatePolicy.js';

const defaults = YAML.parse(await readFile(new URL('../resources/template.yaml', import.meta.url), 'utf8'));
const packs = buildRulePacks(defaults);
const lines = [{ id: 'line-a', name: '东京' }];

describe('模板策略编辑', () => {
  it('识别系统规则包，打开后直接保存完全保留默认规则顺序', () => {
    const policy = decodePolicy(defaults, lines, packs);
    expect(policy.rules).toEqual([]);
    expect(policy.packs.length).toBeGreaterThan(2);
    const compiled = compilePolicy({ ...policy, overrides: {} }, lines, defaults, packs);
    expect(compiled.rules).toEqual(defaults.rules);
    expect(compiled['proxy-groups']).toEqual(defaults['proxy-groups']);
  });

  it('重置预置组时覆盖后台修改过的隐藏参数', () => {
    const draft = { ...decodePolicy(defaults, lines, packs), overrides: {}, resetGroups: true };
    const custom = structuredClone(defaults);
    custom['proxy-groups'].find((group: { type: string }) => group.type === 'url-test').interval = 1234;
    expect(compilePolicy(draft, lines, custom, packs, defaults)['proxy-groups']).toEqual(defaults['proxy-groups']);
  });

  it('单条例外优先于改向的规则包，兜底最后，后台修改的规则下次读取生效', () => {
    const draft = { ...decodePolicy(defaults, lines, packs), rules: ['DOMAIN,example.org,REJECT'],
      packs: [{ id: packs[0]!.id, target: 'DIRECT' }], overrides: {} };
    const compiled = compilePolicy(draft, lines, defaults, packs);
    expect(compiled.rules[0]).toBe('DOMAIN,example.org,REJECT');
    expect(compiled.rules.at(-1)).toBe('MATCH,' + draft.fallback);
    expect(decodePolicy(compiled, lines, packs).packs).toEqual(draft.packs);
    expect(decodePolicy({ ...compiled, rules: ['DOMAIN,new.example,REJECT', 'MATCH,DIRECT'] }, lines, packs).rules)
      .toEqual(['DOMAIN,new.example,REJECT']);
  });

  it('保留空组、禁用组和已有高级字段，拒绝组环路与无效目标', () => {
    const doc = { 'proxy-groups': [{ name: '主组', type: 'select', proxies: ['东京'], icon: 'star' }], rules: ['MATCH,主组'] };
    const draft = { ...decodePolicy(doc, lines, packs), overrides: {} };
    expect(draft.groups[0]?.members).toEqual(['line-a']);
    draft.groups[0]!.members = [];
    draft.groups.push({ name: '备用', type: 'select', enabled: false, members: [] });
    const saved = compilePolicy(draft, lines, doc, packs);
    expect(saved['proxy-groups']).toEqual([{ name: '主组', type: 'select', proxies: [], icon: 'star' }]);
    expect(decodePolicy(saved, lines, packs).groups).toEqual(draft.groups);
    draft.groups[0]!.members = ['主组'];
    expect(() => compilePolicy(draft, lines, doc, packs)).toThrow(/循环/);
    draft.groups[0]!.members = [];
    expect(() => compilePolicy({ ...draft, fallback: '备用' }, lines, doc, packs)).toThrow(/目标/);
  });
});
