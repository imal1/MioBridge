import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import path from 'node:path';

export default defineConfig({
  plugins: [react()],
  experimental: {
    renderBuiltUrl(_filename, { hostType }) {
      if (hostType === 'js') return { relative: true };
    },
  },
  resolve: {
    alias: {
      '@': path.resolve(__dirname, 'src'),
    },
  },
  build: {
    outDir: 'dist',
    sourcemap: true,
    rollupOptions: {
      output: {
        manualChunks: (id: string) => {
          if (id.includes('node_modules/react-dom') || id.includes('node_modules/react/')) return 'vendor';
          if (id.includes('node_modules/@radix-ui/react-dialog') ||
              id.includes('node_modules/@radix-ui/react-tabs') ||
              id.includes('node_modules/@radix-ui/react-tooltip') ||
              id.includes('node_modules/@radix-ui/react-select')) return 'ui';
        },
      },
    },
  },
  server: {
    port: 5173,
    strictPort: true,
    proxy: {
      // 用 /api/ 前缀而非 /api，避免把 SPA 路由 /api-docs 也代理到后端（会 502）。
      '^/api/': {
        target: 'http://127.0.0.1:3000',
        changeOrigin: true,
      },
      '/health': {
        target: 'http://127.0.0.1:3000',
        changeOrigin: true,
      },
      '/clash.yaml': {
        target: 'http://127.0.0.1:3000',
        changeOrigin: true,
      },
      // 旧订阅地址直接返回 404，避免 Vite 回退到 Dashboard 首页。
      '^/(raw|subscription)\\.txt(?:\\?|$)': { bypass: () => false },
    },
  },
});
