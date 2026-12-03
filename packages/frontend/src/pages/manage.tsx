import { ActionLink } from '@/components/shared/OperationAction'
import { Link } from 'react-router-dom'
import { ChevronRight, Clock, FileCode, History, ListTree, Network, Server, Settings, Terminal } from 'lucide-react'
import { AgentVersions } from '@/components/AgentVersions'

const destinations = [
  { to: '/nodes', name: '服务器', icon: Server, detail: '查看在线状态、诊断与部署' },
  { to: '/sources', name: '外部订阅源', icon: Network, detail: '添加与维护上游订阅' },
  { to: '/manage/template', name: '订阅模板', icon: ListTree, detail: '选择线路、策略组与分流规则' },
  { to: '/config', name: '设置', icon: Settings, detail: '公网地址与控制台配置' },
]
const advanced = [
  { to: '/logs', name: '日志', icon: Terminal },
  { to: '/api-docs', name: 'API', icon: FileCode },
  { to: '/manage/jobs', name: '任务历史', icon: History },
  { to: '/manage/policy', name: '定时策略', icon: Clock },
  { to: '/manage/status', name: '运行指标与文件检查', icon: ListTree },
]

export default function ManagePage() {
  return <div className="max-w-4xl space-y-6">
    <h1 className="text-2xl font-bold">管理</h1>
    <div className="grid gap-3 sm:grid-cols-2">{destinations.map(({ to, name, icon: Icon, detail }) =>
      <Link key={to} to={to} className="mb-card flex flex-col items-start gap-2 p-5 hover:bg-secondary focus-visible:ring-2 focus-visible:ring-ring">
        <Icon aria-hidden="true" className="size-5 text-primary" /><span className="font-semibold">{name}</span><span className="text-sm text-muted-foreground">{detail}</span>
      </Link>)}
    </div>
    <AgentVersions />
    <details className="mb-card p-4"><summary className="cursor-pointer font-semibold">高级</summary>
      <div className="mt-3 flex flex-col items-start gap-1">{advanced.map(({ to, name, icon: Icon }) =>
        <ActionLink variant="ghost" key={to} to={to}><Icon aria-hidden="true" />{name}<ChevronRight aria-hidden="true" /></ActionLink>)}
      </div>
    </details>
  </div>
}
