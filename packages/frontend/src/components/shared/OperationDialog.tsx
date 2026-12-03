import { useRef, type ComponentProps, type ReactElement, type ReactNode } from 'react'
import { Dialog, DialogClose, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle, DialogTrigger } from '@/components/ui/dialog'
import { OperationAction } from './OperationAction'

type OperationDialogProps = ComponentProps<typeof Dialog> & {
  heading: ReactNode
  description: ReactNode
  className?: string
  trigger?: ReactElement
  onCloseAutoFocus?: ComponentProps<typeof DialogContent>['onCloseAutoFocus']
}

export function OperationDialog({ heading, description, className, children, trigger, onCloseAutoFocus, ...props }: OperationDialogProps) {
  const opener = useRef<HTMLElement | null>(null)
  return <Dialog {...props}>
    {trigger && <DialogTrigger asChild>{trigger}</DialogTrigger>}
    <DialogContent className={className}
      onOpenAutoFocus={() => { opener.current = document.activeElement instanceof HTMLElement ? document.activeElement : null }}
      onCloseAutoFocus={event => {
        onCloseAutoFocus?.(event)
        if (!event.defaultPrevented && !trigger && opener.current?.isConnected) {
          event.preventDefault()
          opener.current.focus()
        }
      }}>
      <DialogHeader><DialogTitle>{heading}</DialogTitle><DialogDescription>{description}</DialogDescription></DialogHeader>
      {children}
    </DialogContent>
  </Dialog>
}

export function ConfirmOperation({ trigger, heading, description, confirmLabel, onConfirm }: {
  trigger: ReactElement; heading: string; description: string; confirmLabel: string; onConfirm: () => void
}) {
  return <OperationDialog trigger={trigger} heading={heading} description={description}>
    <DialogFooter>
      <DialogClose asChild><OperationAction variant="outline">取消</OperationAction></DialogClose>
      <DialogClose asChild><OperationAction variant="destructive" onClick={onConfirm}>{confirmLabel}</OperationAction></DialogClose>
    </DialogFooter>
  </OperationDialog>
}

interface EditorActionsProps {
  onCancel: () => void
  cancelDisabled?: boolean
  cancelLabel?: string
  cancelSize?: 'sm'
  className?: string
  children: ReactNode
}

export function EditorActions({ onCancel, cancelDisabled, cancelLabel = '取消', cancelSize, className, children }: EditorActionsProps) {
  return <DialogFooter className={className}>
    <OperationAction variant="outline" size={cancelSize} disabled={cancelDisabled} onClick={onCancel}>{cancelLabel}</OperationAction>
    {children}
  </DialogFooter>
}
