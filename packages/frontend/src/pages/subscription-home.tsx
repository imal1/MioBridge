import { useState } from 'react'
import { Link } from 'react-router-dom'
import { CircleCheck, CircleAlert, Rss } from 'lucide-react'
import { SubscriptionLinks } from '@/components/SubscriptionLinks'
import { Button } from '@/components/ui/button'
import { useConvertModal } from '@/context/AppContext'
import { useArtifacts, useSubscriptionJobs } from '@/lib/queries'
import type { ArtifactState, SubscriptionJob } from '@/lib/types'

function updateFailed(job: SubscriptionJob, file: ArtifactState['name']) {
  if (job.status === 'failed' || job.status === 'blocked') return true
  if (job.status !== 'partial' || file !== 'clash.yaml') return false
  // Older jobs only recorded a conversion failure in the errors array.
  return job.clashGenerated === undefined
    ? job.errors.some(error => error.startsWith('Clash生成失败:'))
    : !job.clashGenerated
}

export default function SubscriptionHome() {
  const [file, setFile] = useState<ArtifactState['name']>('clash.yaml')
  const artifacts = useArtifacts({ refetchInterval: 5000 })
  const jobs = useSubscriptionJobs({ refetchInterval: 5000 })
  const { open } = useConvertModal()
  const files = artifacts.data ?? []
  const artifact = files.find(item => item.name === file)
  const usable = Boolean(artifact?.exists && artifact.valid)
  const latest = jobs.data?.find(job => job.status !== 'running' && job.status !== 'queued')
  const failed = latest && updateFailed(latest, file)
  const lastSuccess = artifact?.updatedAt && usable ? artifact.updatedAt : jobs.data?.find(job =>
    job.status === 'succeeded' || (job.status === 'partial' && !updateFailed(job, file)))?.finishedAt
  const empty = artifacts.isSuccess && !files.some(item => item.exists)
  const title = artifacts.isPending ? '正在检查订阅…' : artifacts.isError ? '无法读取订阅状态' : usable ? '订阅可用' : empty ? '尚未生成订阅' : '所选订阅格式不可用'
  const Icon = usable ? CircleCheck : artifacts.isPending ? Rss : CircleAlert
  return <div className="max-w-3xl space-y-5">
    <h1 className="text-2xl font-bold">订阅</h1>
    <section className="mb-card space-y-5 p-5 sm:p-7">
      <div className="space-y-1" aria-live="polite">
        <h2 className="flex items-center gap-2 text-xl font-semibold"><Icon aria-hidden="true" className="size-5 text-primary" />{title}</h2>
        <p className="text-sm text-muted-foreground">最近成功更新 · {lastSuccess ? <time dateTime={lastSuccess}>{new Date(lastSuccess).toLocaleString('zh-CN')}</time> : '暂无记录'}</p>
        {failed && <p>上次更新失败{usable && '，旧订阅仍可用'}。<Link className="underline" to={`/logs?source=subscription&task=${encodeURIComponent(latest.id)}`}>查看原因</Link></p>}
        {jobs.isError && <p role="alert">无法读取最近任务。<Button variant="link" size="sm" onClick={() => void jobs.refetch()}>重试</Button></p>}
        {artifacts.isError && <Button variant="link" size="sm" onClick={() => void artifacts.refetch()}>重试检查</Button>}
        {empty && <p>请先<Link className="underline" to="/sources">添加外部订阅源</Link>或<Link className="underline" to="/nodes?intent=add">添加服务器</Link>，已有来源可直接生成。</p>}
        {artifact?.validationError && <p role="alert">{artifact.validationError}</p>}
      </div>
      <SubscriptionLinks file={file} onFileChange={setFile} availableFiles={files.filter(item => item.exists && item.valid).map(item => item.name)} updatedAt={artifact?.updatedAt} />
    </section>
    <div className="flex flex-wrap gap-2"><Button asChild variant="outline" size="sm"><Link to="/manage/jobs">手动生成</Link></Button><Button variant="outline" size="sm" onClick={open}>临时转换</Button></div>
  </div>
}
