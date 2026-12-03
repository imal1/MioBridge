import { useId } from 'react'
import { Eraser } from 'lucide-react'
import { Label } from '@/components/ui/label'
import { Textarea } from '@/components/ui/textarea'
import { OperationAction } from './OperationAction'

export function SourceTextEditor({ value, onChange, onClear }: {
  value: string; onChange: (value: string) => void; onClear: () => void
}) {
  const id = useId()
  return <div className="flex flex-col min-h-0">
    <div className="flex items-center justify-between mb-2.5">
      <Label htmlFor={id}>原始订阅文本</Label>
      <OperationAction
        variant="outline"
        size="sm"
        onClick={onClear}
        disabled={!value}
        className="gap-1.5 rounded-lg text-xs h-8"
      >
        <Eraser className="w-3.5 h-3.5" />
        清空
      </OperationAction>
    </div>
    <Textarea
      id={id}
      className="flex-1 min-h-40 lg:min-h-80 font-mono text-sm resize-none rounded-xl"
      value={value}
      onChange={(e) => onChange(e.target.value)}
      placeholder="粘贴包含节点链接的原始文本，支持 vmess://, ss://, trojan:// 等协议..."
    />
    <p className="text-[11px] text-[var(--muted-foreground)] mt-1.5">
      支持 vmess:// · ss:// · trojan:// · vless:// · hysteria2:// · tuic://
    </p>
  </div>
}
