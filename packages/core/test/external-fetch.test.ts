import { once } from 'node:events';
import { createServer } from 'node:http';
import { afterEach, expect, it, vi } from 'vitest';
import { fetchExternalSubscription, requestExternalHop, SubscriptionReadError } from '../src/artifacts/externalFetch.js';

const feed = 'https://owner:secret@feed.example/sub?key=secret';
const resolve = async () => ['8.8.8.8'];
const pending = () => new Promise<never>(() => {});
const reset = Object.assign(new Error('upstream details'), { code: 'ECONNRESET' });

afterEach(() => vi.useRealTimers());

it('immediately tries a verified alternate after a transport failure and revalidates the redirect', async () => {
  const lookup = vi.fn().mockResolvedValueOnce(['8.8.8.8', '8.8.8.8', '1.1.1.1', '2606:4700:4700::1111'])
    .mockResolvedValueOnce(['9.9.9.9']);
  const request = vi.fn<typeof requestExternalHop>().mockRejectedValueOnce(reset)
    .mockResolvedValueOnce({ location: 'https://other:secret@next.example/next' }).mockResolvedValueOnce({ content: 'ok' });
  expect(await fetchExternalSubscription(feed, { resolve: lookup, request })).toBe('ok');
  expect(request.mock.calls.map(([url, address]) => [url.href, address])).toEqual([
    [feed, '8.8.8.8'], [feed, '2606:4700:4700::1111'], ['https://next.example/next', '9.9.9.9'],
  ]);
  expect(lookup.mock.calls).toEqual([['feed.example'], ['next.example']]);
});

it('gives a stalled single-address GET one more chance and aborts the loser', async () => {
  vi.useFakeTimers();
  const request = vi.fn<typeof requestExternalHop>().mockImplementationOnce(pending).mockResolvedValueOnce({ content: 'ok' });
  const fetch = fetchExternalSubscription(feed, { resolve, request });
  await vi.advanceTimersByTimeAsync(4_999);
  expect(request).toHaveBeenCalledTimes(1);
  await vi.advanceTimersByTimeAsync(1);
  await expect(fetch).resolves.toBe('ok');
  expect(request.mock.calls.map(([, ip]) => ip)).toEqual(['8.8.8.8', '8.8.8.8']);
  expect(request.mock.calls[0]![2].aborted).toBe(true);
  expect(vi.getTimerCount()).toBe(0);
});

it('allows a slow original request to succeed when its alternate fails first', async () => {
  vi.useFakeTimers();
  let finish!: (response: { content: string }) => void;
  const request = vi.fn<typeof requestExternalHop>().mockImplementationOnce(() => new Promise(done => { finish = done; }))
    .mockRejectedValueOnce(reset);
  const fetch = fetchExternalSubscription(feed, { resolve: async () => ['8.8.8.8', '1.1.1.1'], request });
  await vi.advanceTimersByTimeAsync(6_000);
  expect(request.mock.calls.map(([, ip]) => ip)).toEqual(['8.8.8.8', '1.1.1.1']);
  expect(request.mock.calls[0]![2].aborted).toBe(false);
  finish({ content: 'ok' });
  await expect(fetch).resolves.toBe('ok');
});

it('shares the default deadline across DNS, redirect and both pending requests', async () => {
  vi.useFakeTimers();
  const lookup = vi.fn().mockImplementationOnce(() => new Promise(done => setTimeout(() => done(['8.8.8.8']), 4_000)))
    .mockResolvedValueOnce(['9.9.9.9', '1.1.1.1']);
  const request = vi.fn<typeof requestExternalHop>().mockResolvedValueOnce({ location: '/next' }).mockImplementation(pending);
  const result = fetchExternalSubscription(feed, { resolve: lookup, request }).catch(error => error);
  await vi.advanceTimersByTimeAsync(6_999);
  expect(request).toHaveBeenCalledTimes(2);
  await vi.advanceTimersByTimeAsync(1);
  expect(request.mock.calls.map(([, ip]) => ip)).toEqual(['8.8.8.8', '9.9.9.9', '1.1.1.1']);
  await vi.advanceTimersByTimeAsync(2_999);
  expect(request.mock.calls.slice(1).every(([, , signal]) => !signal.aborted)).toBe(true);
  await vi.advanceTimersByTimeAsync(1);
  expect(await result).toMatchObject({ message: '等待上游响应超时' });
  expect(request.mock.calls.slice(1).every(([, , signal]) => signal.aborted)).toBe(true);
  expect(vi.getTimerCount()).toBe(0);
});

it('gives an accepted response body the remaining time without issuing a duplicate GET', async () => {
  vi.useFakeTimers();
  const request = vi.fn<typeof requestExternalHop>(async (_url, _ip, _signal, onHeaders) => {
    onHeaders?.();
    return pending();
  });
  const result = fetchExternalSubscription(feed, { resolve, request }).catch(error => error);
  await vi.advanceTimersByTimeAsync(10_000);
  expect(await result).toMatchObject({ message: '读取订阅内容超时' });
  expect(request).toHaveBeenCalledTimes(1);
  expect(request.mock.calls[0]![2].aborted).toBe(true);
});

it('closes the stalled socket when the alternate receives headers, before finishing its body', async () => {
  let requests = 0;
  let firstClosed!: () => void;
  const closed = new Promise<void>(done => { firstClosed = done; });
  const server = createServer((req, res) => {
    if (++requests === 1) req.socket.once('close', firstClosed);
    else {
      res.write(req.headers.host);
      void closed.then(() => res.end('/ok'));
    }
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  try {
    const address = server.address();
    if (!address || typeof address === 'string') throw new Error('fixture port missing');
    const host = `fixture.invalid:${address.port}`;
    const content = await fetchExternalSubscription(`http://${host}/feed`, { resolve, timeoutMs: 2_000,
      request: (url, _ip, signal, onHeaders) => requestExternalHop(url, '127.0.0.1', signal, onHeaders) });
    expect(content).toBe(`${host}/ok`);
    expect(requests).toBe(2);
  } finally { server.close(); server.closeAllConnections(); await once(server, 'close'); }
});

it('reports DNS timeouts without starting a request', async () => {
  vi.useFakeTimers();
  const request = vi.fn<typeof requestExternalHop>();
  const result = fetchExternalSubscription(feed, { resolve: pending, request }).catch(error => error);
  await vi.advanceTimersByTimeAsync(10_000);
  expect(await result).toMatchObject({ message: '上游域名解析超时' });
  expect(request).not.toHaveBeenCalled();
});

it('stops after two transport timeouts even when more public addresses are available', async () => {
  const request = vi.fn<typeof requestExternalHop>().mockRejectedValue(Object.assign(new Error(feed), { code: 'ETIMEDOUT' }));
  await expect(fetchExternalSubscription(feed, { resolve: async () => ['8.8.8.8', '1.1.1.1', '9.9.9.9'], request }))
    .rejects.toThrow(/^等待上游响应超时$/);
  expect(request.mock.calls.map(([, ip]) => ip)).toEqual(['8.8.8.8', '1.1.1.1']);
});

it('rejects an HTTPS downgrade returned by a retried GET', async () => {
  const request = vi.fn<typeof requestExternalHop>().mockRejectedValueOnce(reset).mockResolvedValueOnce({ location: 'http://next.example' });
  await expect(fetchExternalSubscription(feed, { resolve, request })).rejects.toThrow('降低');
  expect(request).toHaveBeenCalledTimes(2);
});

it.each([
  [new SubscriptionReadError('上游返回 HTTP 403'), 'HTTP 403'],
  [Object.assign(new Error(), { code: 'UND_ERR_RES_EXCEEDED_MAX_SIZE' }), '4 MiB'],
  [Object.assign(new Error(feed), { code: 'ERR_TLS_CERT_ALTNAME_INVALID' }), '等待上游响应失败'],
] as const)('treats a definitive upstream or validation error as final', async (error, message) => {
  const request = vi.fn<typeof requestExternalHop>().mockRejectedValue(error);
  await expect(fetchExternalSubscription(feed, { resolve, request })).rejects.toThrow(message);
  expect(request).toHaveBeenCalledTimes(1);
});
