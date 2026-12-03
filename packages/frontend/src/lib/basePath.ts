export function normalizeBasePath(raw: string | null | undefined): string {
  if (!raw) return '';
  const trimmed = raw.trim();
  if (!trimmed || trimmed === '/' || trimmed.startsWith('//') || trimmed.includes('..')) return '';
  const normalized = trimmed.replace(/\/+$/, '');
  if (!normalized || normalized.includes('//') || !/^\/[A-Za-z0-9/_-]+$/.test(normalized)) return '';
  return normalized;
}

export function getBasePath(): string {
  if (typeof document === 'undefined') return '';
  const raw = document.querySelector('meta[name="miobridge-base"]')?.getAttribute('content');
  return normalizeBasePath(raw);
}

export function withBasePath(path: string): string {
  const base = getBasePath();
  const normalized = path.startsWith('/') ? path : `/${path}`;
  if (!base) return normalized;
  if (normalized === base || normalized.startsWith(`${base}/`)) return normalized;
  return `${base}${normalized}`;
}
