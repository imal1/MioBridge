import { useRef, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import type { TemplateDraft } from '@/lib/templateTypes'
import { Terminal, TerminalContent } from '@/components/ai-elements/terminal'
import { OperationAction } from '@/components/shared/OperationAction'
import { OperationDialog } from '@/components/shared/OperationDialog'
import { OperationNotice } from '@/components/shared/OperationNotice'
import { SectionTabs } from '@/components/shared/SectionTabs'
import { GroupsEditor } from '@/components/template/GroupsEditor'
import { LinesEditor } from '@/components/template/LinesEditor'
import { RulesEditor } from '@/components/template/RulesEditor'
import { apiService, type ApiResponse } from '@/lib/api'
import { errorMessage } from '@/lib/errorMessage'
import { queryKeys } from '@/lib/queries'
import { useTemplateDraft, useSaveTemplateDraft } from '@/lib/templateDraft'

const sections = [{ key: 'lines', label: '节点' }, { key: 'groups', label: '策略组' }, { key: 'rules', label: '规则' }]
function result<T>(response: ApiResponse<T>, fallback: string): T {
  if (!response.success || response.data === undefined) throw new Error(errorMessage(response.error, fallback))
  return response.data
}

export default function TemplateEditorPage() {
  const template = useQuery({
    queryKey: queryKeys.template, staleTime: 0, refetchOnMount: 'always',
    queryFn: async () => result(await apiService.readTemplate(), '读取模板失败'),
  })
  const { draft, edit: setDraft } = useTemplateDraft()
  const { save, saving } = useSaveTemplateDraft()
  const [tab, setTab] = useState('lines')
  const [preview, setPreview] = useState<string | null>(null)
  const [message, setMessage] = useState('')
  const [error, setError] = useState('')
  const [action, setAction] = useState<'preview' | 'save' | null>(null)
  const busy = useRef(false)
  const view = template.data
  const current = draft ?? view?.draft

  function edit(next: TemplateDraft) {
    setDraft(next); setMessage(''); setError('')
  }
  async function run(operation: 'preview' | 'save') {
    if (!current || busy.current) return
    busy.current = true
    setAction(operation); setMessage(''); setError('')
    try {
      if (operation === 'preview') {
        const checked = result(await apiService.previewTemplate(current), '模板校验失败')
        setPreview(checked.preview)
        return
      }
      await save(current)
      setMessage('模板已保存。')
    } catch (cause) { setError(errorMessage(cause, '模板操作失败')) }
    finally { busy.current = false; setAction(null) }
  }

  return <section className="max-w-5xl space-y-4">
    <header className="space-y-1">
      <h1 className="text-2xl font-bold">订阅模板</h1>
      {view && <p className="text-sm text-muted-foreground">{view.origin === 'user' ? '当前模板来自 template.user.yaml。' : '当前使用系统默认模板。保存后写入 template.user.yaml。'}</p>}
    </header>
    {template.isPending && <p role="status">正在读取模板…</p>}
    {template.isError && <OperationNotice variant="destructive">
      {errorMessage(template.error, '读取模板失败')} <OperationAction size="sm" variant="outline" onClick={() => void template.refetch()}>重试</OperationAction>
    </OperationNotice>}
    {current && view && <>
      <fieldset disabled={action !== null || saving} className="min-w-0 space-y-4">
        <SectionTabs label="模板编辑" sections={sections} value={tab} onValueChange={setTab} panelClassName="pt-3">
          {section => {
            if (section.key === 'lines') return <LinesEditor lines={view.lines} draft={current} onChange={edit} />
            if (section.key === 'groups') return <GroupsEditor draft={current} presets={view.presets} lines={view.lines} onChange={edit} />
            return <RulesEditor draft={current} rulePacks={view.rulePacks} onChange={edit} />
          }}
        </SectionTabs>
        <div className="flex flex-wrap items-center gap-2 border-t pt-4">
          <OperationAction variant="outline" size="sm" pending={action === 'preview'} onClick={() => void run('preview')}>校验并预览</OperationAction>
          <OperationAction variant="outline" size="sm" pending={action === 'save'} onClick={() => void run('save')}>保存模板</OperationAction>
          {draft && <span className="text-sm text-muted-foreground">有未保存的修改，生成订阅时会自动保存。</span>}
        </div>
      </fieldset>
      {message && <OperationNotice variant="success">{message}</OperationNotice>}
      {error && <OperationNotice variant="destructive">{error}</OperationNotice>}
    </>}
    <OperationDialog open={preview !== null} onOpenChange={open => { if (!open) setPreview(null) }}
      className="max-w-3xl" heading="模板预览" description="展示校验后的线路名称、协议、策略组和规则。线路凭据已隐藏。">
      <Terminal output={preview ?? ''} autoScroll={false}><TerminalContent className="max-h-[60vh]" /></Terminal>
    </OperationDialog>
  </section>
}
