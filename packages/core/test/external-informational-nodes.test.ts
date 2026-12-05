import { expect, it } from 'vitest';
import { lineCandidates } from '../src/artifacts/externalLines.js';
import { parseExternalSubscription } from '../src/artifacts/externalParser.js';

const endpoint = { type: 'socks5', server: 'node.example', port: 1080 };
const uri = (name: string) => `trojan://pass@node.example:443#${encodeURIComponent(name)}`;
const vmess = (ps: string) => `vmess://${Buffer.from(JSON.stringify({ ps, add: 'node.example', port: '443', id: 'id', insecure: '0' })).toString('base64')}`;
const messages = ['剩余流量：12.50 GB', '套餐到期: 2027-01-15 23:59:59', '距离下次重置剩余：7 天', '套餐到期：长期有效', '[ss]剩余流量：296.69 GB', '[ss]套餐到期：2026-12-31'];
const names = ['[ss]香港', '香港 | 剩余流量：12 GB', 'Traffic Left: 10 GB | London', 'Expire Date Tokyo', 'ExpiresNever', '套餐到期：香港', '100 GB', '2027-01-15'];

it('removes only complete status messages from native proxies, including Base64-wrapped YAML', () => {
  const proxies = [...messages, ...names].map(name => ({ ...endpoint, name }));
  const yaml = `proxies:\n${proxies.map(proxy => `  - ${JSON.stringify(proxy)}`).join('\n')}`;
  for (const feed of [yaml, Buffer.from(yaml).toString('base64')]) {
    expect(parseExternalSubscription(feed)).toEqual({ urls: [], clashProxies: proxies.slice(messages.length), skipReasons: [] });
  }
});

it('filters URI fragments and VMess ps in plain and Base64 lists without rejecting usable links', () => {
  const keep = [uri(names[0]!), vmess(names[2]!)];
  const links = [uri('Traffic Left: 1.5 GiB'), vmess('Expire Date: 2027/01/15'), ...keep].join('\n');
  for (const feed of [links, Buffer.from(links).toString('base64url')]) {
    expect(parseExternalSubscription(feed)).toEqual({ urls: keep, clashProxies: [], skipReasons: [] });
  }
});

it('checks the decoded fragment for each supported URL scheme, including legacy Shadowsocks', () => {
  const cipher = Buffer.from('aes-128-gcm:password').toString('base64url');
  const legacy = Buffer.from('aes-128-gcm:password@node.example:443').toString('base64');
  const urls = [`ss://${cipher}@node.example:443`, `ss://${legacy}`, 'vless://id@node.example:443',
    'trojan://pass@node.example:443', 'hysteria2://pass@node.example:443', 'hy2://pass@node.example:443', 'tuic://id:pass@node.example:443'];
  for (const url of urls) {
    const feed = [url + '#' + encodeURIComponent(messages[0]!), uri('Paris')].join('\n');
    expect(parseExternalSubscription(feed)).toEqual({ urls: [uri('Paris')], clashProxies: [], skipReasons: [] });
  }
});

it('still reports malformed native proxies beside informational placeholders and valid entries', () => {
  const good = { ...endpoint, name: 'Tokyo' };
  const feed = JSON.stringify({ proxies: [{ name: messages[0] }, { ...good, port: 0 }, good] });
  expect(parseExternalSubscription(feed)).toEqual({ urls: [], clashProxies: [good], skipReasons: [{ reason: '节点格式无效', count: 1 }] });
});

it('filters in the scalar fallback while reporting genuinely unparseable lines', () => {
  expect(parseExternalSubscription(['broken', uri(messages[0]!), uri('Tokyo')].join('\n'))).toEqual({
    urls: [uri('Tokyo')], clashProxies: [], skipReasons: [{ reason: '节点协议暂不支持', count: 1 }],
  });
});

it('treats a metadata-only feed conservatively instead of confirming that the catalog was emptied', () => {
  expect(parseExternalSubscription(uri(messages[0]!))).toEqual({
    urls: [], clashProxies: [], skipReasons: [{ reason: '订阅中没有代理节点', count: 1 }],
  });
});

it('omits old published placeholders when building catalog candidates from fallback data', () => {
  const proxy = { ...endpoint, name: 'Tokyo' };
  const candidates = lineCandidates([vmess(messages[1]!), uri('London')], [{ ...proxy, name: messages[0]! }, proxy]);
  expect(candidates.map(line => line.proxy.name)).toEqual(['London', 'Tokyo']);
});
