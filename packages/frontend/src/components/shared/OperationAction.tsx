import { forwardRef, type ComponentProps } from 'react'
import { Link, type LinkProps } from 'react-router-dom'
import { Button, buttonVariants, type ButtonProps } from '@/components/ui/button'

// Explicit submit actions opt in. Commands embedded in an editor must never submit its form.
export const OperationAction = forwardRef<HTMLButtonElement, Omit<ButtonProps, 'asChild'> & { pending?: boolean }>(
  function OperationAction({ pending, disabled, type = "button", ...props }, ref) {
    return <Button {...props} ref={ref} type={type}
      disabled={disabled || pending} aria-busy={pending || undefined} />
  },
)

type ActionLinkProps = Pick<ButtonProps, 'variant' | 'size'> & (
  | (LinkProps & { href?: never })
  | (ComponentProps<'a'> & { to?: never })
)

export function ActionLink({ variant, size, className, ...link }: ActionLinkProps) {
  const classes = buttonVariants({ variant, size, className })
  return link.to !== undefined
    ? <Link {...link} className={classes} />
    : <a {...link} className={classes} />
}
