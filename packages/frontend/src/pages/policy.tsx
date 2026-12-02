import { Alert } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Label } from '@/components/ui/label'
import { Input } from '@/components/ui/input'
import { Select } from '@/components/ui/select'
import { Checkbox } from '@/components/ui/checkbox'
import { useCallback, useEffect, useState } from 'react'
import { toast } from 'sonner'
import { useSubscriptionPolicy, useUpdateSubscriptionPolicy } from '@/lib/queries'
import { errorMessage as message } from '@/lib/errorMessage'
import type { SubscriptionPolicy } from '@/lib/types'

export default function PolicyPage() {
  const policyQuery = useSubscriptionPolicy()
  const updatePolicy = useUpdateSubscriptionPolicy()
  const [error, setError] = useState('')
  // ---- schedule policy (local editable copy) ----
  const [policy, setPolicy] = useState<SubscriptionPolicy | null>(null)
  const [retryText, setRetryText] = useState('')
  const [freshnessText, setFreshnessText] = useState('')
  const [dropText, setDropText] = useState('')
  useEffect(() => { if (policyQuery.data && !policy) {
    setPolicy(policyQuery.data); setRetryText(policyQuery.data.retryDelaysMinutes.join(', '))
    setFreshnessText(String(policyQuery.data.freshnessHours)); setDropText(String(policyQuery.data.nodeDropPercent))
  } }, [policyQuery.data, policy])
  const savePolicy = useCallback(async () => {
    if (!policy) return
    try {
      const retryDelaysMinutes = retryText.trim() ? retryText.split(',').map(value => {
        if (!value.trim() || !Number.isFinite(Number(value)) || Number(value) < 0) throw new Error('请输入以逗号分隔的非负分钟数')
        return Number(value)
      }) : []
      if (!freshnessText.trim() || !dropText.trim() || !Number.isFinite(Number(freshnessText)) || !Number.isFinite(Number(dropText))) throw new Error('请输入有效数值')
      const r = await updatePolicy.mutateAsync({ ...policy, freshnessHours: Number(freshnessText), nodeDropPercent: Number(dropText), retryDelaysMinutes })
      if (!r.success) throw new Error(message(r.error, '策略保存失败'))
      toast.success('定时生成策略已保存')
    } catch (caught) { const d = caught instanceof Error ? caught.message : '策略保存失败'; setError(d); toast.error('策略保存失败', { description: d }) }
  }, [policy, retryText, freshnessText, dropText, updatePolicy])

  return <div className="max-w-2xl space-y-4">
    <h1 className="text-2xl font-bold">定时策略</h1>
    {error && <Alert variant="destructive">{error}</Alert>}
    {policyQuery.isError && <Alert variant="destructive">{message(policyQuery.error, '无法读取策略')}</Alert>}
          {/* 定时生成策略 */}
          <div className="mb-card" style={{ padding: '14px 18px' }}>
            <div className="mb-2.5 flex items-center justify-between">
              <h2 style={{ margin: 0, fontSize: 14.5, fontWeight: 700 }}>定时生成策略</h2>
              <Checkbox
                onCheckedChange={async () => {
                  if (!policy) return
                  try {
                    const response = await updatePolicy.mutateAsync({ ...(policyQuery.data ?? policy), enabled: !policy.enabled })
                    if (!response.success) throw new Error(message(response.error, '策略保存失败'))
                    setPolicy(current => current ? { ...current, enabled: !policy.enabled } : current)
                  } catch (error) { toast.error(error instanceof Error ? error.message : '策略保存失败') }
                }} disabled={!policy || updatePolicy.isPending}
                checked={Boolean(policy?.enabled)} aria-label="启用定时生成"
              />
            </div>
            <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
              <Label className="block">执行频率<Select disabled={!policy} aria-label="执行频率" value={['0 */6 * * *', '0 4 * * *', '0 4 * * 1'].includes(policy?.cron ?? '') ? policy?.cron : 'custom'} onChange={event => { if (event.target.value !== 'custom') setPolicy(value => value ? { ...value, cron: event.target.value } : value) }}><option value="0 */6 * * *">每 6 小时</option><option value="0 4 * * *">每天 04:00</option><option value="0 4 * * 1">每周一 04:00</option><option value="custom">高级 Cron</option></Select></Label>
              <PolicyField label="Cron" value={policy?.cron ?? ''} disabled={!policy} onChange={v => setPolicy(p => p ? { ...p, cron: v } : p)} />
              <PolicyField label="新鲜度目标（小时）" value={freshnessText} disabled={!policy} onChange={setFreshnessText} />
              <PolicyField label="节点突降阈值（%）" value={dropText} disabled={!policy} onChange={setDropText} />
              <PolicyField label="重试间隔（分钟）" value={retryText} disabled={!policy} onChange={setRetryText} />
            </div>
            <p style={{ margin: '10px 0 0', fontSize: 11, color: 'var(--muted-foreground)' }}>备份保留 {policy?.backupRetention ?? 30} 份</p>
            <p>下次执行：{policyQuery.data?.nextRun ? new Date(policyQuery.data.nextRun).toLocaleString('zh-CN', { timeZone: policyQuery.data.timezone }) : '未启用'}（{policy?.timezone ?? '系统时区'}）</p>
            <Button size="sm" className="mt-2" onClick={savePolicy} disabled={!policy || updatePolicy.isPending}>保存策略</Button>
          </div>
  </div>
}

// disabled 直到策略加载完成：onChange 在 policy 还是 null 时会把输入整条丢掉，
// 可编辑的空输入框等于静默吞掉用户先行输入。
function PolicyField({ label, value, disabled, onChange }: { label: string; value: string; disabled?: boolean; onChange: (v: string) => void }) {
  return (
    <div>
      <Label htmlFor={label} style={{ display: 'block', fontSize: 10.5, fontWeight: 700, color: 'var(--muted-foreground)', marginBottom: 4 }}>{label}</Label>
      <Input
        id={label} disabled={disabled}
        value={value} onChange={e => onChange(e.target.value)}
        className="signal-mono"
      />
    </div>
  )
}
