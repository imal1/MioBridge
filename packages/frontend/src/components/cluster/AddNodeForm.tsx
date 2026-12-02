import { deployAndWait, adoptAndGenerate } from '@/lib/serverSetup'
import { toast } from 'sonner'
import { errorMessage } from '@/lib/errorMessage'
import { useCallback, useEffect, useRef, useState } from 'react'
import { CheckCircle2, ChevronDown, CircleX, LoaderCircle, Save, ShieldCheck } from 'lucide-react'
import { Task, TaskContent, TaskItem, TaskTrigger } from '@/components/ai-elements/task'
import { Checkbox } from '@/components/ui/checkbox'
import { apiService, type NodePreflightResult } from '@/lib/api'
import type { KernelType, SshAuthMethod } from '@/lib/types'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'

export interface NodeFormData {
  name: string
  host: string
  location: string
  sshUser: string
  sshPort: string
  sshAuthMethod: SshAuthMethod
  sshPassword: string
  sshPrivateKey: string
  sshPrivateKeyName: string
}

interface AddNodeFormProps {
  isOpen: boolean
  onClose: () => void
  onComplete: (nodeId?: string) => void | Promise<void>
  preflightNode?: typeof apiService.preflightNode
  createNode?: typeof apiService.addNode
  // Kept temporarily so older callers compile during the route migration.
  monitoredTypes?: KernelType[]
  detectKernels?: typeof apiService.detectKernels
  deployNode?: typeof apiService.deployNode
}

const EMPTY: NodeFormData = {
  name: '', host: '', location: '', sshUser: 'root', sshPort: '22',
  sshAuthMethod: 'password', sshPassword: '', sshPrivateKey: '', sshPrivateKeyName: '',
}

export function AddNodeForm({
  isOpen, onClose, onComplete,
  preflightNode = ssh => apiService.preflightNode(ssh),
  createNode = payload => apiService.addNode(payload),
}: AddNodeFormProps) {
  const [form, setForm] = useState<NodeFormData>(EMPTY)
  const [preflight, setPreflight] = useState<NodePreflightResult | null>(null)
  const [loading, setLoading] = useState<'preflight' | 'save' | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [automatic, setAutomatic] = useState(true)
  const [createdId, setCreatedId] = useState<string>()
  const [agentReady, setAgentReady] = useState(false)
  const [needsKernel, setNeedsKernel] = useState(false)
  const [stage, setStage] = useState('')
  const generation = useRef(0)

  const reset = useCallback(() => { generation.current += 1; setForm(EMPTY); setPreflight(null); setLoading(null); setError(null); setCreatedId(undefined); setAgentReady(false); setAutomatic(true); setNeedsKernel(false); setStage('') }, [])
  useEffect(() => { if (!isOpen) reset() }, [isOpen, reset])
  if (!isOpen) return null

  const update = (field: keyof NodeFormData, value: string) => {
    setForm(previous => ({ ...previous, [field]: value }))
    setPreflight(null)
  }
  const sshPayload = () => ({
    host: form.host.trim(), user: form.sshUser.trim(), port: Number(form.sshPort), authMethod: form.sshAuthMethod,
    ...(form.sshAuthMethod === 'password' ? { password: form.sshPassword } : { privateKey: form.sshPrivateKey }),
  })

  const runPreflight = async (event: React.FormEvent) => {
    event.preventDefault(); setLoading('preflight'); setError(null)
    const requestGeneration = generation.current
    try {
      const result = await preflightNode(sshPayload())
      if (generation.current !== requestGeneration) return
      if (!result.success || !result.data) throw new Error(errorMessage(result.error, 'SSH 预检失败'))
      setPreflight(result.data)
    } catch (caught) { if (generation.current === requestGeneration) setError(caught instanceof Error ? caught.message : 'SSH 预检失败') }
    finally { if (generation.current === requestGeneration) setLoading(null) }
  }

  const finishSetup = async (nodeId: string, kernel?: KernelType) => {
    if (kernel) { setLoading('save'); await deployAndWait(nodeId, kernel, 'install', setStage) }
    setStage('识别协议内核…')
    const detected = await apiService.detectKernels({ nodeId })
    const installed = detected.filter(item => item.installed).map(item => item.type)
    if (!installed.length) { setNeedsKernel(true); setLoading(null); setStage('未发现协议内核，请选择安装，或稍后在服务器页面配置。'); return }
    setStage('纳管协议内核并生成订阅…')
    const count = await adoptAndGenerate(nodeId, installed)
    toast.success(`订阅已更新，共 ${count} 个代理服务器`)
    reset(); await onComplete(nodeId)
  }

  const save = async () => {
    if (!preflight || preflight.checks.some(item => !item.ok)) return
    setLoading('save'); setError(null)
    const requestGeneration = generation.current
    try {
      if (createdId) {
        if (!agentReady) {
          const credentials = await apiService.updateNode(createdId, { sshAuthMethod: form.sshAuthMethod, ...(form.sshAuthMethod === 'password' ? { sshPassword: form.sshPassword } : { sshPrivateKey: form.sshPrivateKey }) })
          if (!credentials.success) throw new Error(errorMessage(credentials.error, 'SSH 凭据更新失败'))
          if (!automatic) { const id = createdId; reset(); await onComplete(id); return }
          await deployAndWait(createdId, 'agent', 'install', setStage); setAgentReady(true)
        }
        await finishSetup(createdId); return
      }
      const result = await createNode({
        name: form.name.trim() || form.host.trim(), host: form.host.trim(), location: form.location.trim(), kernels: [],
        sshUser: form.sshUser.trim(), sshPort: Number(form.sshPort), sshHostKey: preflight.hostKey, sshAuthMethod: form.sshAuthMethod,
        ...(form.sshAuthMethod === 'password' ? { sshPassword: form.sshPassword } : { sshPrivateKey: form.sshPrivateKey, sshPrivateKeyName: form.sshPrivateKeyName }),
      })
      if (!result.success || !result.data?.id) throw new Error(errorMessage(result.error, '服务器保存失败'))
      const nodeId = result.data.id
      if (generation.current !== requestGeneration) return
      setCreatedId(nodeId)
      if (result.data.credentialWarning) throw new Error(result.data.credentialWarning)
      if (!automatic) { reset(); await onComplete(nodeId); return }
      setStage('安装 Agent…')
      await deployAndWait(nodeId, 'agent', 'install', setStage)
      setAgentReady(true)
      await finishSetup(nodeId)
    } catch (caught) { if (generation.current === requestGeneration) setError(caught instanceof Error ? caught.message : '服务器保存失败') }
    finally { if (generation.current === requestGeneration) setLoading(null) }
  }

  const uploadKey = (file?: File) => {
    if (!file) return
    const requestGeneration = generation.current
    const reader = new FileReader()
    reader.onload = () => {
      if (generation.current !== requestGeneration) return
      setForm(previous => ({ ...previous, sshPrivateKey: typeof reader.result === 'string' ? reader.result : '', sshPrivateKeyName: file.name }))
    }
    reader.readAsText(file)
  }

  const checksPassed = preflight?.checks.every(item => item.ok)

  return <Dialog open={isOpen} onOpenChange={open => { if (!open && !loading) onClose() }}>
    <DialogContent className="max-h-[90vh] overflow-y-auto">
      <form onSubmit={runPreflight}>
        <DialogHeader><DialogTitle>添加服务器</DialogTitle><DialogDescription>连接 → 检查 → 安装 Agent → 识别协议内核 → 更新订阅。请先确认 SSH 主机指纹。</DialogDescription></DialogHeader>
        <div className="grid gap-4 py-4">
          {error ? <Alert variant="destructive"><AlertTitle>服务器校验失败</AlertTitle><AlertDescription>{error}</AlertDescription></Alert> : null}
          <div className="grid gap-2"><Label htmlFor="node-name">服务器名称</Label><Input id="node-name" value={form.name} onChange={event => update('name', event.target.value)} placeholder="默认使用主机地址" /></div>
          <div className="grid gap-2"><Label htmlFor="node-host">主机地址</Label><Input id="node-host" value={form.host} onChange={event => update('host', event.target.value)} required /></div>
          <div className="grid gap-2"><Label htmlFor="node-location">地域标签</Label><Input id="node-location" value={form.location} onChange={event => update('location', event.target.value)} placeholder="可选，例如 🇯🇵 东京；作为客户端代理名前缀" /></div>
          <h3 className="text-sm font-semibold text-muted-foreground">SSH 连接信息</h3>
          <div className="grid grid-cols-[1fr_110px] gap-3"><div className="grid gap-2"><Label htmlFor="ssh-user">用户名</Label><Input id="ssh-user" value={form.sshUser} onChange={event => update('sshUser', event.target.value)} required /></div><div className="grid gap-2"><Label htmlFor="ssh-port">端口</Label><Input id="ssh-port" inputMode="numeric" value={form.sshPort} onChange={event => update('sshPort', event.target.value)} required /></div></div>
          <div className="grid gap-2" role="group" aria-labelledby="ssh-auth-label"><span id="ssh-auth-label" className="text-sm font-medium">SSH 认证</span><div className="flex gap-2"><Button type="button" size="sm" aria-pressed={form.sshAuthMethod === 'password'} variant={form.sshAuthMethod === 'password' ? 'default' : 'outline'} onClick={() => update('sshAuthMethod', 'password')}>密码</Button><Button type="button" size="sm" aria-pressed={form.sshAuthMethod === 'privateKey'} variant={form.sshAuthMethod === 'privateKey' ? 'default' : 'outline'} onClick={() => update('sshAuthMethod', 'privateKey')}>私钥</Button></div></div>
          {form.sshAuthMethod === 'password' ? <div className="grid gap-2"><Label htmlFor="ssh-password">密码</Label><Input id="ssh-password" type="password" value={form.sshPassword} onChange={event => update('sshPassword', event.target.value)} placeholder={form.sshUser.trim() === 'root' ? 'root 密码用于安装主控公钥，不保存；后续使用专用密钥' : '普通用户密码默认保存'} required /></div> : <div className="grid gap-2"><Label htmlFor="ssh-key">私钥文件</Label><Input id="ssh-key" type="file" onChange={event => uploadKey(event.target.files?.[0])} required /><span className="text-xs text-muted-foreground">{form.sshPrivateKeyName || (form.sshUser.trim() === 'root' ? 'root 私钥用于安装主控公钥，后续使用专用密钥' : '普通用户私钥默认保存')}</span></div>}

          <div className="flex items-center gap-2">
            <Checkbox id="automatic-setup" checked={automatic} onCheckedChange={checked => setAutomatic(checked === true)} disabled={Boolean(loading) || Boolean(createdId)} />
            <Label htmlFor="automatic-setup">自动安装 Agent、识别协议内核并更新订阅</Label>
          </div>
          {stage && <Task>
            <TaskTrigger title="部署进度">
              <Button type="button" size="sm" variant="ghost">部署进度<ChevronDown aria-hidden="true" /></Button>
            </TaskTrigger>
            <TaskContent>
              <TaskItem>服务器已保存</TaskItem>
              {agentReady && <TaskItem>Agent 已安装</TaskItem>}
              <TaskItem role="status">{stage}</TaskItem>
            </TaskContent>
          </Task>}
          {needsKernel && createdId && <div className="flex flex-wrap gap-2">{(['sing-box', 'xray', 'v2ray'] as const).map(kernel => <Button key={kernel} type="button" disabled={Boolean(loading)} onClick={async () => {
            try { await finishSetup(createdId, kernel) } catch (error) { setError(errorMessage(error)); setLoading(null) }
          }}>安装 {kernel}</Button>)}<Button type="button" disabled={Boolean(loading)} onClick={async () => { const id = createdId; reset(); await onComplete(id) }}>稍后配置</Button></div>}
          {preflight && <div className="space-y-2">
            <Task>
              <div className="flex items-center justify-between gap-2">
                <TaskTrigger title="SSH 预检结果">
                  <Button type="button" size="sm" variant="ghost">SSH 预检结果<ChevronDown aria-hidden="true" /></Button>
                </TaskTrigger>
                <Badge variant={checksPassed ? 'secondary' : 'destructive'}>{checksPassed ? '全部通过' : '存在阻塞'}</Badge>
              </div>
              <TaskContent>
                {preflight.checks.map(item => <TaskItem key={item.key} className="flex flex-wrap items-baseline justify-between gap-x-4">
                  <span className="flex items-center gap-2 text-foreground">
                    {item.ok ? <CheckCircle2 aria-label="通过" className="size-4 text-primary" /> : <CircleX aria-label="失败" className="size-4 text-destructive" />}
                    {item.label}
                  </span>
                  <span className="break-all">{item.detail}</span>
                </TaskItem>)}
              </TaskContent>
            </Task>
            <div className="text-xs text-muted-foreground">主机指纹：<code className="break-all">{preflight.hostKey}</code></div>
          </div>}
        </div>
        <DialogFooter>
          <Button type="button" variant="outline" disabled={Boolean(loading)} onClick={onClose}>取消</Button>
          {checksPassed ? <Button type="button" disabled={Boolean(loading)} onClick={save}>
            {loading === 'save' ? <LoaderCircle className="animate-spin" /> : <Save />}确认指纹并保存服务器
          </Button> : <Button type="submit" disabled={Boolean(loading)}>
            {loading === 'preflight' ? <LoaderCircle className="animate-spin" /> : <ShieldCheck />}执行 SSH 预检
          </Button>}
        </DialogFooter>
      </form>
    </DialogContent>
  </Dialog>
}
