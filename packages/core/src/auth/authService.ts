import { createHmac, randomBytes, scrypt, timingSafeEqual } from 'node:crypto';
import { parse } from 'yaml';
import type { StateStore } from '../state/stateStore.js';

interface Administrator {
  username: string;
  salt: string;
  scrypt_hash: string;
}

export interface AuthConfig {
  admin_token: string;
  subscription_token: string;
  subscription_required: boolean;
  administrator?: Administrator;
  revoked_sessions?: Record<string, number>;
}

const token = () => randomBytes(32).toString('hex');
const hexKey = /^[a-f0-9]{64}$/;
const validPassword = (password: string) => password.length > 0 && Buffer.byteLength(password) <= 1024;

function equal(a: string, b: string): boolean {
  const left = Buffer.from(a);
  const right = Buffer.from(b);
  return left.length === right.length && timingSafeEqual(left, right);
}

function passwordHash(password: string, salt: string): Promise<string> {
  return new Promise((resolve, reject) => {
    scrypt(password, Buffer.from(salt, 'hex'), 32, { N: 32768, r: 8, p: 3, maxmem: 64 * 1024 * 1024 }, (error, key) => {
      if (error) reject(error);
      else resolve(key.toString('hex'));
    });
  });
}

function signature(config: AuthConfig, payload: string): string {
  // The salt changes on every password reset. Legacy token-only cookies retain their original signature.
  const hmac = createHmac('sha256', config.admin_token);
  if (config.administrator) hmac.update(`${config.administrator.salt}.`);
  return hmac.update(payload).digest('hex');
}

function cookieSession(cookie: string) {
  const session = cookie.split(';').map(part => part.trim()).find(part => part.startsWith('miobridge_session='));
  const fields = session?.slice('miobridge_session='.length).split('.');
  if (!fields || fields.length !== 3) return null;
  const [expires, nonce, digest] = fields;
  if (!expires || !/^\d+$/.test(expires) || !nonce || !hexKey.test(nonce) || !digest || !hexKey.test(digest)) return null;
  return { expires: Number(expires), nonce, digest };
}

export class AuthService {
  constructor(private readonly state: StateStore, private readonly now: () => number = Date.now) {}

  private async configFrom(raw: string | null, newInstall?: boolean): Promise<AuthConfig> {
    if (raw !== null) {
      const value = parse(raw) as AuthConfig;
      const admin = value?.administrator;
      if (!value || !hexKey.test(value.admin_token) || !hexKey.test(value.subscription_token) || typeof value.subscription_required !== 'boolean'
        || (admin !== undefined && (!admin || typeof admin.username !== 'string' || !admin.username || !hexKey.test(admin.salt) || !hexKey.test(admin.scrypt_hash)))) {
        throw new Error('auth.yaml 无效，请从备份恢复');
      }
      return value;
    }
    return {
      admin_token: token(), subscription_token: token(),
      subscription_required: newInstall ?? !(await this.state.get('config.yaml') || await this.state.get('nodes.yaml')),
    };
  }

  ensure(newInstall?: boolean): Promise<AuthConfig> {
    return this.update(undefined, newInstall);
  }

  private async update(change?: (config: AuthConfig) => void, newInstall?: boolean): Promise<AuthConfig> {
    const key = 'auth.yaml';
    if (this.state.kind === 'file') {
      return this.state.withLock('auth', async () => {
        const raw = await this.state.get(key);
        const config = await this.configFrom(raw, newInstall);
        change?.(config);
        if (raw === null || change) await this.state.set(key, JSON.stringify(config));
        return config;
      });
    }

    for (let attempt = 0; attempt < 10; attempt++) {
      const raw = await this.state.get(key);
      const config = await this.configFrom(raw, newInstall);
      if (raw !== null && !change) return config;
      change?.(config);
      if (!this.state.compareAndSet) throw new Error('Redis 认证状态需要原子写入支持');
      if (await this.state.compareAndSet(key, raw, JSON.stringify(config))) return config;
    }
    throw new Error('认证状态并发更新冲突，请重试');
  }

  async setCredentials(username: string, password: string, mode: 'init' | 'reset'): Promise<void> {
    username = username.trim();
    if (!username || username.length > 128) throw new Error('用户名长度应为 1 至 128 个字符');
    if (!validPassword(password)) throw new Error('密码不能为空且最多为 1024 字节');
    const salt = token();
    const hash = await passwordHash(password, salt);
    await this.update(config => {
      if (mode === 'init' && config.administrator) throw new Error('管理员已存在，请使用 miobridge auth reset-password');
      if (mode === 'reset' && config.administrator?.username !== username) throw new Error('管理员账号不存在，请检查用户名');
      config.administrator = { username, salt, scrypt_hash: hash };
      delete config.revoked_sessions;
    });
  }

  rotate(subscription = false): Promise<AuthConfig> {
    return this.update(config => {
      if (subscription) config.subscription_token = token();
      else { config.admin_token = token(); delete config.revoked_sessions; }
    });
  }

  async enableSubscriptions(): Promise<void> {
    await this.update(config => { config.subscription_required = true; });
  }

  private session(config: AuthConfig): string {
    const payload = `${this.now() + 24 * 3600_000}.${token()}`;
    return `${payload}.${signature(config, payload)}`;
  }

  async login(value: string): Promise<string | null> {
    const config = await this.ensure();
    return equal(value, config.admin_token) ? this.session(config) : null;
  }

  async loginWithPassword(username: string, password: string): Promise<string | null> {
    if (!validPassword(password) || username.length > 128) return null;
    const config = await this.ensure();
    const admin = config.administrator;
    if (!admin) return null;
    const hash = await passwordHash(password, admin.salt);
    return equal(hash, admin.scrypt_hash) && username.trim() === admin.username ? this.session(config) : null;
  }

  sessionExpiresAt(cookie: string): number | undefined {
    return cookieSession(cookie)?.expires;
  }

  async authorized(cookie = '', authorization = ''): Promise<boolean> {
    const config = await this.ensure();
    if (authorization.startsWith('Bearer ') && equal(authorization.slice(7), config.admin_token)) return true;
    const session = cookieSession(cookie);
    if (!session) return false;
    const { expires, nonce, digest } = session;
    return expires > this.now() && !config.revoked_sessions?.[nonce]
      && equal(digest, signature(config, `${expires}.${nonce}`));
  }

  async logout(cookie: string): Promise<void> {
    const session = cookieSession(cookie);
    if (!session) return;
    const { expires, nonce, digest } = session;
    await this.update(config => {
      if (!equal(digest, signature(config, `${expires}.${nonce}`)) || expires <= this.now()) return;
      const revoked = config.revoked_sessions ??= {};
      for (const [id, until] of Object.entries(revoked)) if (until <= this.now()) delete revoked[id];
      revoked[nonce] = expires;
    });
  }

  async subscriptionAuthorized(value: string): Promise<boolean> {
    const config = await this.ensure();
    return !config.subscription_required || equal(value, config.subscription_token);
  }
}
