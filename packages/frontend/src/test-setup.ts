// Global test setup. This file runs before each test suite.

import { beforeAll } from 'vitest';

beforeAll(() => {
  // Ensure test environment has required env vars
  process.env.NODE_ENV = 'test';
  if (typeof ResizeObserver === 'undefined') {
    globalThis.ResizeObserver = class { observe() {} unobserve() {} disconnect() {} };
  }
});
