import type { UseQueryResult } from '@tanstack/react-query'
import { Alert, AlertDescription } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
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
  if (query.isError) {
    const message = query.error instanceof Error ? query.error.message : '加载失败'
    return (
      <Alert variant="destructive" className="space-y-3 text-center">
        <AlertDescription>{message}</AlertDescription>
        <Button size="sm" variant="outline" onClick={() => { void query.refetch() }}>重试</Button>
      </Alert>
    )
  }
  const data = query.data as T
  if (isEmpty?.(data)) {
    return <>{empty ?? <p className="py-8 text-center text-sm text-muted-foreground">暂无数据</p>}</>
  }
  return <>{children(data)}</>
}
