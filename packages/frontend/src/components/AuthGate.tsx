import { useCallback, useEffect, useRef, useState, type FormEvent, type ReactNode } from 'react';
import { Activity } from 'lucide-react';
import { Button } from './ui/button';
import { Card, CardContent, CardHeader } from './ui/card';
import { Input } from './ui/input';
import { Label } from './ui/label';

const unavailable = '无法连接控制台，请检查网络或稍后重试。';

export function AuthGate({ children }: { children: ReactNode }) {
  const [state, setState] = useState<'loading' | 'login' | 'ready' | 'error'>('loading');
  const [message, setMessage] = useState('');
  const [submitting, setSubmitting] = useState(false);
  const [protectedSubscription, setProtectedSubscription] = useState(true);
  const [expiresAt, setExpiresAt] = useState<number>();
  const sessionRequest = useRef(0);

  const expire = useCallback(() => {
    sessionRequest.current++;
    setMessage('会话已过期，请重新登录。');
    setState('login');
    setExpiresAt(undefined);
  }, []);

  const check = useCallback(async () => {
    const request = ++sessionRequest.current;
    try {
      const response = await fetch('/api/auth/session', { credentials: 'same-origin', cache: 'no-store' });
      if (request !== sessionRequest.current) return;
      if (response.status === 401) {
        setMessage('');
        setState('login');
        return;
      }
      if (!response.ok) throw new Error();
      const data = await response.json();
      if (request !== sessionRequest.current) return;
      setProtectedSubscription(data.subscriptionRequired !== false);
      setExpiresAt(data.expiresAt);
      setMessage('');
      setState('ready');
    } catch {
      if (request === sessionRequest.current) { setMessage(unavailable); setState('error'); }
    }
  }, []);

  useEffect(() => {
    void check();
    window.addEventListener('miobridge:unauthorized', expire);
    return () => { sessionRequest.current++; window.removeEventListener('miobridge:unauthorized', expire); };
  }, [check, expire]);

  useEffect(() => {
    if (expiresAt === undefined) return;
    const timer = window.setTimeout(expire, Math.max(0, expiresAt - Date.now()));
    return () => window.clearTimeout(timer);
  }, [expire, expiresAt]);

  async function login(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (submitting) return;
    const form = new FormData(event.currentTarget);
    setMessage('');
    setSubmitting(true);
    try {
      const response = await fetch('/api/auth/login', {
        method: 'POST', credentials: 'same-origin', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ username: form.get('username'), password: form.get('password') }),
      });
      if (response.status === 401) setMessage('账号或密码错误，请重试。');
      else if (response.status === 429) setMessage('尝试次数过多，请在一分钟后重试。');
      else if (!response.ok) setMessage(unavailable);
      else await check();
    } catch { setMessage(unavailable); }
    finally { setSubmitting(false); }
  }

  if (state !== 'ready') return (
    <main className="grid min-h-svh place-items-center bg-background px-5 py-8 text-foreground">
      <Card className="w-full max-w-sm">
        <CardHeader className="gap-4 px-7 pt-8">
          <Activity aria-hidden="true" className="size-9 text-primary" />
          <h1 className="text-2xl font-semibold tracking-tight">登录 MioBridge</h1>
        </CardHeader>
        <CardContent className="px-7 pb-8">
          {state === 'loading' && <p role="status">正在连接控制台…</p>}
          {state === 'error' && <><p role="alert">{message}</p><Button className="mt-4" onClick={() => { setState('loading'); void check(); }}>重试</Button></>}
          {state === 'login' && <form onSubmit={login} aria-busy={submitting} className="space-y-5">
            <div className="space-y-2"><Label htmlFor="login-username">账号</Label><Input id="login-username" name="username" autoComplete="username" autoCapitalize="none" spellCheck={false} required /></div>
            <div className="space-y-2"><Label htmlFor="login-password">密码</Label><Input id="login-password" name="password" type="password" autoComplete="current-password" required /></div>
            {message && <p role="alert" className="text-sm text-destructive">{message}</p>}
            <Button className="w-full" type="submit" disabled={submitting}>{submitting ? '正在登录…' : '登录'}</Button>
          </form>}
        </CardContent>
      </Card>
    </main>
  );
  return <>{!protectedSubscription && <aside role="status" className="border p-3 lg:ml-[212px]" style={{ background: 'var(--warning-bg)' }}>订阅未加令牌。开启后请为客户端复制新地址。<Button variant="link" onClick={async () => {
    if (!window.confirm('开启后旧订阅地址将失效。确认开启并更新客户端地址？')) return;
    const response = await fetch('/api/auth/subscription', { method: 'POST' });
    if (response.status === 401) expire();
    else if (response.ok) { await check(); window.location.assign('/subscription'); }
  }}>开启订阅令牌</Button></aside>}{children}</>;
}
