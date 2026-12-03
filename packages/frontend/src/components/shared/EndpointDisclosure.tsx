import { ChevronDown } from 'lucide-react'
import { badgeVariants } from '@/components/ui/badge'
import { OperationAction } from './OperationAction'

const METHOD_COLOR: Record<string, string> = { GET: 'var(--primary)', POST: 'var(--info)', PATCH: 'var(--warning)', PUT: 'var(--warning)', DELETE: 'var(--danger)' }

export function EndpointDisclosure({ method, path, summary, open, panelId, onToggle }: {
  method: string; path: string; summary: string; open: boolean; panelId: string; onToggle: () => void
}) {
  return <OperationAction variant="ghost" onClick={onToggle} aria-expanded={open} aria-controls={open ? panelId : undefined}
    className="h-auto w-full justify-start whitespace-normal rounded-lg px-4 py-2.5 text-left">
    <span className={badgeVariants({ variant: 'secondary', className: 'min-w-12 justify-center font-mono' })} style={{ color: METHOD_COLOR[method] }}>{method}</span>
    <code className="min-w-0 break-all text-xs">{path}</code>
    <span className="ml-auto hidden text-xs text-muted-foreground md:inline">{summary}</span>
    <ChevronDown aria-hidden="true" className={open ? 'ml-auto rotate-180 md:ml-0' : 'ml-auto md:ml-0'} />
  </OperationAction>
}
