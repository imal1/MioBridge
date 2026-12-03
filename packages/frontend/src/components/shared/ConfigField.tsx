import { Card, CardContent } from '@/components/ui/card'
import { Checkbox } from '@/components/ui/checkbox'
import { Input } from '@/components/ui/input'
import { Select } from '@/components/ui/select'
import { Label } from '@/components/ui/label'
import { Badge } from '@/components/ui/badge'

export interface FieldDefinition {
  path: string
  type: 'string' | 'number' | 'boolean' | 'string[]' | 'number[]'
  restartRequired: boolean
  minimum?: number
  maximum?: number
  allowed?: string[]
}

export function ConfigField({ field, value, effectiveValue, changed, issue, onChange }: {
  field: FieldDefinition; value: string; effectiveValue: unknown; changed: boolean
  issue?: { message: string }; onChange: (value: string) => void
}) {
  const id = 'config-' + field.path
  const description = id + '-description'
  const inputProps = { id, 'aria-describedby': description, 'aria-invalid': Boolean(issue) }
  return (
    <Card role="group">
      <CardContent className="space-y-2 p-4">
        <div className="flex items-start justify-between gap-2">
          <Label htmlFor={id} className="break-all font-mono">{field.path}</Label>
          <Badge variant={changed ? 'default' : 'secondary'} className="shrink-0">
            {changed ? '已修改' : field.restartRequired ? '需重启' : '可热应用'}
          </Badge>
        </div>
        {field.type === 'boolean' ? (
          <div className="flex items-center gap-2">
            <Checkbox {...inputProps} aria-label={field.path} checked={value === 'true'} onCheckedChange={checked => onChange(String(checked === true))} />
            <Label htmlFor={id}>启用</Label>
          </div>
        ) : field.allowed ? (
          <Select {...inputProps} value={value} onChange={event => onChange(event.target.value)}>
            {field.allowed.map(option => <option key={option} value={option}>{option}</option>)}
          </Select>
        ) : (
          <Input {...inputProps} type={field.type === 'number' ? 'number' : 'text'}
            min={field.minimum} max={field.maximum} value={value}
            placeholder={field.type.endsWith('[]') ? '用逗号分隔多个值' : '未设置'}
            onChange={event => onChange(event.target.value)} className="font-mono" />
        )}
        <div id={description} className="break-all text-xs text-muted-foreground">
          {issue && <p className="text-destructive">{issue.message}</p>}
          <p>生效：{JSON.stringify(effectiveValue) ?? '未设置'}</p>
        </div>
      </CardContent>
    </Card>
  )
}
