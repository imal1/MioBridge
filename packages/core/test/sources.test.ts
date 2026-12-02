import { describe, expect, it } from 'vitest';
import { dedupeProxySources, mergeSubscriptionSources, sourceIdentity, type CollectedProxySource } from '../src/artifacts/sources.js';
import type { ClashProxy } from '../src/kernels/mihomoAdapter.js';

function native(clashProxy: ClashProxy, feed = 'feed'): CollectedProxySource {
  return { url: '', clashProxy, nodeId: `external:${feed}`, externalSourceId: feed, kernel: 'external', location: '' };
}
const uri: CollectedProxySource = { url: 'trojan://pass@edge.example:443#Link', nodeId: 'managed', kernel: 'sing-box', location: '' };
const trojan = { name: 'Native', type: 'trojan', server: 'edge.example', port: 443, password: 'pass' };
const hop = { name: 'Exit', type: 'socks5', server: 'exit.example', port: 1080, 'dialer-proxy': 'Hop' };
const entry = { name: 'Hop', type: 'http', server: 'hop.example', port: 8080 };

function merge(candidates: CollectedProxySource[], reservedNames?: string[]) {
  const warnings: string[] = [];
  const { sources, blockingErrors } = mergeSubscriptionSources(candidates, warnings, reservedNames);
  expect({ warnings, blockingErrors }).toEqual({ warnings: [], blockingErrors: [] });
  return sources;
}

describe('native Clash sources', () => {
  it('preserves legacy URL identities and compares nested maps independently of field order', () => {
    const options = { path: '/test', headers: { Z: 'z', A: 'a' } };
    const first = native({ ...trojan, 'ws-opts': options, alpn: ['h2', 'http/1.1'] });
    const reordered = native({ alpn: ['h2', 'http/1.1'], 'ws-opts': { headers: { A: 'a', Z: 'z' }, path: '/test' }, ...trojan });
    const changed = native({ ...first.clashProxy!, alpn: ['http/1.1', 'h2'] });
    expect(sourceIdentity(uri)).toBe(uri.url);
    expect(sourceIdentity(first)).toBe(sourceIdentity(reordered));
    expect(sourceIdentity(changed)).not.toBe(sourceIdentity(first));
    expect(dedupeProxySources([first, reordered, changed])).toEqual([first, changed]);
    expect(merge([first, reordered, changed]).map(item => item.clashProxy)).toEqual([first.clashProxy, { ...changed.clashProxy, name: 'Native 2' }]);
  });

  it.each([true, false])('retains the native object and its owner for an equivalent URI (URI first: %s)', uriFirst => {
    const first = native(trojan);
    const extra = native({ ...trojan, udp: true });
    const explicit = native({ ...trojan, network: 'tcp' });
    const inputs = uriFirst ? [uri, first] : [first, uri];
    expect(merge([...inputs, extra, explicit])).toEqual([first, native({ ...extra.clashProxy!, name: 'Native 2' }), native({ ...explicit.clashProxy!, name: 'Native 3' })]);
  });

  it('resolves forward references locally across collisions, aliases and reserved names', () => {
    const bTarget = { ...entry, server: 'other.example', password: 'Hop' };
    const alias = { ...bTarget, name: 'Alias' };
    const viaAlias = { ...hop, 'dialer-proxy': 'Alias' };
    const inputs = [native(hop, 'a'), native(hop, 'b'), native(viaAlias, 'c'), native(entry, 'a'), native(bTarget, 'b'), native(alias, 'c')];
    const originals = structuredClone(inputs);
    expect(merge(inputs, ['Hop', 'Hop 2']).map(item => item.clashProxy)).toEqual([
      { ...hop, 'dialer-proxy': 'Hop 3' }, { ...hop, name: 'Exit 2', 'dialer-proxy': 'Hop 4' },
      { ...entry, name: 'Hop 3' }, { ...bTarget, name: 'Hop 4' },
    ]);
    expect(inputs).toEqual(originals);
  });

  it('binds a chain through equivalent URI and native aliases in the same feed', () => {
    const base = native({ ...trojan, name: 'Link' });
    const same = { ...base, url: uri.url };
    delete same.clashProxy;
    const middle = native({ ...hop, 'dialer-proxy': 'Link' });
    const last = native({ ...entry, underlying_proxy: 'Exit' });
    expect(merge([last, middle, same, base], ['Link', 'Exit']).map(item => item.clashProxy)).toEqual([
      { ...entry, underlying_proxy: 'Exit 2' }, { ...hop, name: 'Exit 2', 'dialer-proxy': 'Link 2' }, { ...trojan, name: 'Link 2' },
    ]);
  });

  it('keeps built-in references and avoids assigning their names to external proxies', () => {
    const builtin = { ...hop, name: 'GLOBAL', 'dialer-proxy': 'DIRECT' };
    expect(merge([native(builtin), native({ ...entry, name: 'DIRECT' }, 'other')]).map(item => item.clashProxy)).toEqual([
      { ...builtin, name: 'GLOBAL 2' }, { ...entry, name: 'DIRECT 2' },
    ]);
  });

  it.each([
    [native(hop), native(entry, 'other')],
    [native(hop), native(entry), native({ ...entry, port: 8081 })],
    [native(hop), native({ ...entry, 'dialer-proxy': 'Exit' })],
  ])('blocks missing, ambiguous or circular references', (...inputs) => {
    expect(mergeSubscriptionSources(inputs, []).blockingErrors.length).toBeGreaterThan(0);
  });
});
