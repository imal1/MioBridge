import { Button } from '@/components/ui/button'
import { Alert } from '@/components/ui/alert'
import { Dialog, DialogTrigger, DialogContent, DialogTitle, DialogHeader, DialogDescription, DialogFooter, DialogClose } from '@/components/ui/dialog'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { StatusPill } from '@/components/shared/Compact'
import { errorMessage as message } from '@/lib/errorMessage';
import { useCallback, useEffect, useMemo, useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import { CircleAlert, CircleCheck, CirclePlay } from 'lucide-react'
import { Link } from 'react-router-dom'
import { toast } from 'sonner'
import { streamServerEvents } from '@/lib/sse'
import {
  queryKeys, useArtifacts, useClusterStatus, useRetrySubscriptionJob, useStartSubscriptionJob,
  useStatus, useSubscriptionJobs, useSubscriptionPolicy, useSubscriptionPreflight,
} from '@/lib/queries'
import type { ArtifactState, SubscriptionJob } from '@/lib/types'
import PageHeader from '@/components/shared/PageHeader'

const STEP_LABELS: Record<SubscriptionJob['step'], string> = {
  collect: '采集', parse: '解析', deduplicate: '去重', encode: '编码', convert: 'mihomo 转换',
  validate: '验证', publish: '原子发布', backup: '备份', done: '完成',
}
const ARTIFACT_LABEL: Record<string, string> = { 'raw.txt': 'raw.txt', 'subscription.txt': 'subscription.txt', 'clash.yaml': 'clash.yaml' }


function freshnessLabel(v: ArtifactState['freshness']) {
  return v === 'fresh' ? '新鲜' : v === 'expiring' ? '即将过期' : v === 'stale' ? '已过期' : '无效'
}
function formatBytes(v?: number) { return v ? `${new Intl.NumberFormat('zh-CN', { maximumFractionDigits: 1 }).format(v / 1024)} KB` : '-' }

function jobTone(job: SubscriptionJob): 'success' | 'warning' | 'danger' | 'muted' {
  if (job.status === 'succeeded') return 'success'
  if (job.status === 'partial') return 'warning'
  if (job.status === 'failed') return 'danger'
  return 'muted'
}
function jobStatusText(job: SubscriptionJob) {
  return job.status === 'blocked' ? '已拦截' : job.status === 'succeeded' ? '成功' : job.status === 'partial' ? '部分成功' : job.status === 'failed' ? '失败' : job.status === 'queued' ? '排队中' : '生成中'
}

export default function SubscriptionPage() {
  const queryClient = useQueryClient()
  const pollOptions = { refetchInterval: 5000, refetchIntervalInBackground: false } as const
  const clusterQuery = useClusterStatus(pollOptions)
  // 预检是一次对全部节点的实时扇出（还会在本机 spawn sing-box），耗时远超 5s 轮询间隔，
  // 按 5s 轮它只会让请求互相叠压。它不是实时指标，30s 足够。
  const preflightQuery = useSubscriptionPreflight({ ...pollOptions, refetchInterval: false })
  const jobsQuery = useSubscriptionJobs(pollOptions)
  const artifactsQuery = useArtifacts()
  const statusQuery = useStatus()
  const policyQuery = useSubscriptionPolicy()
  const startJob = useStartSubscriptionJob()
  const retryJob = useRetrySubscriptionJob()

  const cluster = clusterQuery.data ?? null
  const preflight = preflightQuery.data ?? null
  const PreflightIcon = preflight?.ready ? CircleCheck : CircleAlert
  const jobs = useMemo(() => jobsQuery.data ?? [], [jobsQuery.data])
  const artifacts = artifactsQuery.data ?? []
  const status = statusQuery.data ?? null

  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [streamBroken, setStreamBroken] = useState(false)
  const [streamAttempt, setStreamAttempt] = useState(0)

  const refresh = useCallback(async () => {
    await Promise.all([
      queryClient.invalidateQueries({ queryKey: queryKeys.clusterStatus }),
      queryClient.invalidateQueries({ queryKey: queryKeys.subscriptionPreflight }),
      queryClient.invalidateQueries({ queryKey: queryKeys.subscriptionJobs }),
    ])
  }, [queryClient])

  const activeJobs = useMemo(() => jobs.filter(j => j.status === 'queued' || j.status === 'running'), [jobs])
  useEffect(() => {
    if (!activeJobs.length) { setStreamBroken(false); return }
    const controllers = activeJobs.map(job => {
      const controller = new AbortController()
      streamServerEvents(`/api/subscription-jobs/${encodeURIComponent(job.id)}/events`, {
        signal: controller.signal,
        onMessage: () => { setStreamBroken(false); refresh().catch(() => {}) },
      }).catch(() => { if (!controller.signal.aborted) setStreamBroken(true) })
      return controller
    })
    return () => controllers.forEach(c => c.abort())
  }, [activeJobs.map(j => j.id).join(','), refresh, streamAttempt])

  const generate = useCallback(async () => {
    setLoading(true); setError(null)
    try {
      // 不在这里再预检一次：服务端 start() 本身就会跑预检并把 blockingErrors 作为错误抛回来。
      // 多这一次调用只是把一次完整的节点扇出（不可达节点尤其慢）串在点击和任务创建之间。
      const response = await startJob.mutateAsync()
      if (!response.success) throw new Error(message(response.error, '创建订阅任务失败'))
      toast.success('订阅任务已持久化并进入队列', { description: response.data?.jobId })
    } catch (caught) { const d = caught instanceof Error ? caught.message : '创建订阅任务失败'; setError(d); toast.error('订阅生成未启动', { description: d }) }
    finally { setLoading(false) }
  }, [startJob])

  const retry = useCallback(async (job: SubscriptionJob) => {
    try {
      const response = await retryJob.mutateAsync(job.id)
      if (!response.success) throw new Error(message(response.error, '无法按原输入重试'))
      toast.success('已按上次输入创建重试任务')
    } catch (caught) { const d = caught instanceof Error ? caught.message : '无法按原输入重试'; setError(d); toast.error('任务重试失败', { description: d }) }
  }, [retryJob])

  const policy = policyQuery.data
  // ---- health checks ----
  const allExist = artifacts.length > 0 && artifacts.every(a => a.exists)
  const [last, prev] = jobs.filter(j => j.status === 'succeeded' || j.status === 'partial')
  const dropOk = !last || !prev || prev.nodesGenerated === 0 || (last.nodesGenerated - prev.nodesGenerated) / prev.nodesGenerated >= -((policy?.nodeDropPercent ?? 30) / 100)
  const checks = [
    ...artifacts.map(a => ({ label: ARTIFACT_LABEL[a.name] ?? a.name, detail: `${formatBytes(a.size)} · ${freshnessLabel(a.freshness)}`, ok: a.valid && a.freshness === 'fresh' })),
    { label: 'mihomo 转换器', detail: status?.mihomoAvailable ? status.mihomoVersion || '已安装' : '未安装', ok: Boolean(status?.mihomoAvailable) },
    { label: '公共兼容 URL', detail: '/raw.txt · /subscription.txt · /clash.yaml', ok: allExist },
    { label: '节点突降阈值', detail: last && prev ? `较上次 ${prev.nodesGenerated} → ${last.nodesGenerated}，阈值 ${policy?.nodeDropPercent ?? 30}%` : '暂无对比数据', ok: dropOk },
  ]

  const sourceNodes = cluster?.nodes || []

  return (
    <>
      <PageHeader
        title="订阅生成"
        description="检查来源、生成订阅并查看任务历史。"
        actions={(
          <Button size="sm" onClick={generate} disabled={loading || !preflight?.ready || activeJobs.length > 0}>
            {/* 按钮被 preflight.ready 把着，预检没回来之前它是禁用的。标签必须说明原因，
                否则用户只会看到一个「创建生成任务」按钮点了没反应。 */}
            <CirclePlay size={15} />
            {loading ? '创建中…'
              : activeJobs.length ? '生成任务执行中'
              : preflightQuery.isPending ? '预检中…'
              : preflightQuery.isError ? '预检失败'
              : !preflight?.ready ? '预检未通过'
              : '创建生成任务'}
          </Button>
        )}
      />

      {error ? (
        <Alert variant="destructive" className="mb-3">
          <CircleAlert className="mt-0.5 size-5 shrink-0" />
          <div><p className="font-semibold">订阅任务失败</p><p className="text-xs">{error}</p></div>
        </Alert>
      ) : null}
      {preflightQuery.isError && <Alert variant="destructive">{message(preflightQuery.error, '预检失败')}</Alert>}
      {streamBroken ? (
        <Alert variant="destructive" className="mb-3">
          <CircleAlert className="size-5 shrink-0" />
          <div className="flex flex-wrap items-center gap-3"><span className="text-xs">进度连接中断；任务仍在服务端执行。</span>
            <Button size="sm" variant="outline" onClick={() => { setStreamBroken(false); setStreamAttempt(v => v + 1); refresh().catch(() => {}) }}>重新连接</Button>
          </div>
        </Alert>
      ) : null}

      {preflight ? (
        <Alert variant={preflight.ready ? "default" : "destructive"} role="status" className="mb-3">
          <PreflightIcon size={17} style={{ color: preflight.ready ? 'var(--primary)' : 'var(--danger)' }} />
          <p style={{ margin: 0, fontSize: 12.5 }}>
            <strong>{preflight.ready ? '生成前检查通过' : '生成被阻断'}</strong>{' — '}
            {preflight.ready
              ? `预计从 ${preflight.sourcesTotal} 个来源生成约 ${preflight.nodesEstimated} 个节点；管线：采集 → 解析 → 去重 → 编码 → mihomo 转换 → 验证 → 原子发布 → 备份。`
              : preflight.blockingErrors.join('；')}
          </p>
        </Alert>
      ) : null}

      <section className="grid grid-cols-1 items-start gap-[14px] lg:[grid-template-columns:minmax(0,1.15fr)_minmax(0,1fr)]">
        {/* left */}
        <div className="flex min-w-0 flex-col gap-[14px]">
          {/* 健康检查 */}
          <div className="mb-card" style={{ padding: '14px 18px' }}>
            <h2 style={{ margin: '0 0 10px', fontSize: 14.5, fontWeight: 700 }}>健康检查</h2>
            <div className="grid gap-2" style={{ gridTemplateColumns: '1fr 1fr' }}>
              {checks.map(c => (
                <div key={c.label} className="flex items-start gap-2" style={{ padding: '8px 10px', borderRadius: 10, background: 'var(--card2)' }}>
                  {c.ok
                    ? <CircleCheck size={14} color="var(--success)" className="mt-0.5" />
                    : <CircleAlert size={14} color="var(--warning)" className="mt-0.5" />}
                  <div className="min-w-0"><p style={{ margin: 0, fontSize: 12, fontWeight: 600 }}>{c.label}</p><p style={{ margin: '1px 0 0', fontSize: 10.5, color: 'var(--muted-foreground)' }}>{c.detail}</p></div>
                </div>
              ))}
            </div>
          </div>

          {/* 任务历史 */}
          <div className="mb-card @container overflow-hidden">
            <div style={{ padding: '12px 18px 8px' }}>
              <h2 style={{ margin: 0, fontSize: 14.5, fontWeight: 700 }}>任务历史</h2>
              <p style={{ margin: '2px 0 0', fontSize: 11.5, color: 'var(--muted-foreground)' }}>刷新与服务重启后可恢复；失败任务支持按原输入重试。</p>
            </div>
            <Table aria-label="任务历史" className="min-w-0 @max-lg:block">
              <TableHeader className="@max-lg:sr-only"><TableRow><TableHead>生成记录</TableHead><TableHead>步骤</TableHead><TableHead>状态</TableHead><TableHead className="text-right">操作</TableHead></TableRow></TableHeader>
              <TableBody className="@max-lg:block">
                {jobs.map(job => {
                  const tone = jobTone(job)
                  return (
                    <TableRow key={job.id} className="@max-lg:grid @max-lg:grid-cols-[minmax(0,1fr)_auto]">
                      <TableCell className="col-span-full" style={{ padding: '9px 18px', borderTop: '1px solid var(--border)' }}>
                        <span style={{ fontWeight: 600, fontSize: 12.5 }}>{job.nodesGenerated} 个节点</span><br />
                        <span style={{ fontSize: 11, color: 'var(--muted-foreground)' }}>{new Date(job.createdAt).toLocaleString('zh-CN')} · 来源 {job.sourcesSucceeded}/{job.sourcesTotal}</span>
                      </TableCell>
                      <TableCell className="[overflow-wrap:anywhere]" style={{ padding: '9px 10px', borderTop: '1px solid var(--border)', fontSize: 11.5, color: 'var(--muted-foreground)' }}>{STEP_LABELS[job.step]} · {job.message}{job.diff && <details><summary>查看差异</summary><p>新增：{job.diff.added.join('、') || '无'}</p><p>删除：{job.diff.removed.join('、') || '无'}</p></details>}</TableCell>
                      <TableCell style={{ padding: '9px 10px', borderTop: '1px solid var(--border)' }}>
                        <StatusPill tone={tone}>{jobStatusText(job)}</StatusPill>
                      </TableCell>
                      <TableCell className="col-span-full" style={{ padding: '9px 18px', borderTop: '1px solid var(--border)' }}>
                        <span className="flex flex-wrap gap-1.5 @lg:justify-end">
                          {job.status === 'blocked' && <Dialog>
                            <DialogTrigger asChild><Button size="sm" variant="outline">强制发布</Button></DialogTrigger>
                            <DialogContent><DialogHeader><DialogTitle>强制发布订阅？</DialogTitle><DialogDescription>强制发布可能移除客户端中的代理节点，请确认已查看差异。</DialogDescription></DialogHeader>
                              <DialogFooter><DialogClose asChild><Button variant="outline">取消</Button></DialogClose>
                                <DialogClose asChild><Button variant="destructive" onClick={async () => {
                            try {
                              const response = await fetch('/api/subscription-jobs', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ force: true }) })
                              if (!response.ok) throw new Error('强制发布失败')
                              await jobsQuery.refetch()
                            } catch (error) { toast.error(error instanceof Error ? error.message : '强制发布失败') }
                          }}>确认发布</Button></DialogClose>
                              </DialogFooter>
                            </DialogContent>
                          </Dialog>}
                          {job.status === 'failed' || job.status === 'partial' ? <Button size="sm" variant="outline" onClick={() => retry(job)}>重试</Button> : null}
                          <Button asChild size="sm" variant="outline"><Link to={`/logs?source=subscription&task=${encodeURIComponent(job.id)}`}>日志</Link></Button>
                        </span>
                      </TableCell>
                    </TableRow>
                  )
                })}
                {jobs.length === 0 ? <TableRow><TableCell colSpan={4} style={{ padding: 24, textAlign: 'center', color: 'var(--muted-foreground)', fontSize: 12 }}>
                  {jobsQuery.isPending ? '正在加载任务历史…' : jobsQuery.isError ? <Alert variant="destructive">{message(jobsQuery.error, '任务历史加载失败')} <Button size="sm" variant="outline" onClick={() => void jobsQuery.refetch()}>重试</Button></Alert> : '尚无订阅生成记录。'}
                </TableCell></TableRow> : null}
              </TableBody>
            </Table>
          </div>
        </div>

        {/* right */}
        <div className="flex flex-col gap-[14px]">
          {/* 来源就绪度 */}
          <div className="mb-card" style={{ padding: '14px 18px' }}>
            <h2 style={{ margin: '0 0 4px', fontSize: 14.5, fontWeight: 700 }}>来源就绪度</h2>
            <p style={{ margin: '0 0 10px', fontSize: 11.5, color: 'var(--muted-foreground)' }}>{preflight?.sourcesTotal ?? sourceNodes.length} 个来源 · {sourceNodes.filter(n => n.online).length} 个可读</p>
            <div className="flex flex-col gap-[7px]">
              {sourceNodes.map(node => {
                const tone = node.online ? 'success' : 'warning'
                return (
                  <div key={node.nodeId} className="flex items-center justify-between gap-2" style={{ padding: '8px 11px', borderRadius: 10, background: 'var(--card2)' }}>
                    <div><p style={{ margin: 0, fontSize: 12.5, fontWeight: 600 }}>{node.name}</p><p style={{ margin: 0, fontSize: 10.5, color: 'var(--muted-foreground)' }}>{node.configuredKernels.map(k => k.type).join(' · ') || '未配置监控核心'} · {node.nodesCount ?? 0} 个来源</p></div>
                    <StatusPill tone={tone}>{node.sourceCached ? `缓存（${Math.max(0, (Date.now() - Date.parse(node.sourceCollectedAt ?? '')) / 3600000).toFixed(1)} 小时前）` : node.online ? '可读' : '不可读'}</StatusPill>
                  </div>
                )
              })}
              {sourceNodes.length === 0 ? (
                <div style={{ padding: 20, textAlign: 'center' }}>
                  <p style={{ margin: 0, fontSize: 12, color: 'var(--muted-foreground)' }}>没有来源节点。</p>
                  <Button asChild size="sm" className="mt-2"><Link to="/nodes?intent=add">添加节点</Link></Button>
                </div>
              ) : null}
            </div>
          </div>

        </div>
      </section>
    </>
  )
}
