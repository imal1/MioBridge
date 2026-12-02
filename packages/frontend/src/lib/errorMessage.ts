export function errorMessage(error: unknown, fallback = '操作失败'): string {
  if (typeof error === 'string' && error.trim()) return error;
  if (error instanceof Error) return error.message || fallback;
  if (error && typeof error === 'object' && 'message' in error && typeof error.message === 'string') return error.message || fallback;
  return fallback;
}

export function subscriptionErrorMessage(error: unknown, fallback: string): string {
  return errorMessage(error, fallback).replace(/https?:\/\/[^\s]+/gi, '（上游地址已隐藏）');
}
