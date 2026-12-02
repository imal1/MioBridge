import { InfoCell as Cell, StatusPill } from '@/components/shared/Compact'
import { Task, TaskContent, TaskItem, TaskTrigger } from '@/components/ai-elements/task'
import { Alert, AlertTitle, AlertDescription } from '@/components/ui/alert'
import { Select } from '@/components/ui/select'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { Tabs, TabsList, TabsTrigger, TabsContent } from '@/components/ui/tabs'
import { Progress } from '@/components/ui/progress'
import { errorMessage } from '@/lib/errorMessage';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import { Plus, Search } from 'lucide-react'
import { Link, useNavigate, useParams, useSearchParams } from 'react-router-dom'
import { toast } from 'sonner'
import { apiService } from '@/lib/api'
import { streamServerEvents } from '@/lib/sse'
import {
  KERNEL_TYPES, type ComponentDeployStatus, type DeployComponent, type DeployOperation,
  type KernelDetection, type KernelType, type NodeKernelConfig, type NodeProxyConfig, type NodeStatus, type SshAuthMethod,
} from '@/lib/types'
import {
  queryKeys, useAgentAction, useClusterHealthCheck, useClusterStatus, useComponentDeployments,
  useCancelDeployment, useDeleteNode, useRetryDeployment, useStartDeployment, useUpdateNode, useUpdateNodeKernels,
} from '@/lib/queries'
import { AddNodeForm } from '@/components/cluster/AddNodeForm'
import { KernelDetectionDialog } from '@/components/cluster/KernelDetectionDialog'
import { NodeMaintenancePanel } from '@/components/cluster/NodeMaintenancePanel'
import { NodeProxyDialog } from '@/components/cluster/NodeProxyDialog'
import PageHeader from '@/components/shared/PageHeader'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'

type Filter = 'all' | 'enabled' | 'disabled' | 'undeployed'
type DetailTab = 'overview' | 'deploy' | 'agent' | 'runtime'

const KERNEL_LABEL: Record<KernelType, string> = { 'sing-box': 'sing-box', xray: 'Xray', v2ray: 'V2Ray' }
const COMPONENT_LABEL: Record<DeployComponent, string> = { agent: 'Agent', mihomo: 'mihomo', 'sing-box': 'sing-box', xray: 'Xray', v2ray: 'V2Ray' }
const DEPLOY_COMPONENTS: DeployComponent[] = ['agent', 'mihomo', 'sing-box', 'xray', 'v2ray']
const OPERATIONS: Array<{ value: DeployOperation; label: string }> = [
  { value: 'install', label: '安装 — 下载、校验、安装、配置并健康检查' },
  { value: 'reinstall', label: '重新安装 — 覆盖程序并重新校验现有配置' },
  { value: 'upgrade', label: '升级 — 使用当前默认安装来源升级' },
  { value: 'repair', label: '修复 — 修复二进制、权限、服务与健康状态' },
  { value: 'uninstall', label: '卸载 — 停止服务并按策略保留数据' },
]
const STEP_LABELS: Record<string, string> = {
  queued: '排队', prechecking: '预检', downloading: '下载', verifying_package: '校验包', installing: '安装',
  configuring: '配置', restarting: '重启', postchecking: '健康检查', done: '完成',
}
const DETAIL_TABS: Array<{ key: DetailTab; label: string }> = [
  { key: 'overview', label: '概览' }, { key: 'deploy', label: '部署' }, { key: 'agent', label: 'Agent' }, { key: 'runtime', label: '运行时' },
]



const CERT_VERIFY_LABEL = { strict: '严格校验', insecure: '跳过校验' } as const
/** 概览里的一行摘要：只列出用户显式设置的项，未设置即「沿用内核上报值」。 */
function proxySummary(proxy: NodeProxyConfig | undefined) {
  if (!proxy) return '沿用内核上报值'
  return [
    proxy.displayName ? `名称 ${proxy.displayName}` : '',
    proxy.server ? `域名 ${proxy.server}` : '',
    proxy.sni ? `SNI ${proxy.sni}` : '',
    proxy.certVerify ? CERT_VERIFY_LABEL[proxy.certVerify] : '',
    proxy.protocols?.length ? `仅 ${proxy.protocols.join('/')}` : '',
  ].filter(Boolean).join(' · ') || '沿用内核上报值'
}

function installed(node: NodeStatus, component: DeployComponent) {
  if (component === 'agent') return Boolean(node.agent?.deployed)
  if (component === 'mihomo') return Boolean(node.mihomoAvailable)
  return Boolean(node.kernels.find(k => k.type === component)?.detected)
}

function agentTone(node: NodeStatus): 'success' | 'warning' | 'danger' | 'muted' {
  if (node.health === 'fluctuating') return 'warning'
  if (node.health === 'abnormal' || node.health === 'offline') return 'danger'
  if (node.online) return 'success'
  if (node.agent?.deployed) return 'danger'
  return 'muted'
}
function agentLabel(node: NodeStatus) {
  if (node.health) return { online: '在线', fluctuating: '波动', abnormal: '异常', offline: '离线' }[node.health]
  if (node.online) return '在线'
  if (node.agent?.deployed) return '心跳中断'
  return '未安装'
}

interface DeploymentEvent { eventId: string; taskId: string; step: string; status: string; message: string; progress: number; timestamp: string }
const TIMELINE_KEY = 'miobridge:deployment-events'
function readTimeline(): Record<string, DeploymentEvent[]> {
  try { const raw = window.sessionStorage.getItem(TIMELINE_KEY); const p = raw ? JSON.parse(raw) : null; return p && typeof p === 'object' ? p : {} } catch { return {} }
}

export default function NodesPage() {
  const [params, setParams] = useSearchParams()
  const { nodeId } = useParams()
  const navigate = useNavigate()
  const selId = nodeId ?? params.get('node')
  const tab = params.get('tab')
  const detailTab = DETAIL_TABS.find(item => item.key === tab)?.key ?? 'overview'
  const setDetailTab = (value: DetailTab) => {
    const next = new URLSearchParams(params)
    next.set('tab', value)
    setParams(next, { replace: true })
  }
  const queryClient = useQueryClient()
  const pollOptions = { refetchInterval: 4000, refetchIntervalInBackground: false } as const
  const clusterQuery = useClusterStatus(pollOptions)
  const deploymentsQuery = useComponentDeployments(undefined, pollOptions)
  const cluster = clusterQuery.data ?? null
  const tasks = deploymentsQuery.data ?? {}

  const updateNode = useUpdateNode()
  const deleteNode = useDeleteNode()
  const agentAction = useAgentAction()
  const healthCheck = useClusterHealthCheck()
  const updateNodeKernels = useUpdateNodeKernels()
  const startDeployment = useStartDeployment()
  const retryDeployment = useRetryDeployment()
  const cancelDeployment = useCancelDeployment()

  const allNodes = useMemo(() => cluster?.nodes || [], [cluster?.nodes])
  const [query, setQuery] = useState('')
  const [filter, setFilter] = useState<Filter>('all')
  const [addOpen, setAddOpen] = useState(params.get('intent') === 'add')
  const [busy, setBusy] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)

  const nodes = useMemo(() => allNodes.filter(node => {
    if (filter === 'enabled' && node.enabled === false) return false
    if (filter === 'disabled' && node.enabled !== false) return false
    if (filter === 'undeployed' && node.agent?.deployed) return false
    const needle = query.trim().toLowerCase()
    return !needle || [node.name, node.host, node.location, node.nodeId].some(v => v?.toLowerCase().includes(needle))
  }), [allNodes, filter, query])

  const sel = selId ? allNodes.find(n => n.nodeId === selId) ?? null : null

  // ---- edit profile dialog ----
  const [editing, setEditing] = useState<NodeStatus | null>(null)
  const [draft, setDraft] = useState({ name: '', host: '', location: '', sshUser: 'root', sshPort: '22', sshAuthMethod: 'password' as SshAuthMethod, sshCredential: '' })
  const openEdit = (node: NodeStatus) => {
    setEditing(node)
    setDraft({ name: node.name, host: node.host || '', location: node.location, sshUser: node.sshUser || 'root', sshPort: String(node.sshPort ?? 22), sshAuthMethod: node.sshAuthMethod ?? 'password', sshCredential: '' })
  }
  const saveEdit = async () => {
    if (!editing) return
    setBusy(editing.nodeId); setError(null)
    try {
      const { sshPort, sshAuthMethod, sshCredential, ...rest } = draft
      const isLocal = editing.nodeId === 'local'
      const response = await updateNode.mutateAsync({
        nodeId: editing.nodeId,
        patch: {
          ...rest,
          ...(!isLocal ? { sshPort: Number(sshPort) || 22 } : {}),
          ...(sshCredential ? sshAuthMethod === 'password' ? { sshAuthMethod, sshPassword: sshCredential } : { sshAuthMethod, sshPrivateKey: sshCredential } : {}),
        },
      })
      if (!response.success) throw new Error(errorMessage(response.error, '服务器更新失败'))
      setEditing(null); toast.success('服务器档案已更新')
    } catch (caught) { setError(caught instanceof Error ? caught.message : '服务器更新失败') }
    finally { setBusy(null) }
  }

  // ---- subscription endpoint dialog ----
  const [proxyNode, setProxyNode] = useState<NodeStatus | null>(null)
  const [proxyError, setProxyError] = useState<string | null>(null)
  const saveProxy = async (proxy: NodeProxyConfig | null) => {
    if (!proxyNode) return
    setBusy(`${proxyNode.nodeId}:proxy`); setProxyError(null)
    try {
      const response = await updateNode.mutateAsync({ nodeId: proxyNode.nodeId, patch: { proxy } })
      if (!response.success) throw new Error(response.error || '出口设置保存失败')
      setProxyNode(null); toast.success('订阅出口设置已保存', { description: '下一次订阅更新时生效' })
    } catch (caught) { setProxyError(caught instanceof Error ? caught.message : '出口设置保存失败') }
    finally { setBusy(null) }
  }

  const toggleEnabled = async (node: NodeStatus) => {
    setBusy(node.nodeId); setError(null)
    try {
      const response = await updateNode.mutateAsync({ nodeId: node.nodeId, patch: { enabled: node.enabled === false } })
      if (!response.success) throw new Error(errorMessage(response.error, '服务器状态更新失败'))
      toast.success(node.enabled === false ? '服务器已启用纳管' : '服务器已暂停纳管')
    } catch (caught) { setError(caught instanceof Error ? caught.message : '服务器状态更新失败') }
    finally { setBusy(null) }
  }

  const [removal, setRemoval] = useState<{ node: NodeStatus; force: boolean } | null>(null)
  const remove = async () => {
    if (!removal) return
    const { node, force } = removal
    setBusy(node.nodeId); setError(null)
    try {
      const result = await deleteNode.mutateAsync({ nodeId: node.nodeId, force })
      if (!result.success && !force && errorMessage(result.error).includes('仍安装 Agent')) {
        setRemoval({ node, force: true })
        return
      }
      if (!result.success) throw new Error(errorMessage(result.error, '删除失败'))
      navigate('/nodes'); toast.success('服务器档案已删除')
    } catch (caught) { setError(caught instanceof Error ? caught.message : '服务器删除失败') }
    finally { setBusy(null) }
    setRemoval(null)
  }

  // ---- agent lifecycle ----
  const runAgent = async (node: NodeStatus, action: 'start' | 'stop' | 'restart' | 'health') => {
    setBusy(`${node.nodeId}:${action}`); setError(null)
    try {
      const response = action === 'health' ? await healthCheck.mutateAsync(node.nodeId) : await agentAction.mutateAsync({ nodeId: node.nodeId, action })
      if (!response.success) throw new Error(errorMessage(response.error, `${action} 失败`))
      toast.success(action === 'health' ? '健康检查完成' : 'Agent 维护操作完成', { description: node.name })
    } catch (caught) { setError(caught instanceof Error ? caught.message : 'Agent 操作失败') }
    finally { setBusy(null) }
  }

  // ---- runtime detection / adoption / monitor editor ----
  const [detections, setDetections] = useState<KernelDetection[]>([])
  const [editorOpen, setEditorOpen] = useState(false)
  const detect = useCallback(async (targetId?: string) => {
    const id = targetId ?? selId
    if (!id) return
    setBusy(`${id}:detect`); setError(null)
    try { setDetections(await apiService.detectKernels({ nodeId: id })) }
    catch (caught) { setError(caught instanceof Error ? caught.message : '运行时检测失败') }
    finally { setBusy(null) }
  }, [selId])

  useEffect(() => { setDetections([]) }, [selId])
  useEffect(() => { if (sel?.nodeId && sel.agent?.deployed && detailTab === 'runtime') detect(sel.nodeId).catch(() => {}) }, [detect, sel?.nodeId, sel?.agent?.deployed, detailTab])

  const redetectAndAdopt = useCallback(async () => {
    if (!sel) return
    setBusy(`${sel.nodeId}:redetect`); setError(null)
    try {
      const fresh = await apiService.detectKernels({ nodeId: sel.nodeId })
      setDetections(fresh)
      const monitored = new Map(sel.configuredKernels.map(i => [i.type, i]))
      const adopted = fresh.filter(i => i.installed && !monitored.has(i.type))
      if (adopted.length === 0) { toast.info('未检测到新安装的协议核心'); return }
      const kernels = [...monitored.values(), ...adopted.map(i => ({ type: i.type, ...(i.defaultConfigPath ? { configPath: i.defaultConfigPath } : {}) }))]
      const result = await updateNodeKernels.mutateAsync({ nodeId: sel.nodeId, kernels })
      if (!result.success) throw new Error(errorMessage(result.error, '纳管失败'))
      toast.success(`已纳管：${adopted.map(i => KERNEL_LABEL[i.type]).join('、')}`)
    } catch (caught) { setError(caught instanceof Error ? caught.message : '再次检测失败') }
    finally { setBusy(null) }
  }, [sel, updateNodeKernels])

  const saveMonitoring = useCallback(async (kernels: NodeKernelConfig[]) => {
    if (!sel) return
    setBusy(`${sel.nodeId}:monitoring`); setError(null)
    try {
      const result = await updateNodeKernels.mutateAsync({ nodeId: sel.nodeId, kernels })
      if (!result.success) throw new Error(errorMessage(result.error, '监控配置保存失败'))
      setEditorOpen(false); toast.success('监控配置已写入远端并通过 Agent 验证')
      await detect(sel.nodeId)
    } catch (caught) { setError(caught instanceof Error ? caught.message : '监控配置保存失败') }
    finally { setBusy(null) }
  }, [detect, sel, updateNodeKernels])

  // ---- deploy tab ----
  const [deployComponent, setDeployComponent] = useState<DeployComponent>('agent')
  const [operation, setOperation] = useState<DeployOperation>('install')
  const availableOperations = OPERATIONS.filter(item => sel && installed(sel, deployComponent) ? item.value !== 'install' : item.value === 'install')
  useEffect(() => {
    const nextInstalled = sel && installed(sel, deployComponent)
    setOperation(current => nextInstalled ? (current === 'install' ? 'upgrade' : current) : 'install')
  }, [sel, deployComponent])
  const [blocked, setBlocked] = useState<Record<string, string[]>>({})
  const preflight = useCallback(async () => {
    if (!sel) return
    setBusy(`${sel.nodeId}:preflight`); setError(null)
    try {
      const response = await apiService.preflightDeployment(sel.nodeId, deployComponent, operation)
      if (!response.success) throw new Error(errorMessage(response.error, 'SSH 预检失败'))
      const failed = response.data?.checks.filter(c => !c.ok) ?? []
      setBlocked(prev => ({ ...prev, [`${sel.nodeId}:${deployComponent}:${operation}`]: failed.map(f => f.label) }))
      if (failed.length) toast.warning('预检完成，存在阻断项', { description: failed.map(f => f.label).join('、') })
      else toast.success(sel.nodeId === 'local' ? '本机预检通过' : 'SSH 预检通过', { description: `${response.data?.architecture || '未知架构'} · systemd 可用` })
    } catch (caught) { setError(caught instanceof Error ? caught.message : 'SSH 预检失败') }
    finally { setBusy(null) }
  }, [sel, deployComponent, operation])

  const submitDeploy = useCallback(async () => {
    if (!sel) return
    const block = blocked[`${sel.nodeId}:${deployComponent}:${operation}`] ?? []
    if (block.length) { setError(`SSH 预检存在阻断项，请先修复：${block.join('、')}`); return }
    setBusy(`${sel.nodeId}:deploy`); setError(null)
    try {
      const checked = await apiService.preflightDeployment(sel.nodeId, deployComponent, operation)
      if (!checked.success) throw new Error(errorMessage(checked.error, '预检失败'))
      const failed = checked.data?.checks.filter(check => !check.ok) ?? []
      if (failed.length) throw new Error(`预检未通过：${failed.map(check => check.label).join('、')}`)
      const response = await startDeployment.mutateAsync({ nodeId: sel.nodeId, component: deployComponent, operation, options: { preserveConfig: true, preserveData: true } })
      if (!response.success) throw new Error(errorMessage(response.error, '创建部署任务失败'))
      toast.success('部署任务已进入队列', { description: `${sel.name} · ${deployComponent}` })
    } catch (caught) { const m = caught instanceof Error ? caught.message : '创建部署任务失败'; setError(m); toast.error('部署任务创建失败', { description: m }) }
    finally { setBusy(null) }
  }, [sel, blocked, deployComponent, operation, startDeployment])

  // ---- deploy tasks + SSE ----
  const taskList = useMemo(() => Object.values(tasks).filter(task => !selId || task.nodeId === selId).sort((a, b) => b.startedAt - a.startedAt), [tasks, selId])
  const activeTasks = useMemo(() => taskList.filter(t => t.status === 'running' || t.status === 'pending'), [taskList])
  const timelineRef = useRef(readTimeline())
  const refresh = useCallback(async () => {
    await Promise.all([
      queryClient.invalidateQueries({ queryKey: queryKeys.clusterStatus }),
      queryClient.invalidateQueries({ queryKey: queryKeys.componentDeployments() }),
    ])
  }, [queryClient])
  useEffect(() => {
    const controllers = activeTasks.map(task => {
      const controller = new AbortController()
      const lastEventId = timelineRef.current[task.taskId]?.at(-1)?.eventId
      streamServerEvents(`/api/deployments/${encodeURIComponent(task.taskId)}/events`, {
        ...(lastEventId ? { lastEventId } : {}), signal: controller.signal,
        onMessage: message => {
          if (message.event !== 'progress') return
          try {
            const ev = JSON.parse(message.data) as DeploymentEvent
            const known = timelineRef.current[task.taskId] ?? []
            if (!known.some(k => k.eventId === ev.eventId)) {
              timelineRef.current = { ...timelineRef.current, [task.taskId]: [...known, ev] }
              try { window.sessionStorage.setItem(TIMELINE_KEY, JSON.stringify(timelineRef.current)) } catch { /* noop */ }
            }
          } catch { /* ignore */ }
          refresh().catch(() => {})
        },
      }).catch(() => {})
      return controller
    })
    return () => controllers.forEach(c => c.abort())
  }, [activeTasks.map(t => t.taskId).join(','), refresh])

  const retryTask = async (task: ComponentDeployStatus) => {
    try { const r = await retryDeployment.mutateAsync(task.taskId); if (!r.success) throw new Error(errorMessage(r.error, '无法重试该任务')); toast.success('已按原始输入创建重试任务') }
    catch (caught) { toast.error('重试失败', { description: caught instanceof Error ? caught.message : '无法重试该任务' }) }
  }
  const cancelTask = async (task: ComponentDeployStatus) => {
    try { const r = await cancelDeployment.mutateAsync(task.taskId); if (!r.success) throw new Error(errorMessage(r.error, '任务已进入不可取消阶段')); toast.success('任务已取消') }
    catch (caught) { toast.error('取消失败', { description: caught instanceof Error ? caught.message : '任务已进入不可取消阶段' }) }
  }

  const completeAdd = useCallback(async (nodeId?: string) => {
    setAddOpen(false)
    await clusterQuery.refetch()
    toast.success('服务器档案已保存')
    navigate(nodeId ? '/nodes/' + encodeURIComponent(nodeId) + '?tab=deploy' : '/nodes')
  }, [navigate, clusterQuery])

  const block = sel ? blocked[`${sel.nodeId}:${deployComponent}:${operation}`] ?? [] : []

  return (
    <>
      <PageHeader
        title={selId ? sel?.name ?? "服务器详情" : "服务器"}
        description={selId ? (sel?.nodeId === "local" ? "本机直接执行" : sel && `${sel.sshUser || "root"}@${sel.host}:${sel.sshPort || 22}`) : "选择服务器查看部署、Agent 和运行时。"}
        actions={selId ? <Button asChild size="sm" variant="outline"><Link to="/nodes">返回服务器列表</Link></Button> : <Button size="sm" onClick={() => setAddOpen(true)}><Plus />添加服务器</Button>}
      />
      {error && <Alert variant="destructive" className="mb-3">
        <AlertTitle>服务器操作失败</AlertTitle><AlertDescription>{error}</AlertDescription>
        {sel && /SSH|凭据/.test(error) && <Button variant="outline" onClick={() => openEdit(sel)}>补充 SSH 凭据</Button>}
      </Alert>}
      {!selId && <>
      <div className="mb-3 flex flex-wrap gap-2">
        <div className="relative max-w-sm flex-1">
          <Search className="pointer-events-none absolute left-3 top-3 size-4 text-muted-foreground" />
          <Input aria-label="搜索服务器" className="pl-9" value={query} onChange={e => setQuery(e.target.value)} placeholder="搜索名称、主机、地域…" />
        </div>
        <Select aria-label="筛选服务器" className="w-auto" value={filter} onChange={e => setFilter(e.target.value as Filter)}>
          <option value="all">全部服务器</option><option value="enabled">已启用</option><option value="disabled">已暂停</option><option value="undeployed">Agent 未安装</option>
        </Select>
      </div>
        <Table className="min-w-[420px]" aria-label="服务器列表">
          <TableHeader><TableRow>
            <TableHead>服务器</TableHead><TableHead>Agent</TableHead><TableHead>内核</TableHead><TableHead className="text-right">延迟</TableHead>
          </TableRow></TableHeader>
          <TableBody>
            {nodes.map(node => <TableRow key={node.nodeId} className="border-t">
              <TableCell>
                <Button asChild variant="link" className="h-auto p-0"><Link to={`/nodes/${encodeURIComponent(node.nodeId)}${tab ? `?tab=${encodeURIComponent(tab)}` : ""}`}>{node.name}</Link></Button>
                <p className="text-xs text-muted-foreground">{node.host || '本机'} · {node.location}</p>
              </TableCell>
              <TableCell><StatusPill tone={agentTone(node)}>{agentLabel(node)}</StatusPill></TableCell>
              <TableCell>{node.configuredKernels.map(k => KERNEL_LABEL[k.type]).join(' · ') || '无'}</TableCell>
              <TableCell className="text-right">{node.latency ? `${node.latency}ms` : '—'}</TableCell>
            </TableRow>)}
            {!nodes.length && <TableRow><TableCell colSpan={4} className="p-6 text-center text-muted-foreground">
              {clusterQuery.isPending ? '正在加载服务器…' : clusterQuery.isError ? <Alert variant="destructive">服务器加载失败 <Button size="sm" variant="outline" onClick={() => void clusterQuery.refetch()}>重试</Button></Alert> : '没有匹配的服务器。'}
            </TableCell></TableRow>}
          </TableBody>
        </Table>
      </>}
      {selId && !sel && <Alert role="status">{clusterQuery.isPending ? '正在加载服务器…' : clusterQuery.isError ? <>服务器加载失败 <Button variant="outline" onClick={() => void clusterQuery.refetch()}>重试</Button></> : '未找到服务器。'}</Alert>}

        {/* detail panel */}
        {sel ? (
          <div className="mb-card min-w-0 overflow-hidden">
            <Tabs className="p-4" value={detailTab} onValueChange={value => setDetailTab(value as DetailTab)}>
              <TabsList aria-label="服务器详情">{DETAIL_TABS.map(t => <TabsTrigger key={t.key} value={t.key}>{t.label}</TabsTrigger>)}</TabsList>
              <TabsContent value="overview">
                  <div className="grid gap-2" style={{ gridTemplateColumns: '1fr 1fr' }}>
                    <Cell label="纳管状态">{sel.enabled === false ? '已暂停' : '纳管中'}</Cell>
                    <Cell label="地域标签">{sel.location}</Cell>
                    <div style={{ gridColumn: 'span 2', padding: '9px 12px', borderRadius: 10, background: 'var(--card2)' }}>
                      <p style={{ margin: 0, fontSize: 10.5, color: 'var(--muted-foreground)' }}>已配置核心</p>
                      <p style={{ margin: '2px 0 0', fontSize: 12.5, fontWeight: 600 }}>{sel.configuredKernels.map(k => KERNEL_LABEL[k.type]).join(' · ') || '无'}</p>
                    </div>
                    <div style={{ gridColumn: 'span 2', padding: '9px 12px', borderRadius: 10, background: 'var(--card2)' }}>
                      <p style={{ margin: 0, fontSize: 10.5, color: 'var(--muted-foreground)' }}>订阅出口</p>
                      <p style={{ margin: '2px 0 0', fontSize: 12.5, fontWeight: 600, wordBreak: 'break-all' }}>{proxySummary(sel.proxy)}</p>
                    </div>
                  </div>
                  <div className="mt-3 flex flex-wrap gap-1.5">
                    <Button variant="outline" size="sm" onClick={() => openEdit(sel)}>编辑档案</Button>
                    <Button variant="outline" size="sm" onClick={() => { setProxyError(null); setProxyNode(sel) }}>订阅出口</Button>
                    <Button variant="outline" size="sm" disabled={busy === sel.nodeId} onClick={() => toggleEnabled(sel)}>{sel.enabled === false ? '启用纳管' : '暂停纳管'}</Button>
                    {sel.nodeId !== 'local' ? <Button variant="destructive" size="sm" disabled={busy === sel.nodeId} onClick={() => setRemoval({ node: sel, force: false })}>删除</Button> : null}
                  </div>
              </TabsContent>
              <TabsContent value="deploy">
                  <p style={{ margin: '0 0 8px', fontSize: 11, fontWeight: 700, letterSpacing: '.05em', color: 'var(--muted-foreground)' }}>组件</p>
                  <div className="flex flex-wrap gap-1.5">
                    {DEPLOY_COMPONENTS.filter(c => c !== 'mihomo' || sel.nodeId === 'local').map(c => <Button key={c} size="sm" variant={deployComponent === c ? 'default' : 'outline'} aria-pressed={deployComponent === c} onClick={() => setDeployComponent(c)}>{COMPONENT_LABEL[c]}</Button>)}
                  </div>
                  <p style={{ margin: '12px 0 6px', fontSize: 11, fontWeight: 700, letterSpacing: '.05em', color: 'var(--muted-foreground)' }}>操作</p>
                  <Select aria-label="部署操作" value={operation} onChange={e => setOperation(e.target.value as DeployOperation)}>
                    {availableOperations.map(o => <option key={o.value} value={o.value}>{o.label}</option>)}
                  </Select>
                  <div style={{ marginTop: 10, padding: '9px 12px', borderRadius: 10, background: 'var(--card2)', fontSize: 11.5, color: 'var(--muted-foreground)' }}>
                    任务边界：{sel.name} · {COMPONENT_LABEL[deployComponent]} · 同服务器同组件互斥。{installed(sel, deployComponent) ? '当前已安装。' : '当前未安装。'}
                  </div>
                  {block.length ? <Alert variant="destructive" className="mt-2">预检阻断项：{block.join('、')}。修复后重新预检。</Alert> : null}
                  <div className="mt-3 flex gap-1.5">
                    <Button variant="outline" size="sm" disabled={busy === `${sel.nodeId}:preflight`} onClick={preflight}>{busy === `${sel.nodeId}:preflight` ? '预检中…' : sel.nodeId === 'local' ? '本机预检' : 'SSH 预检'}</Button>
                    <Button size="sm" disabled={busy === `${sel.nodeId}:deploy` || block.length > 0} onClick={submitDeploy}>创建部署任务</Button>
                  </div>
              </TabsContent>
              <TabsContent value="agent">
                  <div className="grid gap-2" style={{ gridTemplateColumns: '1fr 1fr' }}>
                    <Cell label="版本"><span className="signal-mono">{sel.agent?.version || '—'}</span></Cell>
                    <Cell label="监听端口"><span className="signal-mono">{sel.agent?.deployed ? sel.agent?.port || 3001 : '—'}</span></Cell>
                    <Cell label="心跳延迟"><span className="signal-mono">{sel.latency ? `${sel.latency}ms` : '—'}</span></Cell>
                    <Cell label="运行时间"><span className="signal-mono">{sel.uptime ? `${Math.floor(sel.uptime / 60)}m` : '—'}</span></Cell>
                    <div style={{ gridColumn: 'span 2', padding: '9px 12px', borderRadius: 10, background: 'var(--card2)' }}>
                      <p style={{ margin: 0, fontSize: 10.5, color: 'var(--muted-foreground)' }}>{(sel.health ? sel.health === 'online' : sel.online) && !sel.error && sel.lastError ? '历史错误（当前已恢复）' : '最近错误'}</p>
                      <p style={{ margin: '2px 0 0', fontSize: 12, wordBreak: 'break-all' }}>{sel.lastError || sel.error || '无'}</p>
                      {sel.lastErrorAt ? <time aria-label="最近异常时间" dateTime={sel.lastErrorAt} style={{ fontSize: 10.5, color: 'var(--muted-foreground)' }}>{new Date(sel.lastErrorAt).toLocaleString()}</time> : null}
                    </div>
                  </div>
                  <div className="mt-3 flex flex-wrap gap-1.5">
                    {sel.agent?.deployed && sel.agent?.status !== 'running' ? <Button variant="outline" size="sm" disabled={busy !== null} onClick={() => runAgent(sel, 'start')}>启动</Button> : null}
                    {sel.agent?.status === 'running' ? <Button variant="outline" size="sm" disabled={busy !== null} onClick={() => runAgent(sel, 'stop')}>停止</Button> : null}
                    {sel.agent?.deployed ? <Button variant="outline" size="sm" disabled={busy !== null} onClick={() => runAgent(sel, 'restart')}>重启</Button> : null}
                    {sel.agent?.deployed ? <Button variant="outline" size="sm" disabled={busy !== null} onClick={() => runAgent(sel, 'health')}>健康检查</Button> : null}
                    <Button asChild size="sm" variant="outline"><Link to={`/logs?node=${encodeURIComponent(sel.nodeId)}`}>查看日志</Link></Button>
                  </div>
                  {sel.agent?.deployed ? <NodeMaintenancePanel key={sel.nodeId} nodeId={sel.nodeId} runtimeUser={sel.agent.runtimeUser || sel.sshUser} serviceMode={sel.agent.serviceMode} /> : null}
              </TabsContent>
              <TabsContent value="runtime">
                  <div className="flex flex-col gap-2">
                    {sel.nodeId === 'local' && <RuntimeRow name="mihomo" tone={sel.mihomoAvailable ? 'success' : 'muted'} status={sel.mihomoAvailable ? '可用' : '未安装'} path={sel.mihomoAvailable ? 'CLI 转换器' : '—'} detail={`v${sel.mihomoVersion || '版本未知'}`} />}
                    {KERNEL_TYPES.map(type => {
                      const runtime = sel.kernels.find(k => k.type === type)
                      const detected = detections.find(d => d.type === type)
                      const monitored = sel.configuredKernels.some(k => k.type === type)
                      const isInstalled = Boolean(detected?.installed || runtime?.detected)
                      const tone: 'success' | 'warning' | 'muted' = monitored ? (runtime?.accessible ? 'success' : 'warning') : isInstalled ? 'warning' : 'muted'
                      const status = monitored ? '已监控' : isInstalled ? '未监控' : '未安装'
                      const path = sel.configuredKernels.find(k => k.type === type)?.configPath || detected?.defaultConfigPath || runtime?.binaryPath || '—'
                      const detail = monitored ? `${runtime?.accessible ? '可读' : runtime?.error || '状态未知'} · ${runtime?.nodesCount ?? 0} 个来源` : isInstalled ? '已安装 · 未写入 Agent 配置' : '通过部署标签页安装后自动纳管'
                      return <RuntimeRow key={type} name={KERNEL_LABEL[type]} tone={tone} status={status} path={path} detail={detail} />
                    })}
                  </div>
                  <div className="mt-3 flex gap-1.5">
                    <Button variant="outline" size="sm" disabled={busy !== null || !sel.agent?.deployed} onClick={redetectAndAdopt}>重新检测</Button>
                    <Button variant="outline" size="sm" disabled={!sel.agent?.deployed || detections.length === 0} onClick={() => setEditorOpen(true)}>编辑监控范围</Button>
                  </div>
              </TabsContent>
            </Tabs>
          </div>
        ) : null}

      {/* 部署任务 */}
      {detailTab === "deploy" && <section className="mb-card mt-[14px] overflow-hidden">
        <div className="flex items-center justify-between px-[18px] pb-2 pt-3">
          <h2 style={{ margin: 0, fontSize: 14.5, fontWeight: 700 }}>部署任务</h2>
          <span style={{ fontSize: 11.5, color: 'var(--muted-foreground)' }}>{activeTasks.length} 个执行中 · SSE 实时更新</span>
        </div>
        <Table aria-label="部署任务" className="min-w-[480px]">
          <TableHeader><TableRow><TableHead>任务步骤</TableHead><TableHead>状态</TableHead><TableHead className="text-right">操作</TableHead></TableRow></TableHeader>
          <TableBody>
            {taskList.map(task => {
              const node = allNodes.find(n => n.nodeId === task.nodeId)
              const tone = task.status === 'success' ? 'success' : task.status === 'error' ? 'danger' : task.status === 'cancelled' ? 'muted' : 'warning'
              const statusText = task.status === 'success' ? '成功' : task.status === 'error' ? '失败' : task.status === 'cancelled' ? '已取消' : task.status === 'pending' ? '排队中' : '执行中'
              const cancellable = task.status === 'pending' || (task.status === 'running' && task.step === 'prechecking')
              return <TableRow key={task.taskId} className="border-t">
                <TableCell>
                  <Task defaultOpen={false}>
                    <TaskTrigger title={`${node?.name || task.nodeId} · ${task.component}`} />
                    <TaskContent>
                      <TaskItem>{task.operation} · {new Date(task.startedAt).toLocaleTimeString('zh-CN')}</TaskItem>
                      {(timelineRef.current[task.taskId] ?? []).map(event => <TaskItem key={event.eventId}>{STEP_LABELS[event.step] || event.step} · {event.message}</TaskItem>)}
                    </TaskContent>
                  </Task>
                  <p className="text-xs text-muted-foreground">{STEP_LABELS[task.step] || task.step} · {task.message}</p>
                  <Progress aria-label="部署进度" value={task.progress} className="mt-2" />
                </TableCell>
                <TableCell><StatusPill tone={tone}>{statusText}</StatusPill></TableCell>
                <TableCell><div className="flex flex-wrap justify-end gap-1">
                  {cancellable && <Button variant="outline" size="sm" onClick={() => cancelTask(task)}>取消</Button>}
                  {(task.status === 'error' || task.status === 'cancelled') && <Button variant="outline" size="sm" onClick={() => retryTask(task)}>重试</Button>}
                  <Button asChild variant="outline" size="sm"><Link to={`/logs?node=${encodeURIComponent(task.nodeId)}&task=${encodeURIComponent(task.taskId)}`}>日志</Link></Button>
                </div></TableCell>
              </TableRow>
            })}
            {!taskList.length && <TableRow><TableCell colSpan={3} className="p-6 text-center text-muted-foreground">
              {deploymentsQuery.isPending ? '正在加载部署任务…' : deploymentsQuery.isError ? <Alert variant="destructive">部署任务加载失败 <Button size="sm" variant="outline" onClick={() => void deploymentsQuery.refetch()}>重试</Button></Alert> : '暂无部署任务。任务创建后会持久化并在刷新后恢复。'}
            </TableCell></TableRow>}
          </TableBody>
        </Table>
      </section>}

      <Dialog open={Boolean(removal)} onOpenChange={open => { if (!open && !busy) setRemoval(null) }}>
        <DialogContent><DialogHeader>
          <DialogTitle>{removal?.force ? '强制删除服务器档案？' : '删除服务器档案？'}</DialogTitle>
          <DialogDescription>{removal?.node.name} · {removal?.force ? '服务器仍标记为已安装 Agent。若已失联，可仅删除控制面档案，远端文件将保留。' : '此操作会删除控制面档案和 SSH 凭据。'}</DialogDescription>
        </DialogHeader><DialogFooter>
          <Button size="sm" variant="outline" disabled={Boolean(busy)} onClick={() => setRemoval(null)}>取消</Button>
          <Button size="sm" variant="destructive" disabled={Boolean(busy)} onClick={remove}>{removal?.force ? '强制删除' : '确认删除'}</Button>
        </DialogFooter></DialogContent>
      </Dialog>

      {/* edit profile dialog */}
      <Dialog open={Boolean(editing)} onOpenChange={open => { if (!open) setEditing(null) }}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>编辑服务器档案</DialogTitle>
            <DialogDescription>{editing?.nodeId === 'local' ? '本机固定通过回环地址直接执行。' : '修改主机会清除已确认的 host key，下次部署前需要重新预检。'}</DialogDescription>
          </DialogHeader>
          <div className="grid gap-4 py-4">
            <div className="grid gap-2"><Label htmlFor="edit-name">名称</Label><Input id="edit-name" value={draft.name} onChange={e => setDraft(p => ({ ...p, name: e.target.value }))} /></div>
            <div className="grid gap-2"><Label htmlFor="edit-host">主机</Label><Input id="edit-host" value={draft.host} disabled={editing?.nodeId === 'local'} onChange={e => setDraft(p => ({ ...p, host: e.target.value }))} /></div>
            <div className="grid gap-2"><Label htmlFor="edit-location">地域标签</Label><Input id="edit-location" value={draft.location} onChange={e => setDraft(p => ({ ...p, location: e.target.value }))} /></div>
            <div className="grid gap-2 sm:grid-cols-2">
              <div className="grid gap-2"><Label htmlFor="edit-ssh-user">用户名</Label><Input id="edit-ssh-user" value={draft.sshUser} onChange={e => setDraft(p => ({ ...p, sshUser: e.target.value }))} /></div>
              {editing?.nodeId !== 'local' ? <div className="grid gap-2"><Label htmlFor="edit-ssh-port">SSH 端口</Label><Input id="edit-ssh-port" inputMode="numeric" value={draft.sshPort} onChange={e => setDraft(p => ({ ...p, sshPort: e.target.value }))} /></div> : null}
            </div>
            {editing?.nodeId !== 'local' ? (
              <div className="grid gap-2">
                <span className="text-sm font-medium">认证方式</span>
                <div className="flex gap-2">
                  {(['password', 'privateKey'] as const).map(method => (
                    <Button key={method} type="button" size="sm" variant={draft.sshAuthMethod === method ? 'default' : 'outline'} aria-pressed={draft.sshAuthMethod === method} onClick={() => setDraft(p => ({ ...p, sshAuthMethod: method, sshCredential: '' }))}>{method === 'password' ? '密码' : '私钥'}</Button>
                  ))}
                </div>
              </div>
            ) : null}
            <div className="grid gap-2">
              <Label htmlFor="edit-ssh-credential">{editing?.nodeId !== 'local' && draft.sshAuthMethod === 'privateKey' ? '私钥' : '密码'}</Label>
              <Input id="edit-ssh-credential" type="password" autoComplete="new-password" value={draft.sshCredential} onChange={e => setDraft(p => ({ ...p, sshCredential: e.target.value }))} placeholder={draft.sshUser.trim() === 'root' ? '留空保留专用密钥；补充凭据后重新安装主控公钥' : '留空保留现有凭据；普通用户凭据默认保存'} />
            </div>
          </div>
          <DialogFooter>
            <Button variant="outline" onClick={() => setEditing(null)}>取消</Button>
            <Button onClick={saveEdit} disabled={Boolean(busy)}>保存档案</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      {proxyNode ? (
        <NodeProxyDialog open key={proxyNode.nodeId} nodeName={proxyNode.name} host={proxyNode.nodeId === 'local' ? undefined : proxyNode.host} proxy={proxyNode.proxy} submitting={busy === `${proxyNode.nodeId}:proxy`} error={proxyError} onCancel={() => setProxyNode(null)} onSave={saveProxy} />
      ) : null}

      {editorOpen && sel ? (
        <KernelDetectionDialog open detections={detections} monitored={sel.configuredKernels} submitting={busy === `${sel.nodeId}:monitoring`} error={error} confirmLabel="保存并验证监控配置" onCancel={() => setEditorOpen(false)} onConfirm={saveMonitoring} />
      ) : null}

      <AddNodeForm isOpen={addOpen} onClose={() => setAddOpen(false)} onComplete={completeAdd} />
    </>
  )
}

function RuntimeRow({ name, tone, status, path, detail }: { name: string; tone: 'success' | 'warning' | 'muted'; status: string; path: string; detail: string }) {
  return (
    <div style={{ padding: '10px 12px', border: '1px solid var(--border)', borderRadius: 10, background: 'var(--card2)' }}>
      <div className="flex items-center justify-between gap-2">
        <span style={{ fontWeight: 600, fontSize: 12.5 }}>{name}</span>
        <StatusPill tone={tone}>{status}</StatusPill>
      </div>
      <p className="signal-mono" style={{ margin: '4px 0 0', fontSize: 10.5, color: 'var(--muted-foreground)', wordBreak: 'break-all' }}>{path}</p>
      <p style={{ margin: '2px 0 0', fontSize: 11.5, color: 'var(--muted-foreground)' }}>{detail}</p>
    </div>
  )
}
