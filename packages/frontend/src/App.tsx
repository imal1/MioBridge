import ThemeToggle from './components/ThemeToggle';
import { AuthGate } from './components/AuthGate';
import React, { Suspense, lazy } from 'react';
import { Navigate, Routes, Route, useLocation } from 'react-router-dom';
import { AnimatePresence, motion } from 'motion/react';
import { Toaster } from 'sonner';
import { QueryClientProvider } from '@tanstack/react-query';
import { ThemeProvider } from './components/ThemeProvider';
import { queryClient } from './lib/queryClient';
import { AppProvider, useAppContext } from './context/AppContext';
import AppLayout from './components/layout/AppLayout';

const WelcomeGuide = lazy(() => import('./components/WelcomeGuide'));
const ConvertModal = lazy(() => import('./components/ConvertModal'));
const SubscriptionHome = lazy(() => import('./pages/subscription-home'));
const ManagePage = lazy(() => import('./pages/manage'));
const ExternalSources = lazy(() => import('./components/ExternalSources'));
const TemplateEditorPage = lazy(() => import('./pages/template-editor'));
const PolicyPage = lazy(() => import('./pages/policy'));
const Dashboard = lazy(() => import('./components/Dashboard'));
const ConfigPage = lazy(() => import('./pages/config'));
const NodesPage = lazy(() => import('./pages/nodes'));
const LogsPage = lazy(() => import('./pages/logs'));
const SubscriptionPage = lazy(() => import('./pages/subscription'));
const ApiDocsPage = lazy(() => import('./pages/api-docs'));

const pageTransition = {
  initial: { opacity: 0, y: 28 },
  animate: { opacity: 1, y: 0 },
  exit: { opacity: 0, y: -12 },
  transition: { duration: 0.62, ease: [0.32, 0.72, 0, 1] },
} as const;

function PageLoader() {
  return (
    <main className="mx-auto max-w-7xl space-y-6 px-4 py-6 sm:px-6 lg:px-8">
      <div className="grid gap-4 md:grid-cols-2 xl:grid-cols-4">
        {Array.from({ length: 4 }).map((_, i) => (
          <div key={i} className="h-32 animate-pulse rounded-lg bg-muted" />
        ))}
      </div>
    </main>
  );
}

function GlobalModals() {
  const { convertModalOpen, closeConvertModal } = useAppContext();
  return (
    <Suspense fallback={null}>
      <ConvertModal isOpen={convertModalOpen} onClose={closeConvertModal} />
    </Suspense>
  );
}

function AnimatedRoutes() {
  const location = useLocation();

  return (
    <AppLayout>
      <AnimatePresence mode="wait" initial={false}>
        <motion.div key={location.pathname} {...pageTransition}>
          <Suspense fallback={<PageLoader />}>
            <Routes location={location}>
              <Route path="/help" element={<WelcomeGuide reopen />} />
              <Route path="/" element={<SubscriptionHome />} />
              <Route path="/manage" element={<ManagePage />} />
              <Route path="/sources" element={<ExternalSources />} />
              <Route path="/manage/jobs" element={<SubscriptionPage />} />
              <Route path="/manage/template" element={<TemplateEditorPage />} />
              <Route path="/manage/policy" element={<PolicyPage />} />
              <Route path="/manage/status" element={<Dashboard />} />
              <Route path="/config" element={<ConfigPage />} />
              <Route path="/nodes" element={<NodesPage />} />
              <Route path="/nodes/:nodeId" element={<NodesPage />} />
              <Route path="/logs" element={<LogsPage />} />
              <Route path="/subscription" element={<SubscriptionHome />} />
              <Route path="/api-docs" element={<ApiDocsPage />} />
              {(['deploy', 'agents', 'runtimes'] as const).map((path) => {
                const params = new URLSearchParams(location.search);
                params.set('tab', { deploy: 'deploy', agents: 'agent', runtimes: 'runtime' }[path]);
                return <Route key={path} path={`/${path}`} element={<Navigate replace to={`/nodes?${params}`} />} />;
              })}
              <Route path="/outputs" element={<Navigate replace to="/" />} />
              <Route path="/subscription-status" element={<Navigate replace to="/subscription" />} />
              <Route path="/actions" element={<Navigate replace to="/manage/jobs" />} />
              <Route path="*" element={<Navigate replace to="/" />} />
            </Routes>
          </Suspense>
        </motion.div>
      </AnimatePresence>
      <GlobalModals />
    </AppLayout>
  );
}

export function App() {
  return (
    <ThemeProvider>
      <QueryClientProvider client={queryClient}>
        {import.meta.env.MODE === 'static-preview' ? (
          <main className="mx-auto max-w-7xl p-4">
            <div className="flex justify-end"><ThemeToggle /></div>
            <Suspense fallback={<PageLoader />}><Dashboard staticPreview /></Suspense>
          </main>
        ) : <AuthGate><AppProvider>
          <AnimatedRoutes />
          <Toaster richColors position="top-center" />
        </AppProvider></AuthGate>}
      </QueryClientProvider>
    </ThemeProvider>
  );
}
