import { useState } from 'react'
import type { TemplateDraft, TemplateEditorView, TemplateGroup } from '@/lib/templateTypes'
import { CheckField, ChoiceField, TextField } from '@/components/shared/EditorFields'
import { OperationAction } from '@/components/shared/OperationAction'
import { ConfirmOperation, OperationDialog } from '@/components/shared/OperationDialog'
import { lineName, selectedLine } from './LinesEditor'
import { builtinOutbounds } from './choices'

const modes = { select: '手动选择', 'url-test': '自动选择', fallback: '故障转移', 'load-balance': '负载均衡', relay: '中继' }

function ModeOptions({ value }: { value: string }) {
  return <>
    {!Object.hasOwn(modes, value) && <option value={value}>{value}</option>}
    {Object.entries(modes).map(([mode, label]) => <option key={mode} value={mode}>{label}</option>)}
  </>
}

interface GroupsProps {
  draft: TemplateDraft
  presets: TemplateGroup[]
  lines: TemplateEditorView['lines']
  onChange: (draft: TemplateDraft) => void
}

export function GroupsEditor({ draft, presets, lines, onChange }: GroupsProps) {
  const [name, setName] = useState('')
  const [mode, setMode] = useState('select')
  const [error, setError] = useState('')
  const [editing, setEditing] = useState<string | null>(null)
  const presetNames = new Set(presets.map(group => group.name))
  const group = draft.groups.find(item => item.name === editing)
  const selected = lines.filter(line => selectedLine(line, draft))
  const selectedIds = new Set(selected.map(line => line.id))
  const otherMembers = [...builtinOutbounds, ...draft.groups.filter(item => item.enabled && item.name !== editing).map(item => item.name)]
  const missingMembers = group?.members.filter(member => member !== '*' && !selectedIds.has(member) && !otherMembers.includes(member)) ?? []

  function update(next: TemplateGroup) {
    onChange({ ...draft, groups: draft.groups.map(item => item.name === next.name ? next : item) })
  }
  function create() {
    const trimmed = name.trim()
    if (!trimmed || trimmed === '*' || draft.groups.some(item => item.name === trimmed) || builtinOutbounds.includes(trimmed)) {
      setError('请输入唯一的策略组名称。'); return
    }
    onChange({ ...draft, groups: [...draft.groups, { name: trimmed, type: mode, enabled: true, members: [] }] })
    setError(''); setName(''); setEditing(trimmed)
  }
  function setMember(member: string, checked: boolean, isLine = false) {
    if (!group) return
    const members = new Set(group.members)
    if (isLine && members.delete('*')) {
      for (const id of selectedIds) members.add(id)
    }
    if (checked) members.add(member)
    else members.delete(member)
    update({ ...group, members: [...members] })
  }

  return <div className="space-y-4">
    <form className="mb-card flex flex-wrap items-end gap-3 p-4" onSubmit={event => { event.preventDefault(); create() }}>
      <div className="grid min-w-0 grow gap-1"><TextField label="新组名称" value={name} required onChange={e => setName(e.target.value)} /></div>
      <div className="grid gap-1"><ChoiceField label="新组工作方式" value={mode} onChange={e => setMode(e.target.value)}><ModeOptions value={mode} /></ChoiceField></div>
      <OperationAction size="sm" type="submit">新建策略组</OperationAction>
      {error && <p role="alert" className="w-full text-sm text-destructive">{error}</p>}
    </form>

    <div className="flex flex-wrap items-center justify-between gap-2">
      <p className="text-sm text-muted-foreground">停用或删除策略组后，请调整引用它的策略组和规则。</p>
      <ConfirmOperation heading="恢复系统预置策略组？" description="现有策略组（含自建组）将全部替换为系统预置组，保存模板后生效。"
        trigger={<OperationAction size="sm" variant="outline">重置全部策略组</OperationAction>}
        confirmLabel="确认重置" onConfirm={() => {
          setEditing(null)
          onChange({ ...draft, resetGroups: true, groups: presets.map(item => ({ ...item, members: [...item.members] })) })
        }} />
    </div>
    {draft.groups.length === 0 && <p className="rounded-xl bg-muted p-4 text-sm">暂无策略组，可新建或恢复系统预置组。</p>}
    <ul className="space-y-2">
      {draft.groups.map(item => <li key={item.name} className="mb-card flex flex-wrap items-center justify-between gap-3 p-3">
        <div className="min-w-0">
          <div className="flex items-center gap-2 break-all"><CheckField label={`启用${item.name}`} checked={item.enabled} onCheckedChange={checked => update({ ...item, enabled: checked === true })} /></div>
          <p className="mt-1 text-xs text-muted-foreground">{presetNames.has(item.name) ? '系统预置' : '自定义'} · {modes[item.type as keyof typeof modes] ?? item.type}</p>
        </div>
        <div className="flex gap-1">
          <OperationAction size="sm" variant="outline" aria-label={`编辑${item.name}`} onClick={() => setEditing(item.name)}>编辑</OperationAction>
          <OperationAction size="sm" variant="ghost" aria-label={`删除${item.name}`} onClick={() => onChange({ ...draft, groups: draft.groups.filter(other => other.name !== item.name) })}>删除</OperationAction>
        </div>
      </li>)}
    </ul>
    <OperationDialog open={!!group} onOpenChange={open => { if (!open) setEditing(null) }} heading={`编辑${editing ?? '策略组'}`} description="选择分组的工作方式与成员。">
      {group && <>
        <div className="grid gap-1"><ChoiceField label="工作方式" value={group.type} onChange={e => update({ ...group, type: e.target.value })}>
          <ModeOptions value={group.type} /></ChoiceField></div>
        <fieldset className="space-y-2">
          <legend className="mb-1 font-semibold">线路成员</legend>
          <div className="flex gap-2"><CheckField label="跟随全部已选线路" checked={group.members.includes('*')} onCheckedChange={checked => {
            const members = group.members.filter(value => value !== '*' && !selectedIds.has(value))
            update({ ...group, members: checked === true ? [...members, '*'] : members })
          }} /></div>
          {selected.map(line => <div key={line.id} className="flex gap-2 break-all">
            <CheckField label={`${line.ownerName} · ${lineName(line)}`} checked={group.members.includes('*') || group.members.includes(line.id)}
              onCheckedChange={checked => setMember(line.id, checked === true, true)} />
          </div>)}
          {!selected.length && <p className="text-sm text-muted-foreground">请先在「节点」勾选线路。</p>}
        </fieldset>
        <fieldset className="space-y-2">
          <legend className="mb-1 font-semibold">其他出站与策略组</legend>
          {[...otherMembers, ...missingMembers].map(member => <div key={member} className="flex gap-2">
            <CheckField label={missingMembers.includes(member) ? `${member}（当前不可用）` : member}
              checked={group.members.includes(member)} onCheckedChange={checked => setMember(member, checked === true)} />
          </div>)}
        </fieldset>
        <OperationAction size="sm" onClick={() => setEditing(null)}>完成</OperationAction>
      </>}
    </OperationDialog>
  </div>
}
