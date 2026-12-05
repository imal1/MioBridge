import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { expect, it, vi } from 'vitest';
import { createLineProbe } from '../src/operations/lineProbe.js';

const line = (id: string, server = '8.8.8.8') => ({ id, proxy: { type: 'trojan', name: id, server, port: 443, password: id } });

it('缺少内核时记录未检测', async () => {
  const finished = vi.fn();
  expect((await createLineProbe(async () => null)([line('available')], finished)).get('available')).toBe('untested');
  expect(finished.mock.calls).toEqual([['available', 'missing-kernel']]);
});

it('通过指定线路核对测试地址的预期状态，区分错误响应、超时和未检测', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'probe-test-'));
  const executable = join(dir, 'mihomo.cjs');
  try {
    await writeFile(executable, `#!/usr/bin/env node
const { createServer } = require('node:http');
const { readFileSync } = require('node:fs');
const cfg = JSON.parse(readFileSync(process.argv[process.argv.indexOf('-f') + 1]));
const proxy = cfg.proxies[0];
const target = 'https://cp.cloudflare.com/generate_204';
let probed = false;
createServer((req, res) => {
  const url = new URL(req.url, 'http://localhost');
  if (url.pathname === '/version') return res.end('{}');
  if (url.pathname === '/proxies/' + proxy.name + '/delay' && url.searchParams.get('url') === target && url.searchParams.get('expected') === '204') {
    probed = true;
    if (proxy.password === 'timeout') res.statusCode = 504;
    return res.end('{"delay":42}');
  }
  if (probed && url.pathname === '/proxies/' + proxy.name)
    return res.end(JSON.stringify({extra:{[target]:{alive:proxy.password === 'works'}}}));
  res.statusCode = 400; res.end();
}).listen(cfg['external-controller-unix']);
`, { mode: 0o700 });
    const probe = createLineProbe(async () => executable);
    const limited = { id: 'limited', proxy: { ...line('works').proxy, type: 'hysteria2', up: '20 Mbps', down: '50 Mbps' } };
    const unsupported = { ...limited, id: 'unsupported', proxy: { ...limited.proxy, type: 'unknown' } };
    const finished = vi.fn();
    const result = await probe([limited, line('works'), line('wrong-status'), line('timeout'), line('internal', '127.0.0.1'), unsupported], finished);
    expect(Object.fromEntries(result)).toEqual({ limited: 'reachable', works: 'reachable', 'wrong-status': 'unreachable', timeout: 'unreachable', internal: 'untested', unsupported: 'untested' });
    expect(finished).toHaveBeenCalledTimes(6);
    expect(finished).toHaveBeenCalledWith('internal', 'restricted-address');
    expect(finished).toHaveBeenCalledWith('unsupported', 'unsupported-config');
  } finally { await rm(dir, { recursive: true, force: true }); }
});
