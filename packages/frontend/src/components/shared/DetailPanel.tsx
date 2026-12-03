import type { ReactNode } from 'react'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'

type DetailPanelProps = {
  header?: ReactNode
  heading?: ReactNode
  className?: string
  contentClassName?: string
  role?: string
  contentRole?: string
  children: ReactNode
}

export function DetailPanel({ header, heading, className, contentClassName, role, contentRole, children }: DetailPanelProps) {
  return <Card className={className} role={role}>
    {heading && <CardHeader className="px-4 py-3"><CardTitle className="text-base">{heading}</CardTitle></CardHeader>}
    {header && <CardHeader className="gap-4 px-7 pt-8">{header}</CardHeader>}
    <CardContent role={contentRole} className={contentClassName}>{children}</CardContent>
  </Card>
}
