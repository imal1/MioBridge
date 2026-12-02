import { Link, useLocation } from 'react-router-dom'
import { Rss, Settings2 } from 'lucide-react'
import { Button } from '@/components/ui/button'

const entries = [
  { to: '/', label: '订阅', icon: Rss },
  { to: '/manage', label: '管理', icon: Settings2 },
]

export default function PrimaryNavigation() {
  const { pathname } = useLocation()
  const section = pathname === '/' || pathname === '/subscription' ? '/' : '/manage'
  return <nav aria-label="一级导航" className="flex gap-1 lg:flex-col">
    {entries.map(({ to, label, icon: Icon }) => <Button key={to} asChild size="sm" variant={section === to ? 'secondary' : 'ghost'} className="justify-start">
      <Link aria-current={section === to ? 'page' : undefined} to={to}><Icon aria-hidden="true" />{label}</Link>
    </Button>)}
  </nav>
}
