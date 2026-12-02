import { existsSync } from 'node:fs';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, expect, it } from 'vitest';
import YAML from 'yaml';
import { ConfigService, createRuntimePaths, MihomoAdapter, YamlService } from '../../src/index.js';

const previous = await readFile(new URL('../fixtures/template-v1.4.1.yaml', import.meta.url), 'utf8');
const current = await readFile(new URL('../../resources/template.yaml', import.meta.url), 'utf8');
const dirs: string[] = [];
afterEach(async () => {
  for (const dir of dirs.splice(0)) await rm(dir, { recursive: true, force: true });
});

const oldRule = 'GEOSITE,google,🚀 节点选择';
const newRule = 'GEOSITE,google,🔎 Google / Gemini';
it.each([
  { name: 'fresh installation', base: current, active: 'template.yaml', rule: newRule },
  { name: 'unchanged previous default', base: previous, staged: current, active: 'template.yaml.new', rule: newRule },
  { name: 'previous default without a staged update', base: previous, active: 'template.yaml', rule: oldRule },
  { name: 'locally edited base', base: previous + '# custom\n', staged: current, active: 'template.yaml', rule: oldRule },
  { name: 'edited staged file', base: previous, staged: current + '# custom\n', active: 'template.yaml', rule: oldRule },
  { name: 'explicit user override', base: previous, staged: current, user: previous, active: 'template.user.yaml', rule: oldRule },
])('reports and renders the same template for $name', async ({ base, staged, user, active, rule }) => {
  const dir = await mkdtemp(join(tmpdir(), 'miobridge-template-'));
  dirs.push(dir);
  const paths = createRuntimePaths({ env: { MIOBRIDGE_CONFIG_DIR: dir, PATH: '' } });
  await writeFile(paths.templateFile, base);
  if (staged) await writeFile(`${paths.templateFile}.new`, staged);
  if (user) await writeFile(join(dir, 'template.user.yaml'), user);

  const config = new ConfigService(new YamlService({ paths }), paths, 'test');
  expect(config.getTemplatePath()).toBe(join(dir, active));
  const adapter = new MihomoAdapter({
    paths, runtimeDir: dir,
    fs: { exists: async path => existsSync(path), readFile: path => readFile(path, 'utf8'),
      mkdir: async () => {}, writeFile: async () => {}, remove: async () => {} },
    process: { which: async () => null, run: async () => { throw new Error('unexpected kernel invocation'); } },
    logger: { debug() {}, info() {}, warn() {}, error() {} },
  });
  const template = await adapter.prepareTemplate();
  const output = YAML.parse(await template.convertToClashByContent('trojan://secret@ok.example:443#ok'));
  expect(output.rules.find((entry: string) => entry.startsWith('GEOSITE,google,'))).toBe(rule);
  expect(template.reservedNames.includes('🔎 Google / Gemini')).toBe(rule === newRule);
  expect(await readFile(paths.templateFile, 'utf8')).toBe(base);
});
