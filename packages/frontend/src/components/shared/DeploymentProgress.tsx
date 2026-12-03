import type { ReactNode } from 'react'
import { Task, TaskContent, TaskTrigger } from '@/components/ai-elements/task'
import { Progress } from '@/components/ui/progress'

export function DeploymentProgress({ title, summary, progress, children }: {
  title: string; summary: string; progress: number; children: ReactNode
}) {
  return <>
    <Task defaultOpen={false}>
      <TaskTrigger title={title} />
      <TaskContent>{children}</TaskContent>
    </Task>
    <p className="text-xs text-muted-foreground">{summary}</p>
    <Progress aria-label="部署进度" value={progress} className="mt-2" />
  </>
}
