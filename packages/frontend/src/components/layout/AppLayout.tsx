import { useState } from 'react'
import MainUpgradeDialog, { useMainUpgradeStatus } from '../MainUpgradeDialog'
import { apiService } from '@/lib/api'
import { ActionLink, OperationAction } from '@/components/shared/OperationAction'
import { Link, useLocation } from 'react-router-dom'
import { Activity, ChevronLeft, Moon, Sun } from 'lucide-react'
import { toast } from 'sonner'
import { useTheme } from '../ThemeProvider'
import PrimaryNavigation from './PrimaryNavigation'
import { SubscriptionGeneration } from './SubscriptionGeneration'

export default function AppLayout({ children }: { children: React.ReactNode }) {
  const { theme, toggleTheme } = useTheme()
  const { pathname } = useLocation()
  const [upgradeOpen, setUpgradeOpen] = useState(false)
  const upgrade = useMainUpgradeStatus(upgradeOpen)
  const version = upgrade.current
  const versionButton = <OperationAction variant="ghost" size="sm" className="min-w-0 justify-start"
    aria-haspopup="dialog" aria-label={version ? `MioBridge v${version}，主控升级` : 'MioBridge 主控升级'}
    onClick={() => { setUpgradeOpen(true); void upgrade.status.refetch() }}>
    {version ? `MioBridge v${version}` : '主控版本'}
  </OperationAction>
  const nested = !['/', '/subscription', '/manage', '/help'].includes(pathname)
  return <div className="mb-app">
    <aside className="mb-sidebar hidden lg:flex">
      <Link className="mb-6 flex items-center gap-2 px-2 font-bold" to="/"><Activity className="size-5 text-primary" />MioBridge</Link>
      <PrimaryNavigation />
      <div className="mt-auto">{versionButton}</div>
      <OperationAction className="justify-start" variant="ghost" onClick={toggleTheme}>{theme === 'dark' ? <Sun /> : <Moon />}{theme === 'dark' ? '浅色模式' : '深色模式'}</OperationAction>
    </aside>
    <header className="flex flex-wrap items-center justify-between gap-2 border-b bg-card px-3 py-2 lg:ml-[212px] lg:justify-end lg:px-7">
      <div className="lg:hidden"><PrimaryNavigation /></div>
      <SubscriptionGeneration />
      <div className="flex items-center gap-1 lg:hidden">{versionButton}
        <OperationAction size="icon" variant="ghost" aria-label={theme === 'dark' ? '浅色模式' : '深色模式'} onClick={toggleTheme}>{theme === 'dark' ? <Sun /> : <Moon />}</OperationAction>
      </div>
    </header>
    {upgradeOpen && <MainUpgradeDialog upgrade={upgrade} onClose={() => setUpgradeOpen(false)} />}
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
