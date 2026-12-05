import { useEffect, useRef } from 'react'
import { useIsMutating, useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { ApiError, apiService, type MainUpgradeStatus } from '@/lib/api'
import { useStatus } from '@/lib/queries'
import { errorMessage } from '@/lib/errorMessage'
import { OperationAction } from './shared/OperationAction'
import { OperationDialog } from './shared/OperationDialog'

const startKey = ['main-upgrade', 'start'] as const
const statusKey = ['main-upgrade', 'status'] as const

function missingUpgradeRoute(error: unknown) {
  return error instanceof ApiError && error.status === 404
}

function awaitingRestart(status?: MainUpgradeStatus) {
  return status?.task?.state === 'installed' && status.currentVersion !== status.task.targetVersion
}

export function useMainUpgradeStatus(open: boolean) {
  const status = useQuery({
    queryKey: statusKey,
    queryFn: () => apiService.getMainUpgrade(),
    retry: false,
    refetchInterval: query => {
      if (!open) return false
      const status = query.state.data
      if (status?.task?.state === 'running' || awaitingRestart(status)) return 2000
      if (query.state.status === 'error') return missingUpgradeRoute(query.state.error) ? false : 2000
      if (status?.task?.state === 'manual' && status.currentVersion !== status.task.targetVersion) return 5000
      return false
    },
  })
  const missing = missingUpgradeRoute(status.error)
  const fallback = useStatus({ enabled: missing, retry: false })
  const current = missing ? fallback.data?.version : status.data?.currentVersion
  return { status, fallback, current, missing }
}

export default function MainUpgradeDialog({ upgrade, onClose }: {
  upgrade: ReturnType<typeof useMainUpgradeStatus>
  onClose: () => void
}) {
  const cache = useQueryClient()
  const submitting = useRef(false)
  const previousTaskId = useRef<string | undefined>(undefined)
  const starting = useIsMutating({ mutationKey: startKey }) > 0
  const { status, fallback, current, missing } = upgrade
  const task = status.data?.task
  const active = task?.state === 'running' || awaitingRestart(status.data)
  const release = useQuery({
    queryKey: ['main-upgrade', 'release'],
    queryFn: () => apiService.checkMainUpgrade(),
    enabled: Boolean(current) && !active && !missing,
    staleTime: 0,
    retry: false,
  })
  const start = useMutation({
    mutationKey: startKey,
    mutationFn: (target: string) => apiService.startMainUpgrade(target),
    onSuccess: async result => {
      await cache.cancelQueries({ queryKey: statusKey })
      cache.setQueryData(statusKey, result)
    },
    onError: () => { void status.refetch() },
    onSettled: () => { submitting.current = false },
  })

  const { reset, isError: startFailed, variables: requestedVersion } = start
  useEffect(() => {
    // A restart can drop the POST response after the server accepted the job.
    if (startFailed && task?.targetVersion === requestedVersion && task &&
      (task.state === 'running' || task.id !== previousTaskId.current)) reset()
  }, [startFailed, requestedVersion, task, reset])

  const target = release.data?.targetVersion
  const installed = task?.targetVersion === current
  const manual = task?.state === 'manual' && !installed
  const partial = task?.state === 'partial'
  const blockedTarget = (manual || partial) && task?.targetVersion === target
  const retryInstall = task?.state === 'failed' && task.targetVersion === target
  const available = current && target && (current !== target || retryInstall) && !blockedTarget
  const reconnecting = active && (status.isError || awaitingRestart(status.data))
  const routeHint = missing && (current && /^\d+\.\d+\.\d+$/.test(current) && current.localeCompare('2.1.5', 'en', { numeric: true }) < 0
    ? '网页升级从 v2.1.5 开始支持。请在主控运行 miobridge upgrade，完成后点击「重新检查」。'
    : '当前控制台的升级接口返回 404。请核对运行中的主控版本，以及反向代理是否把本路径下的 /api/ 请求转发到同一主控。')
  const failure = routeHint || (start.error ?? (reconnecting ? null : status.error) ?? (!active ? release.error : null))
  const taskTitle = task?.state === 'partial' ? '主控文件已更新，本机 Agent 升级失败'
    : task?.state === 'failed' ? '主控升级失败'
    : manual ? `v${task.targetVersion} 已安装，重启控制台后生效`
    : task && installed && task.state !== 'running' ? '升级完成'
    : null
  const canStart = available && !active && !starting && !failure && !release.isFetching
  const retry = () => {
    start.reset()
    void status.refetch()
    if (missing) void fallback.refetch()
    else if (current && !active) void release.refetch()
  }

  return <OperationDialog open onOpenChange={value => { if (!value) onClose() }}
    heading="主控升级" description={current ? `当前运行版本：v${current}` : status.isError ? '未能读取主控版本' : '正在读取主控版本…'}>
    <div className="space-y-3 text-sm" aria-live="polite">
      {active && <p>{reconnecting ? '正在重新连接控制台，等待确认运行版本…' : task?.message}</p>}
      {taskTitle && <p className="font-medium">{taskTitle}</p>}
      {(partial || task?.state === 'failed' || manual) && <p className="break-words text-muted-foreground">{task?.message}</p>}
      {!active && !failure && (release.isFetching ? <p>正在检查更新…</p>
        : available ? <><p>{current === target ? `修复 v${target} 上次未完成的安装` : `v${current} → v${target}`}</p><p>升级期间控制台可能短暂断开。</p></>
        : current && target === current && !taskTitle ? <p>当前已是最新版本</p> : null)}
      {failure && <p role="alert">{errorMessage(failure)}</p>}
    </div>
    {task && <details className="text-sm">
      <summary className="cursor-pointer">任务日志 · v{task.targetVersion}</summary>
      <pre className="mt-2 max-h-48 overflow-auto whitespace-pre-wrap break-words">{task.log.join('\n')}</pre>
    </details>}
    {!active && <div className="flex flex-wrap justify-end gap-2">
      <OperationAction variant="outline" size="sm" disabled={release.isFetching || starting}
        onClick={retry}>重新检查</OperationAction>
      {available && !failure && <OperationAction size="sm" disabled={!canStart} pending={starting}
        onClick={() => {
          if (!canStart || submitting.current) return
          previousTaskId.current = task?.id
          submitting.current = true
          start.mutate(target)
        }}>{starting ? '正在启动升级…' : `${retryInstall ? '重试升级' : '升级'}到 v${target}`}</OperationAction>}
    </div>}
  </OperationDialog>
}
