import { useId, type ComponentProps, type ReactNode } from 'react'
import { Input } from '@/components/ui/input'
import { Select } from '@/components/ui/select'
import { Label } from '@/components/ui/label'
import { Checkbox } from '@/components/ui/checkbox'

type FieldLabel = { label: ReactNode; hideLabel?: boolean }

export function TextField({ label, hideLabel, id, ...props }: ComponentProps<typeof Input> & FieldLabel) {
  const generated = useId()
  const fieldId = id ?? generated
  return <>
    <Label htmlFor={fieldId} className={hideLabel ? 'sr-only' : undefined}>{label}</Label>
    <Input id={fieldId} {...props} />
  </>
}

export function ChoiceField({ label, hideLabel, id, ...props }: ComponentProps<typeof Select> & FieldLabel) {
  const generated = useId()
  const fieldId = id ?? generated
  return <>
    <Label htmlFor={fieldId} className={hideLabel ? 'sr-only' : undefined}>{label}</Label>
    <Select id={fieldId} {...props} />
  </>
}

export function CheckField({ label, hideLabel, id, ...props }: ComponentProps<typeof Checkbox> & FieldLabel) {
  const generated = useId()
  const fieldId = id ?? generated
  return <>
    <Checkbox id={fieldId} {...props} />
    <Label htmlFor={fieldId} className={hideLabel ? 'sr-only' : undefined}>{label}</Label>
  </>
}

export function CheckOption({ label, children, id, ...props }: ComponentProps<typeof Checkbox> & { label: string }) {
  const generated = useId()
  const fieldId = id ?? generated
  return <Label htmlFor={fieldId} className="flex cursor-pointer items-start gap-4 rounded-2xl border bg-card p-4 leading-normal">
    <Checkbox id={fieldId} aria-label={label} {...props} />
    {children}
  </Label>
}
