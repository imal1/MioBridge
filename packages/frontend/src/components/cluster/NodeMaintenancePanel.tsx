import { useState } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import { apiService, type NodeDiagnosticsReport } from '@/lib/api'
import { queryKeys } from '@/lib/queries/keys'
import { Terminal, TerminalContent, TerminalCopyButton, TerminalHeader, TerminalTitle } from '@/components/ai-elements/terminal'
import { Alert, AlertDescription } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'

const statusLabel = { pass: '通过', warning: '警告', fail: '失败' }
const statusClass = { pass: 'text-[var(--success)]', warning: 'text-[var(--warning)]', fail: 'text-destructive' }

export function NodeMaintenancePanel({ nodeId, runtimeUser, serviceMode }: {
  nodeId: string; runtimeUser?: string; serviceMode?: 'user' | 'system'
}) {
  const queryClient = useQueryClient()
  const [report, setReport] = useState<NodeDiagnosticsReport | null>(null)
  const [busy, setBusy] = useState<'diagnose' | 'repair' | 'migrate' | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [message, setMessage] = useState<string | null>(null)
  const [migrationOpen, setMigrationOpen] = useState(false)
  const [user, setUser] = useState(runtimeUser === 'root' ? '' : runtimeUser ?? '')
  const validUser = user !== 'root' && /^[a-z_][a-z0-9_-]*[$]?$/i.test(user)
  const mode = report?.serviceMode ?? serviceMode
  const output = report?.checks.map(check => [
    `${check.label} · ${statusLabel[check.status]}`, check.reason, check.suggestion,
  ].filter(Boolean).join('\n')).join('\n\n') ?? ''

  async function run(action: 'diagnose' | 'repair' | 'migrate') {
    setBusy(action); setError(null); setMessage(null)
    try {
      const response = action === 'diagnose' ? await apiService.diagnoseNode(nodeId)
        : action === 'repair' ? await apiService.repairNode(nodeId)
          : await apiService.migrateNodeService(nodeId, user)
      if (!response.success || !response.data) throw new Error(response.error || '节点维护失败')
      setReport(response.data)
      if (action !== 'diagnose') {
        setMessage(action === 'repair' ? '修复完成，断线存活验收通过' : '迁移完成，断线存活验收通过')
        setMigrationOpen(false)
        await Promise.all([
          queryClient.invalidateQueries({ queryKey: queryKeys.clusterStatus }),
          queryClient.invalidateQueries({ queryKey: queryKeys.componentStates() }),
        ])
      }
    } catch (caught) { setError(caught instanceof Error ? caught.message : '节点维护失败') }
    finally { setBusy(null) }
  }

  return (
    <section className="mt-4 space-y-3" aria-label="节点体检与修复">
      <div>
        <h3 className="text-sm font-semibold">节点体检与修复</h3>
        <p className="mt-1 text-xs text-muted-foreground">
          {mode === 'system' ? '系统级服务' : mode === 'user' ? '用户级服务' : '运行模式待体检'}
          {report?.runtimeUser ? ` · ${report.runtimeUser}` : ''}
          {report ? ` · ${new Date(report.checkedAt).toLocaleString('zh-CN')}` : ''}
        </p>
      </div>
      <div className="flex flex-wrap gap-2">
        <Button size="sm" variant="outline" disabled={busy !== null} onClick={() => run('diagnose')}>{busy === 'diagnose' ? '体检中…' : '开始体检'}</Button>
        <Button size="sm" variant="outline" disabled={busy !== null || !report || report.healthy} onClick={() => run('repair')}>{busy === 'repair' ? '修复与验收中…' : '一键修复'}</Button>
        {mode !== 'system' ? <Button size="sm" variant="outline" disabled={busy !== null} onClick={() => setMigrationOpen(true)}>迁移至系统级服务</Button> : null}
      </div>
      {busy && busy !== 'diagnose' ? <Alert role="status"><AlertDescription>正在维护服务；完成后将断开 SSH，等待稳定并独立验证健康状态及版本。</AlertDescription></Alert> : null}
      {error && !migrationOpen ? <Alert variant="destructive"><AlertDescription className="break-words">{error}</AlertDescription></Alert> : null}
      {message ? <Alert role="status" variant="success"><AlertDescription>{message}</AlertDescription></Alert> : null}
      {report && <Terminal output={output} autoScroll={false} className="bg-card text-card-foreground">
        <TerminalHeader className="border-border">
          <TerminalTitle className="text-muted-foreground">体检结果</TerminalTitle>
          <TerminalCopyButton aria-label="复制体检结果" disabled={!output} />
        </TerminalHeader>
        <TerminalContent>
          <ul className="space-y-3" aria-label="体检结果">
            {report.checks.map(check => <li key={check.key} className="break-words">
              <strong>{check.label}</strong> · <span className={statusClass[check.status]}>{statusLabel[check.status]}</span>
              <p>{check.reason}</p>
              {check.suggestion && <p className="text-muted-foreground">{check.suggestion}</p>}
            </li>)}
          </ul>
        </TerminalContent>
      </Terminal>}
      <Dialog open={migrationOpen} onOpenChange={open => { if (!busy) setMigrationOpen(open) }}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>迁移至系统级服务</DialogTitle>
            <DialogDescription>系统级 Agent 随服务器启动，不依赖 Linger。需要 root 或免密 sudo 权限；先验证新服务，再切换端口，失败会恢复原服务。</DialogDescription>
          </DialogHeader>
          <div className="grid gap-2 py-3">
            <Label htmlFor={`agent-runtime-user-${nodeId}`}>非特权运行用户</Label>
            <Input id={`agent-runtime-user-${nodeId}`} value={user} disabled={busy !== null} onChange={event => setUser(event.target.value)} placeholder="服务器上已存在的非 root 用户" />
            <p className="text-xs text-muted-foreground">运行用户与 SSH 登录用户可以不同。现有节点仅在点击开始迁移后变更。</p>
            {error ? <Alert variant="destructive"><AlertDescription className="break-words">{error}</AlertDescription></Alert> : null}
          </div>
          <DialogFooter>
            <Button variant="outline" disabled={busy !== null} onClick={() => setMigrationOpen(false)}>取消</Button>
            <Button disabled={busy !== null || !validUser} onClick={() => run('migrate')}>{busy === 'migrate' ? '迁移与验收中…' : '开始迁移'}</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </section>
  )
}
