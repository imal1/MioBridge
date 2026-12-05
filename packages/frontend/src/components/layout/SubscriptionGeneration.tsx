import { useRef, useState } from 'react'
import { RefreshCw } from 'lucide-react'
import { Link } from 'react-router-dom'
import { OperationAction } from '@/components/shared/OperationAction'
import { useSaveTemplateDraft } from '@/lib/templateDraft'
import { subscriptionErrorMessage } from '@/lib/errorMessage'
import { useStartSubscriptionJob, useSubscriptionJobs } from '@/lib/queries'
import type { SubscriptionJob } from '@/lib/types'

const resultLabels: Partial<Record<SubscriptionJob['status'], string>> = {
  succeeded: '生成成功', partial: '生成有警告', failed: '生成失败', blocked: '发布已拦截',
}

function inProgress(job: SubscriptionJob) {
  return job.status === 'running' || job.status === 'queued'
}

export function SubscriptionGeneration() {
  const { save } = useSaveTemplateDraft()
  const jobs = useSubscriptionJobs({ refetchInterval: query => query.state.data?.some(inProgress) ? 2000 : false })
  const start = useStartSubscriptionJob()
  const submitting = useRef(false)
  const [pending, setPending] = useState(false)
  const [error, setError] = useState('')
  const [jobId, setJobId] = useState('')
  const active = jobs.data?.find(inProgress)
  const submitted = jobs.data?.find(job => job.id === jobId)
  const disabled = pending || !!active || jobs.isPending
  const displayedId = active?.id ?? jobId
  const outcome = submitted && resultLabels[submitted.status]

  async function generate() {
    if (disabled || submitting.current) return
    submitting.current = true
    setPending(true)
    setError('')
    setJobId('')
    try {
      await save()
      const result = await start.mutateAsync()
      if (!result.success) throw new Error(subscriptionErrorMessage(result.error, '无法创建订阅任务'))
      if (!result.data?.jobId) throw new Error('未能确认订阅生成任务，请查看任务历史。')
      setJobId(result.data.jobId)
    } catch (cause) {
      setError(subscriptionErrorMessage(cause, '无法创建订阅任务'))
    } finally {
      submitting.current = false
      setPending(false)
    }
  }

  return <div className="flex min-w-0 flex-wrap items-center gap-2">
    <OperationAction size="sm" disabled={disabled} onClick={generate}>
      <RefreshCw aria-hidden="true" />{pending || active ? '生成中…' : '生成订阅'}
    </OperationAction>
    {error && <span role="alert" className="break-words text-sm text-destructive">提交生成任务失败：{error}</span>}
    {jobs.isError && <OperationAction size="sm" variant="link" onClick={() => void jobs.refetch()}>重新读取任务</OperationAction>}
    {displayedId && <Link className="text-sm underline" to={`/logs?source=subscription&task=${encodeURIComponent(displayedId)}`}>
      {active ? `查看进度 · ${active.progress}%` : outcome ? `${outcome} · 查看日志` : '查看生成任务日志'}
    </Link>}
  </div>
}
