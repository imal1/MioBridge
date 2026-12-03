import { OperationNotice } from '@/components/shared/OperationNotice'
import { DetailPanel } from '@/components/shared/DetailPanel'
import { TextField, ChoiceField } from '@/components/shared/EditorFields'
import { OperationAction } from '@/components/shared/OperationAction'
import { useCallback, useEffect, useRef, useState } from 'react'
import { CircleAlert, Copy, Download, Funnel, LoaderCircle, Pause, Play } from 'lucide-react'
import { Terminal, TerminalContent } from '@/components/ai-elements/terminal'
import { useSearchParams } from 'react-router-dom'
import { toast } from 'sonner'
import { apiService, type LogsResult } from '@/lib/api'
import { useClusterStatus } from '@/lib/queries'
import { copyText } from '@/lib/clipboard'
import PageHeader from '@/components/shared/PageHeader'

type LogSource = 'control' | 'agent' | 'deployment' | 'subscription'

const SOURCES: Array<{ value: LogSource; label: string }> = [
  { value: 'control', label: '控制面' }, { value: 'agent', label: 'Agent' },
  { value: 'deployment', label: '部署任务' }, { value: 'subscription', label: '订阅任务' },
]
const LEVELS = [
  { value: 'all', label: '全部级别' }, { value: 'error', label: 'ERROR' },
  { value: 'warn', label: 'WARN' }, { value: 'info', label: 'INFO' }, { value: 'debug', label: 'DEBUG' },
]
const COMPONENTS = [
  { value: '', label: '全部组件' }, { value: 'agent', label: 'Agent' }, { value: 'mihomo', label: 'mihomo' },
  { value: 'sing-box', label: 'sing-box' }, { value: 'xray', label: 'Xray' }, { value: 'v2ray', label: 'V2Ray' },
]

export function initialLogSource(params: URLSearchParams): LogSource {
  const source = params.get('source')
  if (source === 'control' || source === 'agent' || source === 'deployment' || source === 'subscription') return source
  if (params.get('task')) return 'deployment'
  if (params.get('node')) return 'agent'
  return 'control'
}

export default function LogsPage() {
  const [searchParams] = useSearchParams()
  const [logs, setLogs] = useState<LogsResult | null>(null)
  const clusterQuery = useClusterStatus()
  const nodes = clusterQuery.data?.nodes ?? []
  const [source, setSourceState] = useState<LogSource>(() => initialLogSource(searchParams))
  const [nodeId, setNodeId] = useState(searchParams.get('node') || '')
  const [component, setComponent] = useState(searchParams.get('component') || '')
  const [taskId, setTaskId] = useState(searchParams.get('taskId') || searchParams.get('task') || '')
  const [level, setLevel] = useState('all')
  const [query, setQuery] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [invalidField, setInvalidField] = useState<'node' | 'task' | null>(null)
  const [loading, setLoading] = useState(false)
  const [autoRefresh, setAutoRefresh] = useState(false)
  const initialLoad = useRef(false)

  const setSource = (value: LogSource) => { setSourceState(value); setLogs(null); setError(null); setInvalidField(null) }
  const taskRequired = source === 'deployment' || source === 'subscription'

  const loadLogs = useCallback(async (notify = true) => {
    if (source === 'agent' && !nodeId) { setInvalidField('node'); setError('Agent 日志需要先选择一个节点'); return }
    if (taskRequired && !taskId.trim()) { setInvalidField('task'); setError(`${source === 'deployment' ? '部署' : '订阅'}任务日志需要任务 ID`); return }
    setLoading(true); setError(null); setInvalidField(null)
    try {
      const result = await apiService.getLogs(source === 'agent' ? nodeId : undefined, '', level, query, {
        source, ...(component ? { component } : {}), ...(taskId.trim() ? { taskId: taskId.trim() } : {}),
      })
      if (!result.success || !result.data) throw new Error(typeof result.error === 'string' ? result.error : '读取日志失败')
      setLogs(result.data)
      if (notify) toast.success('日志已刷新', { description: `${SOURCES.find(s => s.value === source)?.label} · ${result.data.lines.length} 行` })
    } catch (cause) {
      const msg = cause instanceof Error ? cause.message : '读取日志失败'
      setError(msg); if (notify) toast.error('读取日志失败', { description: msg })
    } finally { setLoading(false) }
  }, [component, level, nodeId, query, source, taskId, taskRequired])

  useEffect(() => { if (!nodeId && nodes[0]) setNodeId(nodes[0].nodeId) }, [nodes, nodeId])
  useEffect(() => {
    if (initialLoad.current) return
    initialLoad.current = true
    if (source === 'control' || (source === 'agent' && nodeId) || taskId) void loadLogs(false)
  }, [loadLogs, nodeId, source, taskId])
  useEffect(() => {
    if (!autoRefresh) return
    const timer = window.setInterval(() => { if (document.visibilityState === 'visible') void loadLogs(false) }, 5000)
    return () => window.clearInterval(timer)
  }, [autoRefresh, loadLogs])

  const copyLogs = async () => {
    try { await copyText(logs?.lines.join('\n') || ''); toast.success('已复制当前日志结果') }
    catch { toast.error('复制失败，请手动复制') }
  }
  const exportLogs = () => {
    const blob = new Blob([logs?.lines.join('\n') || ''], { type: 'text/plain;charset=utf-8' })
    const link = document.createElement('a')
    link.href = URL.createObjectURL(blob)
    link.download = `${source}-${taskId || logs?.nodeId || 'miobridge'}-logs.txt`
    link.click(); URL.revokeObjectURL(link.href)
  }

  const sourceLabel = SOURCES.find(s => s.value === source)?.label || source
  const meta = logs
    ? `${sourceLabel} · ${logs.nodeName || logs.nodeId || '本机'} · ${logs.file || '聚合日志'} · ${logs.lines.length} 行 · ${new Date(logs.updatedAt).toLocaleString('zh-CN')}`
    : `${sourceLabel} · 等待查询`

  return (
    <>
      <PageHeader
        title="日志"
        description="控制面、Agent、部署与订阅任务日志统一查询。"
        actions={(
          <div className="flex flex-wrap gap-2">
            <OperationAction size="sm" variant="outline" aria-pressed={autoRefresh} onClick={() => setAutoRefresh(v => !v)}>
              {autoRefresh ? <Pause aria-hidden="true" /> : <Play aria-hidden="true" />}{autoRefresh ? '暂停' : '自动刷新'}
            </OperationAction>
            <OperationAction size="sm" variant="outline" onClick={copyLogs} disabled={!logs?.lines.length}><Copy aria-hidden="true" />复制</OperationAction>
            <OperationAction size="sm" variant="outline" onClick={exportLogs} disabled={!logs?.lines.length}><Download aria-hidden="true" />导出</OperationAction>
          </div>
        )}
      />

      {error && (
        <OperationNotice variant="destructive" className="mb-3" heading={<><CircleAlert aria-hidden="true" size={16} />日志读取失败</>} descriptionId="logs-error">{error}</OperationNotice>
      )}

      <DetailPanel className="mb-3" contentClassName="p-3">
          <form aria-label="日志过滤" noValidate onSubmit={event => { event.preventDefault(); void loadLogs() }} className="flex flex-wrap items-center gap-2">
            <ChoiceField hideLabel label="日志来源" value={source} onChange={event => setSource(event.target.value as LogSource)} className="w-auto max-w-full">
              {SOURCES.map(s => <option key={s.value} value={s.value}>{s.label}</option>)}
            </ChoiceField>
            {source === 'agent' && (
              <ChoiceField hideLabel label="节点" required aria-invalid={invalidField === 'node' && !nodeId} aria-describedby={invalidField === 'node' && !nodeId ? 'logs-error' : undefined}
                value={nodeId} onChange={event => setNodeId(event.target.value)} className="w-auto max-w-full">
                <option value="">选择节点</option>
                {nodes.map(n => <option key={n.nodeId} value={n.nodeId}>{n.name} · {n.location || n.nodeId}</option>)}
              </ChoiceField>
            )}
            {taskRequired && (
              <TextField hideLabel label="任务 ID" required aria-invalid={invalidField === 'task' && !taskId.trim()} aria-describedby={invalidField === 'task' && !taskId.trim() ? 'logs-error' : undefined}
                value={taskId} onChange={event => setTaskId(event.target.value)} placeholder={source === 'deployment' ? '部署 taskId' : '订阅 jobId'} autoComplete="off" className="w-full sm:w-44" />
            )}
            <ChoiceField hideLabel label="组件" value={component} onChange={event => setComponent(event.target.value)} className="w-auto max-w-full">
              {COMPONENTS.map(c => <option key={c.value} value={c.value}>{c.label}</option>)}
            </ChoiceField>
            <ChoiceField hideLabel label="日志级别" value={level} onChange={event => setLevel(event.target.value)} className="w-auto max-w-full">
              {LEVELS.map(l => <option key={l.value} value={l.value}>{l.label}</option>)}
            </ChoiceField>
            <TextField hideLabel label="关键词" value={query} onChange={event => setQuery(event.target.value)} placeholder="关键词：错误、接口路径或消息内容…" autoComplete="off" className="flex-[1_1_14rem]" />
            <OperationAction type="submit" size="sm" disabled={loading}>
              {loading ? <LoaderCircle aria-hidden="true" className="animate-spin" /> : <Funnel aria-hidden="true" />}应用过滤
            </OperationAction>
          </form>
        </DetailPanel>

      <figure aria-busy={loading} className="min-w-0 space-y-2">
        <figcaption className="break-words font-mono text-xs text-muted-foreground">{meta}</figcaption>
        <Terminal output={logs?.lines.length ? logs.lines.join('\n') : '暂无日志内容'} autoScroll={false}>
          <TerminalContent className="max-h-[56vh] overflow-auto" />
        </Terminal>
      </figure>
    </>
  )
}
