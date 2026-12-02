import { useEffect, useRef, useState, type FormEvent } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import { Plus, RefreshCw } from 'lucide-react'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent } from '@/components/ui/card'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { QueryBoundary } from '@/components/shared/QueryBoundary'
import { apiService, type ApiResponse } from '@/lib/api'
import { errorMessage, subscriptionErrorMessage as safeMessage } from '@/lib/errorMessage'
import { queryKeys, useArtifacts, useStartSubscriptionJob, useSubscriptionJobs, useSubscriptionSources } from '@/lib/queries'
import type { SubscriptionJob, SubscriptionSource } from '@/lib/types'

const sourceStatus = { pending: '尚未刷新', success: '刷新成功', cached: '刷新失败，已使用缓存', failed: '刷新失败', disabled: '已停用' }
const jobStatus = { queued: '排队中', running: '生成中', succeeded: '生成成功', partial: '部分成功', failed: '生成失败', blocked: '发布已拦截' }
const activeJob = (job: SubscriptionJob) => job.status === 'running' || job.status === 'queued'
const formatTime = (value: string) => new Date(value).toLocaleString('zh-CN', { hour12: false })

type Editor = { kind: 'create' } | { kind: 'edit' | 'delete'; source: SubscriptionSource }

function GenerationPanel({ busy }: { busy: boolean }) {
  const client = useQueryClient()
  const jobs = useSubscriptionJobs({ refetchInterval: 3000 })
  const artifacts = useArtifacts()
  const start = useStartSubscriptionJob()
  const [requestedId, setRequestedId] = useState('')
  const [error, setError] = useState('')
  const requestedJob = jobs.data?.find(job => job.id === requestedId)
  const latest = requestedJob ?? jobs.data?.[0]
  const completedId = jobs.data?.find(job => !activeJob(job))?.id
  const requestedCompletedId = requestedJob && !activeJob(requestedJob) ? requestedJob.id : undefined
  const running = jobs.data?.some(activeJob)
  useEffect(() => {
    if (!completedId && !requestedCompletedId) return
    for (const key of [queryKeys.subscriptionSources, queryKeys.artifacts, queryKeys.status, queryKeys.clusterStatus]) {
      void client.invalidateQueries({ queryKey: key })
    }
  }, [client, completedId, requestedCompletedId])

  async function generate() {
    setError('')
    try {
      const result = await start.mutateAsync()
      if (!result.success || !result.data?.jobId) throw new Error(errorMessage(result.error, '无法创建生成任务'))
      setRequestedId(result.data.jobId)
    } catch (cause) {
      setError(safeMessage(cause, '无法创建生成任务'))
      // A failed preflight may already have recorded a source's first refresh error.
      void client.invalidateQueries({ queryKey: queryKeys.subscriptionSources })
    }
  }

  return <section className="space-y-3 border-t border-border pt-5" aria-label="本站订阅产物">
    <div className="flex flex-wrap items-center justify-between gap-3">
      <div><h3 className="font-semibold">本站订阅产物</h3><p className="text-sm text-muted-foreground">更新时会刷新所有已启用的外部源，并与本站节点一起重新生成订阅。客户端订阅地址可在「订阅」页复制。</p></div>
      <Button size="sm" variant="outline" disabled={busy || start.isPending || jobs.isPending || jobs.isError || !!running} onClick={generate}><RefreshCw />{running || start.isPending ? '更新中…' : '更新订阅'}</Button>
    </div>
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {jobs.isError && <p role="alert" className="text-sm text-destructive">无法读取任务进度。<Button size="sm" variant="ghost" onClick={() => void jobs.refetch()}>重试</Button></p>}
    {latest && <p role="status" className="text-sm">{requestedJob ? '本次任务' : '最近任务'} · {jobStatus[latest.status]}{activeJob(latest) ? ` · ${latest.progress}%` : ` · ${latest.nodesGenerated} 个节点`}</p>}
    {!!latest?.externalSources?.length && <details className="text-sm"><summary className="cursor-pointer">查看任务采集记录</summary>
      <ul className="mt-2 space-y-1">{latest.externalSources.map(source => <li key={source.id} className="break-words">{source.name} · {sourceStatus[source.status]} · {source.nodeCount} 个节点</li>)}</ul>
    </details>}
    <QueryBoundary query={artifacts}>{items => <ul className="grid gap-2">{items.map(item => <li key={item.name} className="rounded-xl bg-muted px-3 py-2 text-sm">
      <strong>{item.name}</strong><p className="text-xs text-muted-foreground">{item.exists ? `${item.valid ? '已发布' : '验证失败'} · ${item.size} B` : '尚未生成'}</p>
      {item.updatedAt && <time className="text-xs text-muted-foreground" dateTime={item.updatedAt}>{formatTime(item.updatedAt)}</time>}
    </li>)}</ul>}</QueryBoundary>
  </section>
}

export default function ExternalSources() {
  const client = useQueryClient()
  const sources = useSubscriptionSources()
  const [editor, setEditor] = useState<Editor | null>(null)
  const [name, setName] = useState('')
  const [url, setUrl] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')

  const addButton = useRef<HTMLButtonElement>(null)
  const opener = useRef<HTMLButtonElement | null>(null)

  function open(next: Editor | null, trigger?: HTMLButtonElement) {
    if (trigger) opener.current = trigger
    setName(next?.kind === 'edit' ? next.source.name : '')
    setUrl('')
    setError('')
    setEditor(next)
  }

  async function save(request: () => Promise<ApiResponse<unknown>>) {
    setError('')
    setBusy(true)
    try {
      const response = await request()
      if (!response.success) throw new Error(errorMessage(response.error, '保存失败，请重试'))
      await Promise.all([queryKeys.subscriptionSources, queryKeys.subscriptionPreflight].map(queryKey => client.invalidateQueries({ queryKey })))
      open(null)
    } catch (cause) { setError(safeMessage(cause, '保存失败，请重试')) }
    finally { setBusy(false) }
  }

  function submit(event: FormEvent) {
    event.preventDefault()
    if (!editor || busy) return
    if (editor.kind === 'delete') return void save(() => apiService.deleteSubscriptionSource(editor.source.id))
    const address = url.trim()
    if (!name.trim()) return setError('请输入来源名称')
    if (editor.kind === 'create' || address) {
      if (!/^https?:\/\//i.test(address) || !URL.canParse(address)) return setError('请输入完整的 HTTP 或 HTTPS 地址')
    }
    const trimmedName = name.trim()
    void save(() => editor.kind === 'create'
      ? apiService.createSubscriptionSource({ name: trimmedName, url: address })
      : apiService.updateSubscriptionSource(editor.source.id, { name: trimmedName, ...(address && { url: address }) }))
  }

  return <section aria-label="外部订阅源" className="min-w-0 space-y-5">
    <header className="flex flex-wrap items-center justify-between gap-3">
      <div><h1 className="text-2xl font-bold">外部订阅源</h1><p className="text-sm text-muted-foreground">上游支持节点链接、Base64 订阅和 Clash YAML。收集到的节点与本站节点一起发布到 clash.yaml。</p></div>
      <Button ref={addButton} size="sm" disabled={busy} onClick={event => open({ kind: 'create' }, event.currentTarget)}><Plus />添加外部源</Button>
    </header>
    <GenerationPanel busy={busy} />
    {!editor && error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    <QueryBoundary query={sources} isEmpty={items => !items.length} empty={<p className="rounded-xl bg-muted p-5 text-sm">暂无外部订阅源。点击「添加外部源」接入第一个上游订阅。</p>}>
      {items => <ul className="grid gap-3 lg:grid-cols-2">{items.map(source => <li key={source.id} className="min-w-0"><Card><CardContent className="space-y-3 p-4">
        <div className="flex items-start justify-between gap-2">
          <div className="min-w-0"><h3 className="break-all font-semibold">{source.name}</h3><p className="break-all text-xs text-muted-foreground">{source.maskedUrl}</p></div>
          <Badge variant={source.enabled ? 'secondary' : 'outline'} className="shrink-0">{source.enabled ? '已启用' : '已停用'}</Badge>
        </div>
        <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 text-sm [&>dt]:text-muted-foreground">
          <dt>最近刷新</dt><dd>{sourceStatus[source.status]}</dd>
          {source.lastAttemptAt && <><dt>最近尝试</dt><dd>{formatTime(source.lastAttemptAt)}</dd></>}
          <dt>最近成功</dt><dd>{source.lastSuccessAt ? formatTime(source.lastSuccessAt) : '尚无成功记录'}</dd>
          <dt>节点数量</dt><dd>{source.nodeCount}</dd>
          <dt>本次缓存</dt><dd>{source.usedCache ? '已使用缓存' : '未使用'}</dd>
        </dl>
        {source.error && <p className="break-words text-sm text-destructive">{safeMessage(source.error, '刷新失败')}</p>}
        {source.skippedCount > 0 && <p className="text-sm text-muted-foreground">已跳过 {source.skippedCount} 项 · {source.skipReasons.map(item => `${safeMessage(item.reason, '无法转换')} (${item.count})`).join('、')}</p>}
        <div className="flex flex-wrap gap-1">
          <Button size="sm" variant="outline" disabled={busy} onClick={event => open({ kind: 'edit', source }, event.currentTarget)}>编辑</Button>
          <Button size="sm" variant="ghost" disabled={busy} onClick={() => void save(() => apiService.updateSubscriptionSource(source.id, { enabled: !source.enabled }))}>{source.enabled ? '停用' : '重新启用'}</Button>
          <Button size="sm" variant="ghost" disabled={busy} onClick={event => open({ kind: 'delete', source }, event.currentTarget)}>删除</Button>
        </div>
      </CardContent></Card></li>)}</ul>}
    </QueryBoundary>
    <Dialog open={!!editor} onOpenChange={shown => { if (!shown && !busy) open(null) }}>
      {editor && <DialogContent className="sm:max-w-md" onCloseAutoFocus={event => {
        event.preventDefault()
        const target = opener.current?.isConnected ? opener.current : addButton.current
        target?.focus()
      }}>
        <DialogHeader><DialogTitle>{editor.kind === 'create' ? '添加外部源' : editor.kind === 'edit' ? '编辑外部源' : '删除外部源'}</DialogTitle>
          <DialogDescription>{editor.kind === 'delete' ? `删除「${editor.source.name}」后，下次生成将移除它独有的节点。` : '上游订阅地址可能含有凭据，保存后仅显示主机名。'}</DialogDescription>
        </DialogHeader>
        <form onSubmit={submit} className="space-y-4">
          {editor.kind !== 'delete' && <>
            <div className="space-y-1"><Label htmlFor="external-source-name">来源名称</Label><Input id="external-source-name" value={name} onChange={event => setName(event.target.value)} disabled={busy} /></div>
            <div className="space-y-1"><Label htmlFor="external-source-url">上游订阅地址</Label><Input id="external-source-url" type="password" autoComplete="new-password" spellCheck={false} value={url} onChange={event => setUrl(event.target.value)} disabled={busy} placeholder={editor.kind === 'edit' ? '留空保留现有地址' : 'https://'} /></div>
          </>}
          {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
          <DialogFooter className="gap-2"><Button type="button" variant="outline" disabled={busy} onClick={() => open(null)}>取消</Button>
            <Button type="submit" variant={editor.kind === 'delete' ? 'destructive' : 'default'} disabled={busy}>{editor.kind === 'delete' ? '确认删除' : '保存'}</Button></DialogFooter>
        </form>
      </DialogContent>}
    </Dialog>
  </section>
}
