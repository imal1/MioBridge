import type { UseQueryResult } from '@tanstack/react-query'
import { OperationNotice } from './OperationNotice'
import { OperationAction } from './OperationAction'
import { Skeleton } from '@/components/ui/skeleton'

interface QueryBoundaryProps<T> {
  query: Pick<UseQueryResult<T>, 'data' | 'isPending' | 'isError' | 'error' | 'refetch'>
  skeleton?: React.ReactNode
  isEmpty?: (data: T) => boolean
  empty?: React.ReactNode
  children: (data: T) => React.ReactNode
}

export function QueryBoundary<T>({ query, skeleton, isEmpty, empty, children }: QueryBoundaryProps<T>) {
  if (query.isPending) {
    return <>{skeleton ?? <Skeleton className="h-40 w-full" />}</>
  }
  const failure = query.isError && (
    <OperationNotice variant="destructive" className="space-y-3 text-center">
      {query.error instanceof Error ? query.error.message : '加载失败'}
      <OperationAction size="sm" variant="outline" onClick={() => { void query.refetch() }}>重试</OperationAction>
    </OperationNotice>
  )
  if (query.data === undefined) return <>{failure}</>
  const content = isEmpty?.(query.data)
    ? empty ?? <p className="py-8 text-center text-sm text-muted-foreground">暂无数据</p>
    : children(query.data)
  return <>{failure}{content}</>
}
