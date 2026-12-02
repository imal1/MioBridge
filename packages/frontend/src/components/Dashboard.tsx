import { Terminal, TerminalContent } from '@/components/ai-elements/terminal'
import { Alert } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { StatusPill } from '@/components/shared/Compact'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import WelcomeGuide from './WelcomeGuide'
import { ArrowLeftRight, CircleAlert, CircleCheck, Plus, RefreshCw } from 'lucide-react'
import { useCallback, useState } from 'react'
import { Link } from 'react-router-dom'
import { toast } from 'sonner'
import type { ApiStatus } from '@/lib/api'
import type { ArtifactState, ClusterStatus } from '@/lib/types'
import { apiService } from '@/lib/api'
import { copyText } from '@/lib/clipboard'
import { useSubscriptionAddress } from '@/lib/subscriptionAddress'
import {
  useArtifacts, useClusterStatus, useComponentDeployments, useMetrics, useStatus, useValidateArtifacts,
} from '@/lib/queries'
import { useBackendReachable, useConvertModal } from '@/context/AppContext'
import PageHeader from '@/components/shared/PageHeader'
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog'

interface DashboardProps {
  initialCluster?: ClusterStatus | null
  initialStatus?: ApiStatus | null
  initialError?: string | null
}

const FILES = [
  { name: 'raw.txt', label: '原始链接', key: 'rawExists' },
  { name: 'subscription.txt', label: 'Base64 订阅', key: 'subscriptionExists' },
  { name: 'clash.yaml', label: 'Clash 配置', key: 'clashExists' },
] as const

const ARTIFACT_LABEL: Record<string, string> = {
  'raw.txt': '原始链接',
  'subscription.txt': 'Base64 订阅',
  'clash.yaml': 'Clash 配置',
}

function freshnessLabel(value: ArtifactState['freshness']) {
  return value === 'fresh' ? '新鲜' : value === 'expiring' ? '即将过期' : value === 'stale' ? '已过期' : '无效'
}

function freshnessTone(item: ArtifactState): 'success' | 'warning' | 'danger' {
  if (!item.valid) return 'danger'
  if (item.freshness === 'fresh') return 'success'
  return 'warning'
}

function formatDate(value?: string) {
  if (!value) return '尚未生成'
  return new Intl.DateTimeFormat('zh-CN', { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit' }).format(new Date(value))
}

function formatBytes(value?: number) {
  if (!value) return '-'
  return new Intl.NumberFormat('zh-CN', { maximumFractionDigits: 1 }).format(value / 1024) + ' KB'
}

const toneColor = { success: 'var(--success)', warning: 'var(--warning)', danger: 'var(--danger)', info: 'var(--foreground)' } as const

function StatCell({ label, value, sub, color }: { label: string; value: string | number; sub: string; color: string }) {
  return (
    <div className="mb-card" style={{ padding: '14px 16px' }}>
      <p style={{ margin: 0, fontSize: 11, fontWeight: 700, letterSpacing: '.05em', color: 'var(--muted-foreground)' }}>{label}</p>
      <p className="signal-mono" style={{ margin: '6px 0 0', fontSize: 22, fontWeight: 600, color }}>{value}</p>
      <p style={{ margin: '3px 0 0', fontSize: 11.5, color: 'var(--muted-foreground)' }}>{sub}</p>
    </div>
  )
}

const RANGES = ['24h', '7d', '30d'] as const

export default function Dashboard({ initialCluster = null, initialStatus = null, initialError = null }: DashboardProps) {
  const backendReachable = useBackendReachable()
  const { open: openConvertModal } = useConvertModal()
  const [metricRange, setMetricRange] = useState<(typeof RANGES)[number]>('24h')

  const live = initialStatus === null && initialCluster === null
  const statusQuery = useStatus({ enabled: live, ...(initialStatus ? { initialData: initialStatus } : {}) })
  const clusterQuery = useClusterStatus({ enabled: live, ...(initialCluster ? { initialData: initialCluster } : {}) })
  const metricsQuery = useMetrics(metricRange, { enabled: live })
  const artifactsQuery = useArtifacts({ enabled: live })
  const deploymentsQuery = useComponentDeployments(undefined, { enabled: live })
  const validateArtifacts = useValidateArtifacts()

  const status = statusQuery.data ?? null
  const cluster = (clusterQuery.data ?? null) as ClusterStatus | null
  const metrics = metricsQuery.data ?? null
  const artifacts = artifactsQuery.data ?? []
  const { session, address } = useSubscriptionAddress(artifacts.some(item => item.exists))
  const tasks = Object.values(deploymentsQuery.data ?? {})
  const activeTasks = tasks.filter(t => t.status === 'running' || t.status === 'pending')
  const error = initialError ?? (statusQuery.error ?? clusterQuery.error ?? metricsQuery.error)?.message ?? null

  const [preview, setPreview] = useState<{ name: string; content: string; truncated: boolean } | null>(null)
  const [checking, setChecking] = useState(false)

  // Readiness (preserved from prior overview logic).
  const missingFiles = status ? FILES.filter(f => !status[f.key]) : FILES
  const managedNodes = cluster?.nodes || []
  const undeployedNodes = managedNodes.filter(n => !n.agent?.deployed)
  const configuredKernels = managedNodes.flatMap(n => n.configuredKernels.map(c => ({ node: n, config: c })))
  const healthyKernels = configuredKernels.filter(({ node, config }) => {
    const runtime = node.kernels.find(k => k.type === config.type)
    return node.online && runtime?.monitored && runtime.accessible
  })
  const agentReady = managedNodes.length > 0 && undeployedNodes.length === 0
  const readiness = [
    { label: '服务器 Agent', ok: agentReady, desc: managedNodes.length === 0 ? '尚未添加服务器' : undeployedNodes.length ? `${undeployedNodes.length} 台服务器待部署` : '所有服务器 Agent 已部署' },
    { label: '协议内核', ok: configuredKernels.length > 0 && healthyKernels.length === configuredKernels.length, desc: configuredKernels.length === 0 ? '等待服务器上报' : `${healthyKernels.length}/${configuredKernels.length} 可用` },
    { label: 'mihomo 转换', ok: Boolean(status?.mihomoAvailable), desc: status?.mihomoAvailable ? status.mihomoVersion || '版本未知' : '服务器未安装；运行 miobridge setup --yes' },
    { label: '文件写入', ok: missingFiles.length === 0, desc: missingFiles.length ? `缺少 ${missingFiles.map(f => f.name).join('、')}` : '三个输出订阅文件均可用' },
  ]

  const offline = cluster ? cluster.totalNodes - cluster.onlineNodes : 0
  const statCells = [
    { label: '代理节点', value: status?.nodesCount ?? cluster?.totalProxies ?? 0, sub: missingFiles.length === 0 ? 'raw.txt / clash.yaml 已生成' : '订阅文件待生成', color: toneColor.success },
    { label: '服务器在线', value: cluster ? `${cluster.onlineNodes}/${cluster.totalNodes}` : '—', sub: offline > 0 ? `${offline} 台服务器心跳中断` : '全部在线', color: offline > 0 ? toneColor.warning : toneColor.success },
    { label: '活动任务', value: activeTasks.length, sub: activeTasks[0] ? `${activeTasks[0].nodeId} · ${activeTasks[0].component}` : '无进行中任务', color: toneColor.info },
    { label: '来源', value: metrics?.snapshot.sources ?? '—', sub: '预检与就绪状态见订阅页', color: toneColor.info },
  ]

  const metricCells = [
    ['Agent 在线率', metrics?.summary.agentOnlineRate, '%'],
    ['订阅成功率', metrics?.summary.subscriptionSuccessRate, '%'],
    ['部署成功率', metrics?.summary.deploymentSuccessRate, '%'],
    ['平均部署耗时', metrics?.summary.deploymentAverageDurationMs == null ? null : Math.round(metrics.summary.deploymentAverageDurationMs / 1000), ' 秒'],
  ] as const

  const copyUrl = useCallback(async (url: string) => {
    try {
      await copyText(url)
      toast.success('已复制公共订阅文件 URL')
    } catch {
      toast.error('复制失败，请在订阅页查看地址')
    }
  }, [])

  const openPreview = useCallback(async (name: ArtifactState['name']) => {
    const response = await apiService.previewArtifact(name)
    if (response.success && response.data) setPreview(response.data)
    else toast.error('订阅文件预览失败')
  }, [])

  const validate = useCallback(async () => {
    setChecking(true)
    try {
      const response = await validateArtifacts.mutateAsync(undefined)
      const invalid = response.data?.artifacts.filter(i => !i.valid).length || 0
      if (invalid > 0) toast.warning(`${invalid} 个订阅文件未通过验证`)
      else toast.success('三个正式订阅文件均通过验证')
    } finally { setChecking(false) }
  }, [validateArtifacts])

  return (
    <>
      <WelcomeGuide visible={artifacts.length === 3 && artifacts.every(item => !item.exists) && (cluster?.totalNodes ?? 2) <= 1} />
      <PageHeader
        title="总览"
        description={`订阅生成、节点与订阅文件的当前状态。最近生成 ${formatDate(status?.clashLastUpdated || status?.subscriptionLastUpdated)}。`}
        actions={(
          <>
            <Button asChild size="sm" variant="default"><Link to="/nodes"><Plus size="1em" />添加服务器</Link></Button>
            <Button asChild size="sm" variant="outline"><Link to="/subscription"><RefreshCw size="1em" />生成订阅</Link></Button>
          </>
        )}
      />

      {backendReachable === false ? (
        <Alert variant="destructive" className="mb-3">
          <CircleAlert className="mt-0.5 size-5 shrink-0" />
          <div>
            <p className="font-semibold">仪表盘后端未运行</p>
            <p className="text-xs">当前为静态预览。通过 CLI 启动完整仪表盘：<code>miobridge dashboard start</code></p>
          </div>
        </Alert>
      ) : null}
      {error ? (
        <Alert variant="destructive" className="mb-3">
          <CircleAlert className="mt-0.5 size-5 shrink-0" />
          <div><p className="font-semibold">状态异常</p><p className="text-xs">{error}</p></div>
        </Alert>
      ) : null}

      <section className="mb-[14px] grid grid-cols-2 gap-2.5 lg:grid-cols-4">
        {statCells.map(c => <StatCell key={c.label} {...c} />)}
      </section>

      <section className="grid grid-cols-1 items-start gap-[14px] lg:[grid-template-columns:minmax(0,1.5fr)_minmax(0,1fr)]">
        {/* 输出订阅文件 */}
        <div className="mb-card @container min-w-0 overflow-hidden">
          <div className="flex items-center justify-between px-[18px] pb-2.5 pt-[14px]">
            <div>
              <h2 style={{ margin: 0, fontSize: 14.5, fontWeight: 700 }}>输出订阅文件</h2>
              <p style={{ margin: '2px 0 0', fontSize: 11.5, color: 'var(--muted-foreground)' }}>三个正式订阅文件的状态与分发入口</p>
            </div>
            <Button size="sm" variant="outline" onClick={validate} disabled={checking}>
              {checking ? '验证中…' : '验证全部'}
            </Button>
          </div>
          {session.isError && <Alert variant="destructive">{session.error.message} <Button size="sm" variant="link" onClick={() => void session.refetch()}>重试读取地址</Button></Alert>}
          <Table aria-label="输出订阅文件" className="min-w-0 @max-xl:block">
            <TableHeader className="@max-xl:sr-only">
              <TableRow>
                <TableHead style={{ padding: '6px 18px' }}>订阅文件</TableHead>
                <TableHead style={{ padding: '6px 10px' }}>状态</TableHead>
                <TableHead style={{ padding: '6px 10px' }}>大小</TableHead>
                <TableHead style={{ padding: '6px 10px' }}>更新时间</TableHead>
                <TableHead style={{ padding: '6px 18px', textAlign: 'right' }}>操作</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody className="@max-xl:block">
              {artifacts.map(item => {
                const tone = freshnessTone(item)
                const url = item.exists ? address(item.name) : ''
                return (
                  <TableRow key={item.name} className="@max-xl:grid @max-xl:grid-cols-2">
                    <TableCell style={{ padding: '9px 18px', borderBottom: '1px solid var(--border)' }}>
                      <span style={{ fontWeight: 600, fontSize: 12.5 }}>{ARTIFACT_LABEL[item.name] ?? item.name}</span><br />
                      <span className="signal-mono" style={{ fontSize: 10.5, color: 'var(--muted-foreground)' }}>/{item.name}</span>
                    </TableCell>
                    <TableCell style={{ padding: '9px 10px', borderBottom: '1px solid var(--border)' }}>
                      <StatusPill tone={tone}>{item.valid ? freshnessLabel(item.freshness) : '无效/缺失'}</StatusPill>
                    </TableCell>
                    <TableCell className="signal-mono" style={{ padding: '9px 10px', borderBottom: '1px solid var(--border)', fontSize: 11.5 }}><span className="@xl:hidden">大小 </span>{formatBytes(item.size)}</TableCell>
                    <TableCell style={{ padding: '9px 10px', borderBottom: '1px solid var(--border)', fontSize: 12, color: 'var(--muted-foreground)' }}><span className="@xl:hidden">更新 </span>{item.updatedAt ? formatDate(item.updatedAt) : '尚未生成'}</TableCell>
                    <TableCell className="col-span-full" style={{ padding: '9px 18px', borderBottom: '1px solid var(--border)' }}>
                      <span className="flex flex-wrap gap-1.5 @xl:justify-end">
                        <Button size="sm" variant="outline" onClick={() => copyUrl(url)} disabled={!url}>复制 URL</Button>
                        <Button size="sm" variant="outline" onClick={() => openPreview(item.name)} disabled={!item.exists}>预览</Button>
                        <Button asChild size="sm" className="aria-disabled:opacity-50"><a href={url ? address(item.name, true) : undefined} download aria-disabled={!url}>下载</a></Button>
                      </span>
                    </TableCell>
                  </TableRow>
                )
              })}
              {artifacts.length === 0 ? (
                <TableRow><TableCell colSpan={5} style={{ padding: '20px', textAlign: 'center', color: 'var(--muted-foreground)', fontSize: 12 }}>订阅文件状态尚未加载。</TableCell></TableRow>
              ) : null}
            </TableBody>
          </Table>
          <div className="flex items-center gap-2 px-[18px] py-2.5" style={{ fontSize: 11.5, color: 'var(--muted-foreground)' }}>
            <ArrowLeftRight size="1em" />需要临时转换外部订阅？
            <Button variant="link" className="px-0" onClick={openConvertModal}>打开临时转换器</Button>
            （不会覆盖正式文件）
          </div>
        </div>

        {/* 就绪检查 + 运行指标 */}
        <div className="flex flex-col gap-[14px]">
          <div className="mb-card" style={{ padding: '14px 18px' }}>
            <h2 style={{ margin: '0 0 10px', fontSize: 14.5, fontWeight: 700 }}>就绪检查</h2>
            <div className="flex flex-col gap-2">
              {readiness.map(r => (
                <div key={r.label} className="flex items-center gap-2.5">
                  {r.ok
                    ? <CircleCheck size={16} color="var(--success)" />
                    : <CircleAlert size={16} color="var(--warning)" />}
                  <div className="min-w-0 flex-1">
                    <p style={{ margin: 0, fontSize: 12.5, fontWeight: 600 }}>{r.label}</p>
                    <p style={{ margin: 0, fontSize: 11.5, color: 'var(--muted-foreground)' }}>{r.desc}</p>
                  </div>
                  {!r.ok && <Button asChild size="sm" variant="outline"><Link to={r.label === '文件写入' ? '/subscription' : r.label === 'mihomo 转换' ? '/help' : '/nodes'}>处理</Link></Button>}
                </div>
              ))}
            </div>
          </div>

          <div className="mb-card" style={{ padding: '14px 18px' }}>
            <div className="mb-2.5 flex items-center justify-between">
              <h2 style={{ margin: 0, fontSize: 14.5, fontWeight: 700 }}>运行指标</h2>
              <div className="flex gap-1">
                {RANGES.map(r => {
                  const active = metricRange === r
                  return (
                    <Button key={r} size="sm" variant={active ? "secondary" : "ghost"} aria-pressed={active} onClick={() => setMetricRange(r)}>{r}</Button>
                  )
                })}
              </div>
            </div>
            <div className="grid grid-cols-2 gap-2">
              {metricCells.map(([label, value, suffix]) => (
                <div key={label} style={{ padding: '9px 12px', borderRadius: 10, background: 'var(--card2)' }}>
                  <p style={{ margin: 0, fontSize: 11, color: 'var(--muted-foreground)' }}>{label}</p>
                  <p className="signal-mono" style={{ margin: '2px 0 0', fontSize: 16, fontWeight: 600 }}>{value ?? '—'}{value != null ? suffix : ''}</p>
                </div>
              ))}
            </div>
          </div>
        </div>
      </section>

      <Dialog open={Boolean(preview)} onOpenChange={open => { if (!open) setPreview(null) }}>
        <DialogContent className="max-w-4xl">
          <DialogHeader>
            <DialogTitle>{preview?.name} 预览</DialogTitle>
            <DialogDescription>{preview?.truncated ? '内容较长，当前只显示前 50,000 字符。' : '当前正式发布内容。'}</DialogDescription>
          </DialogHeader>
          <Terminal output={preview?.content ?? ''} autoScroll={false}><TerminalContent className="max-h-[65vh] text-xs" /></Terminal>
        </DialogContent>
      </Dialog>
    </>
  )
}
