import { Link, useLocation } from 'react-router-dom'
import { Activity, ChevronLeft, Moon, Sun } from 'lucide-react'
import { toast } from 'sonner'
import { useTheme } from '../ThemeProvider'
import { Button } from '../ui/button'
import PrimaryNavigation from './PrimaryNavigation'

export default function AppLayout({ children }: { children: React.ReactNode }) {
  const { theme, toggleTheme } = useTheme()
  const { pathname } = useLocation()
  const nested = !['/', '/subscription', '/manage', '/help'].includes(pathname)
  return <div className="mb-app">
    <aside className="mb-sidebar hidden lg:flex">
      <Link className="mb-6 flex items-center gap-2 px-2 font-bold" to="/"><Activity className="size-5 text-primary" />MioBridge</Link>
      <PrimaryNavigation />
      <Button className="mt-auto justify-start" variant="ghost" onClick={toggleTheme}>{theme === 'dark' ? <Sun /> : <Moon />}{theme === 'dark' ? '浅色模式' : '深色模式'}</Button>
    </aside>
    <header className="flex items-center justify-between border-b bg-card px-3 py-2 lg:hidden">
      <PrimaryNavigation />
      <Button size="icon" variant="ghost" aria-label={theme === 'dark' ? '浅色模式' : '深色模式'} onClick={toggleTheme}>{theme === 'dark' ? <Sun /> : <Moon />}</Button>
    </header>
    <main id="main-content" className="mb-main min-w-0">
      {nested && <Button asChild variant="link" size="sm" className="mb-2 px-0"><Link to="/manage"><ChevronLeft />管理</Link></Button>}
      {children}
      <footer className="flex flex-wrap items-center gap-2 py-6">
        <Button asChild variant="link" size="sm"><Link to="/help">帮助与首次使用引导</Link></Button>
        <Button variant="ghost" size="sm" onClick={async () => {
          try {
            const response = await fetch('/api/auth/logout', { method: 'POST' })
            if (!response.ok) throw new Error()
            window.location.reload()
          } catch { toast.error('退出登录失败，请重试') }
        }}>退出登录</Button>
      </footer>
    </main>
  </div>
}
