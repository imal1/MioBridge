import { ActionLink, OperationAction } from '@/components/shared/OperationAction'
import { Task, TaskContent, TaskItem, TaskTrigger } from '@/components/ai-elements/task'
import { useQueryClient } from '@tanstack/react-query'
import { useEffect, useRef, useState } from 'react'
import { Link } from 'react-router-dom'
import { CircleCheck, CircleAlert, RefreshCw, Rss } from 'lucide-react'
import { SubscriptionLinks } from '@/components/SubscriptionLinks'
import { useConvertModal } from '@/context/AppContext'
import { subscriptionErrorMessage } from '@/lib/errorMessage'
import { queryKeys, useArtifacts, useStartSubscriptionJob, useSubscriptionJobs } from '@/lib/queries'
import { sourceStatus, type SubscriptionJob } from '@/lib/types'

const jobStatus = { queued: '排队中', running: '生成中', succeeded: '生成成功', partial: '部分成功', failed: '生成失败', blocked: '发布已拦截' }
const activeJob = (job: SubscriptionJob) => job.status === 'running' || job.status === 'queued'

function updateFailed(job: SubscriptionJob) {
  if (job.status === 'failed' || job.status === 'blocked') return true
  if (job.status !== 'partial') return false
  // Older jobs only recorded a conversion failure in the errors array.
  return job.clashGenerated === undefined
    ? job.errors.some(error => error.startsWith('Clash生成失败:'))
    : !job.clashGenerated
}

export default function SubscriptionHome() {
  const client = useQueryClient()
  const artifacts = useArtifacts({ refetchInterval: 5000 })
  const jobs = useSubscriptionJobs({ refetchInterval: 5000 })
  const start = useStartSubscriptionJob()
  const submitting = useRef(false)
  const [submissionError, setSubmissionError] = useState('')
  const current = jobs.data?.find(activeJob) ?? jobs.data?.[0]
  const updating = start.isPending || (current && activeJob(current))
  const updateDisabled = updating || jobs.isPending || jobs.isError
  const { open } = useConvertModal()
  const artifact = artifacts.data?.find(item => item.name === 'clash.yaml')
  const usable = Boolean(artifact?.exists && artifact.valid)
  const latest = jobs.data?.find(job => !activeJob(job))
  const failed = latest && updateFailed(latest)
  const lastSuccess = artifact?.updatedAt && usable ? artifact.updatedAt : jobs.data?.find(job =>
    job.status === 'succeeded' || (job.status === 'partial' && !updateFailed(job)))?.finishedAt
  const empty = artifacts.isSuccess && !artifact?.exists
  const title = artifacts.isPending ? '正在检查订阅…' : artifacts.isError ? '无法读取订阅状态' : usable ? '订阅可用' : empty ? '尚未生成订阅' : 'Clash 订阅不可用'
  const Icon = usable ? CircleCheck : artifacts.isPending ? Rss : CircleAlert

  useEffect(() => {
    if (!latest?.id) return
    for (const key of [queryKeys.artifacts, queryKeys.subscriptionSources, queryKeys.status, queryKeys.clusterStatus]) {
      void client.invalidateQueries({ queryKey: key })
    }
  }, [client, latest?.id])

  async function generate() {
    if (updateDisabled || submitting.current) return
    submitting.current = true
    setSubmissionError('')
    const fallback = '无法创建订阅任务'
    try {
      const result = await start.mutateAsync()
      if (!result.success || !result.data?.jobId) setSubmissionError(subscriptionErrorMessage(result.error, fallback))
    } catch (cause) {
      setSubmissionError(subscriptionErrorMessage(cause, fallback))
    } finally {
      submitting.current = false
    }
  }

  return <div className="max-w-3xl space-y-5">
    <div className="flex flex-wrap items-center justify-between gap-2">
      <h1 className="text-2xl font-bold">订阅</h1>
      <OperationAction size="sm" disabled={updateDisabled} onClick={generate}>
        <RefreshCw aria-hidden="true" />{updating ? '生成中…' : '生成订阅'}
      </OperationAction>
    </div>
    {submissionError && <p role="alert" className="text-sm text-destructive">提交生成任务失败：{submissionError}</p>}
    <section className="mb-card space-y-5 p-5 sm:p-7">
      <div className="space-y-1" aria-live="polite">
        <h2 className="flex items-center gap-2 text-xl font-semibold"><Icon aria-hidden="true" className="size-5 text-primary" />{title}</h2>
        <p className="text-sm text-muted-foreground">最近成功生成 · {lastSuccess ? <time dateTime={lastSuccess}>{new Date(lastSuccess).toLocaleString('zh-CN')}</time> : '暂无记录'}</p>
        {artifact?.exists && <p className="text-sm text-muted-foreground">{artifact.name} · {artifact.size} B</p>}
        {failed && <p>上次生成失败{usable && '，旧订阅仍可用'}。<Link className="underline" to={`/logs?source=subscription&task=${encodeURIComponent(latest.id)}`}>查看原因</Link></p>}
        {jobs.isError && <p role="alert">无法读取最近任务。<OperationAction variant="link" size="sm" onClick={() => void jobs.refetch()}>重试</OperationAction></p>}
        {artifacts.isError && <OperationAction variant="link" size="sm" onClick={() => void artifacts.refetch()}>重试检查</OperationAction>}
        {empty && <p>请先<Link className="underline" to="/sources">添加外部订阅源</Link>或<Link className="underline" to="/nodes?intent=add">添加服务器</Link>，已有来源可直接生成。</p>}
        {artifact?.validationError && <p role="alert">{artifact.validationError}</p>}
      </div>
      <SubscriptionLinks available={usable} updatedAt={artifact?.updatedAt} />
    </section>
    {current && <div className="space-y-2 text-sm">
      <p role="status">最近任务 · {jobStatus[current.status]} · {activeJob(current) ? `${current.progress}%` : `${current.nodesGenerated} 个节点`}</p>
      {!!current.externalSources?.length && <Task defaultOpen={false}><TaskTrigger title="查看任务采集记录" /><TaskContent>
        {current.externalSources.map(source => <TaskItem key={source.id} className="break-words">{source.name} · {sourceStatus[source.status]} · {source.nodeCount} 个节点</TaskItem>)}
      </TaskContent></Task>}
    </div>}
    <div className="flex flex-wrap gap-2"><ActionLink variant="outline" size="sm" to="/manage/jobs">任务历史</ActionLink><OperationAction variant="outline" size="sm" onClick={open}>临时转换</OperationAction></div>
  </div>
}
