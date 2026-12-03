import type { ComponentProps, ReactNode } from 'react'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'

type NoticeProps = Omit<ComponentProps<typeof Alert>, 'title'> & {
  heading?: ReactNode
  descriptionId?: string
}

export function OperationNotice({ heading, descriptionId, role, variant, children, ...props }: NoticeProps) {
  return <Alert {...props} variant={variant} role={role ?? (variant === 'success' ? 'status' : 'alert')}>
    {heading && <AlertTitle className="flex items-center gap-2">{heading}</AlertTitle>}
    <AlertDescription id={descriptionId} className="break-words">{children}</AlertDescription>
  </Alert>
}
