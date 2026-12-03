import { useRef, useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import type { TemplateDraft } from '@/lib/templateTypes'
import { Terminal, TerminalContent } from '@/components/ai-elements/terminal'
import { ActionLink, OperationAction } from '@/components/shared/OperationAction'
import { OperationDialog } from '@/components/shared/OperationDialog'
import { OperationNotice } from '@/components/shared/OperationNotice'
import { SectionTabs } from '@/components/shared/SectionTabs'
import { GroupsEditor } from '@/components/template/GroupsEditor'
import { LinesEditor } from '@/components/template/LinesEditor'
import { RulesEditor } from '@/components/template/RulesEditor'
import { apiService, type ApiResponse } from '@/lib/api'
import { errorMessage, subscriptionErrorMessage } from '@/lib/errorMessage'
import { queryKeys, useStartSubscriptionJob } from '@/lib/queries'

const sections = [{ key: 'lines', label: '节点' }, { key: 'groups', label: '策略组' }, { key: 'rules', label: '规则' }]
function result<T>(response: ApiResponse<T>, fallback: string): T {
  if (!response.success || response.data === undefined) throw new Error(errorMessage(response.error, fallback))
  return response.data
}

export default function TemplateEditorPage() {
  const client = useQueryClient()
  const template = useQuery({
    queryKey: queryKeys.template, staleTime: 0, refetchOnMount: 'always',
    queryFn: async () => result(await apiService.readTemplate(), '读取模板失败'),
  })
  const startJob = useStartSubscriptionJob()
  const [tab, setTab] = useState('lines')
  const [draft, setDraft] = useState<TemplateDraft | null>(null)
  const [preview, setPreview] = useState<string | null>(null)
  const [message, setMessage] = useState('')
  const [error, setError] = useState('')
  const [jobId, setJobId] = useState('')
  const [action, setAction] = useState<'preview' | 'save' | 'publish' | null>(null)
  const busy = useRef(false)
  const view = template.data
  const current = draft ?? view?.draft

  function edit(next: TemplateDraft) {
    setDraft(next); setMessage(''); setError(''); setJobId('')
  }
  async function run(operation: 'preview' | 'save' | 'publish') {
    if (!current || busy.current) return
    busy.current = true
    setAction(operation); setMessage(''); setError(''); setJobId('')
    try {
      if (operation === 'preview') {
        const checked = result(await apiService.previewTemplate(current), '模板校验失败')
        setPreview(checked.preview)
        return
      }
      const saved = result(await apiService.saveTemplate(current), '保存模板失败')
      await client.cancelQueries({ queryKey: queryKeys.template })
      client.setQueryData(queryKeys.template, saved)
      setDraft(null); setMessage('模板已保存。')
      void client.invalidateQueries({ queryKey: queryKeys.effectiveConfig })
      if (operation === 'publish') {
        try {
          const job = result(await startJob.mutateAsync(), '未能创建订阅生成任务')
          if (!job.jobId) throw new Error('未能确认订阅生成任务，请查看任务历史。')
          setJobId(job.jobId); setMessage('模板已保存，已创建订阅生成任务。')
        } catch (cause) { setError(subscriptionErrorMessage(cause, '未能创建订阅生成任务')) }
      }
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
      <fieldset disabled={action !== null} className="min-w-0 space-y-4">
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
          <OperationAction size="sm" pending={action === 'publish'} onClick={() => void run('publish')}>保存并更新订阅</OperationAction>
          {draft && <span className="text-sm text-muted-foreground">有未保存的修改</span>}
        </div>
      </fieldset>
      {message && <OperationNotice variant="success">{message} {jobId && <ActionLink size="sm" variant="link" to="/manage/jobs">查看生成任务</ActionLink>}</OperationNotice>}
      {error && <OperationNotice variant="destructive">{error}</OperationNotice>}
    </>}
    <OperationDialog open={preview !== null} onOpenChange={open => { if (!open) setPreview(null) }}
      className="max-w-3xl" heading="模板预览" description="展示校验后的线路名称、协议、策略组和规则。线路凭据已隐藏。">
      <Terminal output={preview ?? ''} autoScroll={false}><TerminalContent className="max-h-[60vh]" /></Terminal>
    </OperationDialog>
  </section>
}
