import type { TemplateDraft, TemplateEditorView } from '@miobridge/core'
import { ActionLink, OperationAction } from '@/components/shared/OperationAction'
import { CheckField } from '@/components/shared/EditorFields'

type Line = TemplateEditorView['lines'][number]
const healthLabel = { reachable: '连通', unreachable: '不连通', untested: '未检测' }

export function lineName(line: Line) {
  return `${line.name} · ${line.protocol} · ${line.id.slice(-8)}`
}

export function selectedLine(line: Line, draft: TemplateDraft) {
  return draft.overrides[line.id] ?? line.defaultSelected
}

interface LinesProps {
  lines: Line[]
  draft: TemplateDraft
  onChange: (draft: TemplateDraft) => void
}

export function LinesEditor({ lines, draft, onChange }: LinesProps) {
  const byOwner = new Map<string, Line[]>()
  for (const line of lines) {
    const key = line.kind + ':' + line.ownerId
    const group = byOwner.get(key)
    if (group) group.push(line)
    else byOwner.set(key, [line])
  }

  function select(changed: Line[], value: boolean | null) {
    const overrides = { ...draft.overrides }
    const removed = new Set<string>()
    for (const line of changed) {
      if (value === null) delete overrides[line.id]
      else overrides[line.id] = value
      if (!(value ?? line.defaultSelected)) removed.add(line.id)
    }
    const groups = removed.size ? draft.groups.map(group => ({
      ...group, members: group.members.filter(member => !removed.has(member)),
    })) : draft.groups
    onChange({ ...draft, overrides, groups })
  }

  return <div className="space-y-4">
    <div className="flex flex-wrap items-center justify-between gap-2">
      <p className="text-sm text-muted-foreground">已选 {lines.filter(line => selectedLine(line, draft)).length} / {lines.length} 条线路</p>
      <ActionLink size="sm" variant="link" to="/sources">管理外部订阅源</ActionLink>
    </div>
    {!lines.length && <p className="rounded-xl bg-muted p-4 text-sm">暂无可选线路。可先在外部订阅源刷新线路清单，或接入提供线路的服务器。</p>}
    {[...byOwner].map(([key, members]) => {
      const owner = members[0]
      const count = members.filter(line => selectedLine(line, draft)).length
      return <fieldset key={key} className="mb-card min-w-0 space-y-3 p-4">
        <legend className="px-1 font-semibold">{owner.kind === 'server' ? '服务器' : '外部订阅源'} · {owner.ownerName}</legend>
        <div className="flex items-center gap-2">
          <CheckField label={`选择${owner.ownerName}的全部线路`} checked={count === 0 ? false : count === members.length ? true : 'indeterminate'}
            onCheckedChange={checked => select(members, checked === true)} />
          <span className="text-xs text-muted-foreground">{count} / {members.length}</span>
        </div>
        <ul className="divide-y">
          {members.map(line => {
            const manual = Object.hasOwn(draft.overrides, line.id)
            const label = lineName(line)
            return <li key={line.id} className="flex flex-wrap items-center justify-between gap-2 py-2">
              <div className="min-w-0">
                <div className="flex items-center gap-2 break-all"><CheckField label={label} checked={selectedLine(line, draft)}
                  onCheckedChange={checked => select([line], checked === true)} /></div>
                <p className="mt-1 text-xs text-muted-foreground">
                  {manual ? '手动选择' : '自动选择'} · {healthLabel[line.health]}
                  {line.checkedAt && <> · 主控 · <time dateTime={line.checkedAt}>{new Date(line.checkedAt).toLocaleString('zh-CN')}</time></>}
                </p>
              </div>
              {manual && <OperationAction size="sm" variant="ghost" aria-label={`恢复${label}自动选择`} onClick={() => select([line], null)}>恢复自动</OperationAction>}
            </li>
          })}
        </ul>
      </fieldset>
    })}
  </div>
}
