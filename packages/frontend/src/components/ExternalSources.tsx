import { StatusPill } from '@/components/shared/Compact'
import { EditorActions, OperationDialog } from '@/components/shared/OperationDialog'
import { DetailPanel } from '@/components/shared/DetailPanel'
import { SourceTextEditor } from '@/components/shared/SourceTextEditor'
import { TextField } from '@/components/shared/EditorFields'
import { OperationAction } from '@/components/shared/OperationAction'
import { useRef, useState, type FormEvent } from 'react'
import { useIsMutating, useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Plus, RefreshCw } from 'lucide-react'
import { QueryBoundary } from '@/components/shared/QueryBoundary'
import { apiService, type ApiResponse } from '@/lib/api'
import { errorMessage, subscriptionErrorMessage as safeMessage } from '@/lib/errorMessage'
import { queryKeys, useSubscriptionSources } from '@/lib/queries'
import { sourceStatus, type ExternalCatalogLine, type SubscriptionSource } from '@/lib/types'

const formatTime = (value: string) => new Date(value).toLocaleString('zh-CN', { hour12: false })

type Editor = { kind: 'create'; paste?: boolean } | { kind: 'edit' | 'delete'; source: SubscriptionSource }

const lineHealth = { reachable: '连通', unreachable: '不连通', untested: '未检测' }
const untestedReasons = {
  'not-run': '这条线路尚未执行连通性检测',
  'missing-kernel': '主控未找到 Mihomo 内核',
  'unsupported-config': '当前探测器不支持此线路配置',
  'restricted-address': '线路地址不符合公网探测条件',
  'dns-timeout': '线路地址解析超时',
  'probe-unavailable': '主控未能取得有效的检测结果',
} satisfies Record<NonNullable<ExternalCatalogLine['untestedReason']>, string>
const refreshKey = ['refresh-subscription-source'] as const
const phaseText = { fetching: '正在获取上游订阅', parsing: '正在解析线路', saving: '正在保存刷新结果' }

function SourceLines({ source, busy }: { source: SubscriptionSource; busy: boolean }) {
  const client = useQueryClient()
  const [expanded, setExpanded] = useState(false)
  const queryKey = ['subscription-source-lines', source.id, source.catalogUpdatedAt] as const
  const catalog = useQuery({
    queryKey, enabled: expanded,
    queryFn: async () => {
      const result = await apiService.getSubscriptionSourceLines(source.id)
      if (!result.success || !result.data) throw new Error(safeMessage(result.error, '读取线路失败'))
      return result.data.lines
    },
  })
  const refresh = useMutation({
    mutationKey: refreshKey,
    mutationFn: async () => {
      const result = await apiService.refreshSubscriptionSource(source.id)
      if (!result.success || !result.data) throw new Error(safeMessage(result.error, '刷新线路失败'))
      return result.data
    },
    onSuccess: async data => {
      client.setQueryData(['subscription-source-lines', source.id, data.source.catalogUpdatedAt], data.lines)
      if (data.source.status === 'success') setExpanded(true)
    },
    onSettled: () => Promise.all([queryKeys.subscriptionSources, queryKeys.template].map(queryKey => client.invalidateQueries({ queryKey }))),
  })
  const progress = source.refreshProgress
  const refreshing = refresh.isPending || Boolean(progress)
  const failed = source.catalogRefreshFailedAt || source.status === 'failed' || source.status === 'cached' || refresh.isError
  return <div className="space-y-2">
    <div className="flex flex-wrap gap-2">
      <OperationAction size="sm" variant="outline" disabled={!source.enabled || busy} pending={refreshing} onClick={() => refresh.mutate()}><RefreshCw />{refreshing ? '刷新中…' : '刷新线路'}</OperationAction>
      <OperationAction size="sm" variant="ghost" aria-expanded={expanded} onClick={() => setExpanded(value => !value)}>{expanded ? '收起线路' : '查看线路'}</OperationAction>
    </div>
    {refreshing && <p role="status" className="text-sm">{!progress ? '正在等待刷新结果' : progress.phase === 'probing'
      ? `正在检测线路，已处理 ${progress.completed} / ${progress.total} 条` : phaseText[progress.phase]}</p>}
    {failed && <p className="text-sm text-muted-foreground">{source.catalogUpdatedAt
      ? `当前沿用上次成功的线路目录（${formatTime(source.catalogUpdatedAt)}），检测结果来自该目录。`
      : '尚无成功保存的线路目录。'}</p>}
    {refresh.isError && <p role="alert" className="text-sm text-destructive">{safeMessage(refresh.error, '刷新线路失败')}</p>}
    {expanded && <QueryBoundary query={catalog} isEmpty={lines => !lines.length} empty={<p className="text-sm text-muted-foreground">目录内暂无线路。</p>}>
      {lines => <div className="text-sm">
        <p className="text-muted-foreground">主控线路检测{source.catalogUpdatedAt && ` · 目录更新于 ${formatTime(source.catalogUpdatedAt)}`}</p>
        <ul className="divide-y divide-border">{lines.map(line => <li key={line.id} className="break-words py-2">
          <strong>{line.name}</strong> · {line.protocol} · {line.id.slice(-8)} · {lineHealth[line.health]}
          {line.health === 'untested' && <span className="text-muted-foreground">（{line.untestedReason ? untestedReasons[line.untestedReason] : '尚无检测结果记录'}）</span>}
          {line.checkedAt && <time className="ml-2 text-muted-foreground" dateTime={line.checkedAt}>{formatTime(line.checkedAt)}</time>}
        </li>)}</ul>
      </div>}
    </QueryBoundary>}
  </div>
}

export default function ExternalSources() {
  const client = useQueryClient()
  const pendingRefreshes = useIsMutating({ mutationKey: refreshKey })
  const sources = useSubscriptionSources({ staleTime: 0, refetchInterval: query =>
    pendingRefreshes || query.state.data?.some(source => source.refreshProgress) ? 750 : 5000 })
  const [editor, setEditor] = useState<Editor | null>(null)
  const [name, setName] = useState('')
  const [url, setUrl] = useState('')
  const [content, setContent] = useState('')
  const isPaste = editor?.kind === 'create' ? editor.paste : editor?.source.kind === 'paste'
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')

  const addButton = useRef<HTMLButtonElement>(null)
  const opener = useRef<HTMLButtonElement | null>(null)

  function open(next: Editor | null, trigger?: HTMLButtonElement) {
    if (trigger) opener.current = trigger
    setName(next?.kind === 'edit' ? next.source.name : '')
    setUrl('')
    setContent('')
    setError('')
    setEditor(next)
  }

  async function save(request: () => Promise<ApiResponse<unknown>>) {
    setError('')
    setBusy(true)
    try {
      const response = await request()
      if (!response.success) throw new Error(errorMessage(response.error, '保存失败，请重试'))
      await Promise.all([queryKeys.subscriptionSources, ['subscription-source-lines'], queryKeys.subscriptionPreflight, queryKeys.template].map(queryKey => client.invalidateQueries({ queryKey })))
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
    if (isPaste) {
      const links = content.trim()
      if (editor.kind === 'create' && !links) return setError('请粘贴节点链接，每行一条')
      return void save(() => editor.kind === 'create'
        ? apiService.createSubscriptionSource({ name: name.trim(), kind: 'paste', content: links })
        : apiService.updateSubscriptionSource(editor.source.id, { name: name.trim(), ...(links && { content: links }) }))
    }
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
      <div><h1 className="text-2xl font-bold">外部订阅源</h1><p className="text-sm text-muted-foreground">接入节点链接、Base64 订阅或 Clash YAML。点击来源卡片的「刷新线路」可获取该源的线路并检测连通性。</p></div>
      <div className="flex flex-wrap gap-2">
      <OperationAction size="sm" variant="outline" disabled={busy} onClick={event => open({ kind: 'create', paste: true }, event.currentTarget)}>粘贴节点链接</OperationAction>
      <OperationAction ref={addButton} size="sm" disabled={busy} onClick={event => open({ kind: 'create' }, event.currentTarget)}><Plus />添加外部源</OperationAction>
      </div>
    </header>
    {!editor && error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    <QueryBoundary query={sources} isEmpty={items => !items.length} empty={<p className="rounded-xl bg-muted p-5 text-sm">暂无外部订阅源。点击「添加外部源」接入第一个上游订阅。</p>}>
      {items => <ul className="grid gap-3 lg:grid-cols-2">{items.map(source => <li key={source.id} className="min-w-0"><DetailPanel contentClassName="space-y-3 p-4">
        <div className="flex items-start justify-between gap-2">
          <div className="min-w-0"><h3 className="break-all font-semibold">{source.name}</h3><p className="break-all text-xs text-muted-foreground">{source.maskedUrl}</p></div>
          <StatusPill tone={source.enabled ? 'success' : 'muted'}>{source.enabled ? '已启用' : '已停用'}</StatusPill>
        </div>
        <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 text-sm [&>dt]:text-muted-foreground">
          <dt>最近刷新</dt><dd>{sourceStatus[source.status]}</dd>
          {source.lastAttemptAt && <><dt>最近尝试</dt><dd>{formatTime(source.lastAttemptAt)}</dd></>}
          <dt>最近成功</dt><dd>{source.lastSuccessAt ? formatTime(source.lastSuccessAt) : '尚无成功记录'}</dd>
          <dt>节点数量</dt><dd>{source.nodeCount}</dd>
          {source.status !== 'failed' && <><dt>上游订阅缓存</dt><dd>{source.usedCache ? '已使用缓存' : '未使用'}</dd></>}
        </dl>
        {source.error && <p className="break-words text-sm text-destructive">{safeMessage(source.error, '刷新失败')}</p>}
        {source.skippedCount > 0 && <p className="text-sm text-muted-foreground">已跳过 {source.skippedCount} 项 · {source.skipReasons.map(item => `${safeMessage(item.reason, '无法转换')} (${item.count})`).join('、')}</p>}
        <SourceLines source={source} busy={busy} />
        <div className="flex flex-wrap gap-1">
          <OperationAction size="sm" variant="outline" disabled={busy} onClick={event => open({ kind: 'edit', source }, event.currentTarget)}>编辑</OperationAction>
          <OperationAction size="sm" variant="ghost" disabled={busy} onClick={() => void save(() => apiService.updateSubscriptionSource(source.id, { enabled: !source.enabled }))}>{source.enabled ? '停用' : '重新启用'}</OperationAction>
          <OperationAction size="sm" variant="ghost" disabled={busy} onClick={event => open({ kind: 'delete', source }, event.currentTarget)}>删除</OperationAction>
        </div>
      </DetailPanel></li>)}</ul>}
    </QueryBoundary>
    {editor && <OperationDialog open onOpenChange={shown => { if (!shown && !busy) open(null) }} className="sm:max-w-md" onCloseAutoFocus={event => {
        event.preventDefault()
        const target = opener.current?.isConnected ? opener.current : addButton.current
        target?.focus()
      }}
        heading={editor.kind === 'create' ? (isPaste ? '粘贴节点链接' : '添加外部源') : editor.kind === 'edit' ? '编辑外部源' : '删除外部源'} description={editor.kind === 'delete' ? `删除「${editor.source.name}」后，下次生成将移除它独有的节点。` : isPaste ? '每行填写一条节点链接。编辑时留空可保留原有链接，填写后将替换整批链接。' : '上游订阅地址可能含有凭据，保存后仅显示主机名。'}>
        <form onSubmit={submit} className="space-y-4">
          {editor.kind !== 'delete' && <>
            <div className="space-y-1"><TextField label="来源名称" id="external-source-name" value={name} onChange={event => setName(event.target.value)} disabled={busy} /></div>
            {isPaste ? <fieldset disabled={busy}><SourceTextEditor value={content} onChange={setContent} onClear={() => setContent('')} /></fieldset> : <div className="space-y-1"><TextField label="上游订阅地址" id="external-source-url" type="password" autoComplete="new-password" spellCheck={false} value={url} onChange={event => setUrl(event.target.value)} disabled={busy} placeholder={editor.kind === 'edit' ? '留空保留现有地址' : 'https://'} /></div>}
          </>}
          {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
          <EditorActions onCancel={() => open(null)} cancelDisabled={busy}>
          <OperationAction type="submit" variant={editor.kind === 'delete' ? 'destructive' : 'default'} disabled={busy}>{editor.kind === 'delete' ? '确认删除' : '保存'}</OperationAction>
        </EditorActions>
        </form>
      </OperationDialog>}
  </section>
}
