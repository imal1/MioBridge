import { apiService } from '@/lib/api'
import { ActionLink, OperationAction } from '@/components/shared/OperationAction'
import { Link, useLocation } from 'react-router-dom'
import { Activity, ChevronLeft, Moon, Sun } from 'lucide-react'
import { toast } from 'sonner'
import { useTheme } from '../ThemeProvider'
import PrimaryNavigation from './PrimaryNavigation'

export default function AppLayout({ children }: { children: React.ReactNode }) {
  const { theme, toggleTheme } = useTheme()
  const { pathname } = useLocation()
  const nested = !['/', '/subscription', '/manage', '/help'].includes(pathname)
  return <div className="mb-app">
    <aside className="mb-sidebar hidden lg:flex">
      <Link className="mb-6 flex items-center gap-2 px-2 font-bold" to="/"><Activity className="size-5 text-primary" />MioBridge</Link>
      <PrimaryNavigation />
      <OperationAction className="mt-auto justify-start" variant="ghost" onClick={toggleTheme}>{theme === 'dark' ? <Sun /> : <Moon />}{theme === 'dark' ? '浅色模式' : '深色模式'}</OperationAction>
    </aside>
    <header className="flex items-center justify-between border-b bg-card px-3 py-2 lg:hidden">
      <PrimaryNavigation />
      <OperationAction size="icon" variant="ghost" aria-label={theme === 'dark' ? '浅色模式' : '深色模式'} onClick={toggleTheme}>{theme === 'dark' ? <Sun /> : <Moon />}</OperationAction>
    </header>
    <main id="main-content" className="mb-main min-w-0">
      {nested && <ActionLink variant="link" size="sm" className="mb-2 px-0" to="/manage"><ChevronLeft />管理</ActionLink>}
      {children}
      <footer className="flex flex-wrap items-center gap-2 py-6">
        <ActionLink variant="link" size="sm" to="/help">帮助与首次使用引导</ActionLink>
        <OperationAction variant="ghost" size="sm" onClick={async () => {
          try {
            const response = await apiService.logout()
            if (!response.ok) throw new Error()
            window.location.reload()
          } catch { toast.error('退出登录失败，请重试') }
        }}>退出登录</OperationAction>
      </footer>
    </main>
  </div>
}
