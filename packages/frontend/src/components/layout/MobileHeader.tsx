import { useLocation } from 'react-router-dom'
import { Activity, Menu } from 'lucide-react'
import ThemeToggle from '@/components/ThemeToggle'
import { useAppContext } from '@/context/AppContext'
import { PAGE_TITLES } from './navigation'

export default function MobileHeader() {
  const { setMobileDrawerOpen } = useAppContext()
  const location = useLocation()
  const title = PAGE_TITLES[location.pathname] ?? 'MioBridge'

  return (
    <header
      className="sticky top-0 z-30 flex items-center justify-between px-4"
      style={{
        height: '56px',
        background: 'var(--surface)',
        boxShadow: 'var(--shadow-elevated)',
        backdropFilter: 'blur(18px)',
      }}
    >
      <button
        onClick={() => setMobileDrawerOpen(true)}
        className="p-2 -ml-1 rounded-lg transition-[transform,background-color] duration-700 ease-[var(--motion)]"
        style={{ color: 'var(--foreground)', background: 'transparent', border: 'none', cursor: 'pointer' }}
        aria-label="打开菜单"
      >
        <Menu className="w-5 h-5" />
      </button>

      <div className="flex items-center gap-1.5">
        <Activity className="w-4 h-4" style={{ color: 'var(--primary)' }} />
        <span
          className="font-semibold text-sm"
          style={{ fontFamily: 'var(--font-display)', color: 'var(--foreground)' }}
        >
          {title}
        </span>
      </div>

      <ThemeToggle />
    </header>
  )
}
