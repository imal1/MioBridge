import { useState } from 'react'
import type { TemplateDraft, TemplateEditorView } from '@/lib/templateTypes'
import { CheckField, ChoiceField, TextField } from '@/components/shared/EditorFields'
import { OperationAction } from '@/components/shared/OperationAction'
import { OperationDialog } from '@/components/shared/OperationDialog'
import { builtinOutbounds } from './choices'

const ruleTypes = ['DOMAIN', 'DOMAIN-SUFFIX', 'DOMAIN-KEYWORD', 'IP-CIDR', 'IP-CIDR6', 'GEOIP', 'GEOSITE', 'PROCESS-NAME', 'DST-PORT']

function TargetOptions({ available, current }: { available: string[]; current: string }) {
  return <>
    {current && !available.includes(current) && <option value={current}>{current}（当前不可用）</option>}
    {available.map(target => <option key={target}>{target}</option>)}
  </>
}

function simpleRule(rule: string) {
  const [type, value, target, option, ...rest] = rule.split(',')
  if (!ruleTypes.includes(type) || !value || !target || rest.length || (option && option !== 'no-resolve')) return null
  return { type, value, target, noResolve: option === 'no-resolve' }
}

interface RulesProps {
  draft: TemplateDraft
  rulePacks: TemplateEditorView['rulePacks']
  onChange: (draft: TemplateDraft) => void
}

export function RulesEditor({ draft, rulePacks, onChange }: RulesProps) {
  const available = [...new Set([...builtinOutbounds, ...draft.groups.filter(group => group.enabled).map(group => group.name)])]
  const [type, setType] = useState('DOMAIN')
  const [value, setValue] = useState('')
  const [target, setTarget] = useState('DIRECT')
  const [noResolve, setNoResolve] = useState(false)
  const [index, setIndex] = useState<number | null>(null)
  const [error, setError] = useState('')
  const usesIp = type === 'GEOIP' || type === 'IP-CIDR' || type === 'IP-CIDR6'

  function applyRule() {
    const match = value.trim()
    if (!match || /[,\r\n]/.test(match)) { setError('填写一个匹配值，不能含逗号或换行。'); return }
    if (!available.includes(target)) { setError('请选择可用的例外规则目标。'); return }
    const rule = [type, match, target, ...(usesIp && noResolve ? ['no-resolve'] : [])].join(',')
    const rules = index === null ? [rule, ...draft.rules] : draft.rules.map((existing, i) => i === index ? rule : existing)
    onChange({ ...draft, rules })
    setIndex(null); setValue(''); setError('')
  }

  return <div className="space-y-5">
    <section className="space-y-3" aria-label="例外规则">
      <h2 className="font-semibold">优先匹配的例外</h2>
      <form className="mb-card grid gap-3 p-4 sm:grid-cols-3" onSubmit={e => { e.preventDefault(); applyRule() }}>
        <div className="grid gap-1"><ChoiceField label="匹配方式" value={type} onChange={e => setType(e.target.value)}>
          {ruleTypes.map(type => <option key={type}>{type}</option>)}
        </ChoiceField></div>
        <div className="grid gap-1"><TextField label="匹配值" required value={value} onChange={e => setValue(e.target.value)} /></div>
        <div className="grid gap-1"><ChoiceField label="例外规则目标" value={target} onChange={e => setTarget(e.target.value)}>
          <TargetOptions available={available} current={target} />
        </ChoiceField></div>
        {usesIp && <div className="flex items-center gap-2"><CheckField label="跳过 DNS 解析" checked={noResolve} onCheckedChange={v => setNoResolve(v === true)} /></div>}
        <div className="flex flex-wrap gap-2 sm:col-span-3">
          <OperationAction type="submit" size="sm">{index === null ? '添加例外' : '应用修改'}</OperationAction>
          {index !== null && <OperationAction size="sm" variant="outline" onClick={() => { setIndex(null); setValue(''); setError('') }}>取消编辑</OperationAction>}
        </div>
        {error && <p role="alert" className="text-sm text-destructive sm:col-span-3">{error}</p>}
      </form>
      {draft.rules.length > 0 && <ol className="space-y-1">
        {draft.rules.map((rule, i) => <li key={i} className="flex flex-wrap items-center justify-between gap-2 border-b py-1">
          <code className="min-w-0 flex-1 break-all text-xs">{rule}</code>
          <span className="flex gap-1">
            {simpleRule(rule) && <OperationAction size="sm" variant="ghost" aria-label={`编辑第 ${i + 1} 条例外`} onClick={() => {
              const item = simpleRule(rule)!
              setIndex(i); setType(item.type); setValue(item.value); setTarget(item.target); setNoResolve(item.noResolve); setError('')
            }}>编辑</OperationAction>}
            <OperationAction size="sm" variant="ghost" aria-label={`删除第 ${i + 1} 条例外`} onClick={() => {
              onChange({ ...draft, rules: draft.rules.filter((_, n) => n !== i) })
              if (index === i) { setIndex(null); setValue('') }
              else if (index !== null && index > i) setIndex(index - 1)
            }}>删除</OperationAction>
          </span>
        </li>)}
      </ol>}
    </section>
    <section className="space-y-2" aria-label="规则包">
      <h2 className="font-semibold">规则包</h2>
      {rulePacks.map(pack => {
        const selected = draft.packs.find(p => p.id === pack.id)
        return <div key={pack.id} className="mb-card flex flex-wrap items-center gap-3 p-4">
          <div className="flex items-center gap-2"><CheckField label={pack.name} checked={!!selected} onCheckedChange={v => {
            onChange({ ...draft, packs: v === true ? [...draft.packs, { id: pack.id, target: pack.target }] : draft.packs.filter(p => p.id !== pack.id) })
          }} /></div>
          <OperationDialog heading={pack.name} description={`系统规则包，共 ${pack.rules.length} 条规则。`}
            trigger={<OperationAction size="sm" variant="outline" aria-label={`查看${pack.name}的规则`}>查看内容</OperationAction>}>
            <ul className="max-h-72 space-y-1 overflow-auto text-sm">{pack.rules.map((rule, i) => <li key={i}><code className="break-all">{rule}</code></li>)}</ul>
          </OperationDialog>
          {selected && <div className="grid gap-1"><ChoiceField label={`${pack.name}目标`} value={selected.target} onChange={e => {
            onChange({ ...draft, packs: draft.packs.map(p => p.id === pack.id ? { ...p, target: e.target.value } : p) })
          }}><TargetOptions available={available} current={selected.target} /></ChoiceField></div>}
        </div>
      })}
    </section>
    <div className="grid max-w-md gap-1"><ChoiceField label="兜底规则目标" value={draft.fallback} onChange={e => onChange({ ...draft, fallback: e.target.value })}>
      <TargetOptions available={available} current={draft.fallback} />
    </ChoiceField></div>
  </div>
}
