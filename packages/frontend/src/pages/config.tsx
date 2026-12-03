import { SectionTabs } from '@/components/shared/SectionTabs'
import { OperationNotice } from '@/components/shared/OperationNotice'
import { ConfirmOperation } from '@/components/shared/OperationDialog'
import { DetailPanel } from '@/components/shared/DetailPanel'
import { ActionLink, OperationAction } from '@/components/shared/OperationAction'
import type { ConfigFieldDefinition } from '@/lib/types'
import { ConfigField } from '@/components/shared/ConfigField'
import { errorMessage as displayError } from '@/lib/errorMessage'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { CircleAlert, CircleCheck, LoaderCircle, TriangleAlert } from 'lucide-react'
import { toast } from 'sonner'
import { apiService } from '@/lib/api'
import { withBasePath } from '@/lib/basePath'
import { useConfigSchema, useEffectiveConfig, usePatchConfigValues, useRestoreConfig } from '@/lib/queries'
import type { FrontendConfig } from '@/lib/configApi'
import PageHeader from '@/components/shared/PageHeader'

interface ConfigPageProps {
  initialConfigs?: string[]
  frontendConfig?: Partial<FrontendConfig> | null
  initialError?: string | null
}


const FALLBACK_SCHEMA: ConfigFieldDefinition[] = [{ path: 'protocols.sing_box_configs', type: 'string[]', restartRequired: false }]
const GROUPS = [
  { key: 'app', label: '应用' }, { key: 'network', label: '网络' }, { key: 'protocols', label: '协议' },
  { key: 'binaries', label: '二进制' }, { key: 'directories', label: '目录' }, { key: 'subscription', label: '订阅' },
  { key: 'deployment', label: '部署' }, { key: 'notifications', label: '通知' }, { key: 'logs', label: '日志' },
] as const

function valueAt(source: Record<string, unknown>, path: string): unknown {
  let value: unknown = source
  for (const part of path.split('.')) {
    if (!value || typeof value !== 'object' || Array.isArray(value)) return undefined
    value = (value as Record<string, unknown>)[part]
  }
  return value
}
function setAt(source: Record<string, unknown>, path: string, value: unknown) {
  const parts = path.split('.')
  let target = source
  for (const part of parts.slice(0, -1)) {
    if (!target[part] || typeof target[part] !== 'object' || Array.isArray(target[part])) target[part] = {}
    target = target[part] as Record<string, unknown>
  }
  target[parts.at(-1)!] = value
}
function inputValue(value: unknown, type: ConfigFieldDefinition['type']): string {
  if (type.endsWith('[]')) return Array.isArray(value) ? value.join(', ') : ''
  return value === undefined || value === null ? '' : String(value)
}
function parseInput(value: string, field: ConfigFieldDefinition): unknown {
  if (field.type === 'number') return value.trim() ? Number(value) : null
  if (field.type === 'number[]') return value.trim() ? value.split(',').map(i => i.trim() && Number.isFinite(Number(i)) ? Number(i) : null) : []
  if (field.type === 'string[]') return value.split(',').map(i => i.trim()).filter(Boolean)
  return value
}


export default function ConfigPage({ initialConfigs, frontendConfig, initialError = null }: ConfigPageProps = {}) {
  const initialDocument = useMemo<Record<string, unknown>>(() => initialConfigs === undefined ? {} : {
    app: frontendConfig?.app || {}, protocols: { sing_box_configs: initialConfigs },
  }, [frontendConfig, initialConfigs])
  const [schema, setSchema] = useState<ConfigFieldDefinition[]>(initialConfigs === undefined ? [] : FALLBACK_SCHEMA)
  const [effective, setEffective] = useState<Record<string, unknown>>(initialDocument)
  const [draft, setDraft] = useState<Record<string, string>>({})
  const [configPath, setConfigPath] = useState('')
  const [error, setError] = useState<string | null>(initialError)
  const [message, setMessage] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const [validating, setValidating] = useState(false)
  const [issues, setIssues] = useState<Array<{ path: string; message: string }>>([])
  const [restartPending, setRestartPending] = useState(false)
  const [tab, setTab] = useState<string | null>(null)
  const live = initialConfigs === undefined
  const schemaQuery = useConfigSchema({ enabled: live })
  const effectiveQuery = useEffectiveConfig({ enabled: live })
  const patchConfig = usePatchConfigValues()
  const restoreConfigMutation = useRestoreConfig()

  const applyLoaded = useCallback((fields: ConfigFieldDefinition[], config: Record<string, unknown>, path: string) => {
    setSchema(fields); setEffective(config); setConfigPath(path)
    setDraft(Object.fromEntries(fields.map(f => [f.path, inputValue(valueAt(config, f.path), f.type)])))
  }, [])

  useEffect(() => {
    if (!live || !schemaQuery.data || !effectiveQuery.data) return
    applyLoaded(schemaQuery.data, effectiveQuery.data.config, effectiveQuery.data.path)
  }, [live, schemaQuery.data, effectiveQuery.data, applyLoaded])

  useEffect(() => {
    if (initialConfigs !== undefined) setDraft({ 'protocols.sing_box_configs': initialConfigs.join(', ') })
  }, [initialConfigs])

  const loadError = live ? (schemaQuery.error ?? effectiveQuery.error)?.message ?? null : null

  const changes = useMemo(() => schema.flatMap(field => {
    const next = field.type === 'boolean' ? draft[field.path] === 'true' : parseInput(draft[field.path] ?? '', field)
    const before = valueAt(effective, field.path)
    return JSON.stringify(before) === JSON.stringify(next) ? [] : [{ path: field.path, before, after: next, restartRequired: field.restartRequired }]
  }), [draft, effective, schema])
  const dirty = changes.length > 0

  const groupsWithFields = GROUPS.filter(g => schema.some(f => f.path.startsWith(`${g.key}.`)))
  const activeTab = tab && groupsWithFields.some(g => g.key === tab) ? tab : groupsWithFields[0]?.key ?? 'app'
  const loading = live && !loadError && (schemaQuery.isPending || effectiveQuery.isPending)

  const buildDraftDocument = useCallback(() => {
    const document = structuredClone(effective)
    for (const change of changes) setAt(document, change.path, change.after)
    return document
  }, [changes, effective])

  const validate = useCallback(async () => {
    setError(null); setMessage(null); setIssues([]); setValidating(true)
    try {
      const response = await apiService.validateConfigSource(JSON.stringify(buildDraftDocument(), null, 2))
      if (!response.success || !response.data?.valid) {
        const problems = response.data?.issues ?? []
        setIssues(problems)
        setError(problems.map(i => `${i.path}: ${i.message}`).join('；') || displayError(response.error, '配置校验失败'))
        return
      }
      setMessage('当前草稿已通过完整 schema 校验'); toast.success('配置草稿校验通过')
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : '配置校验失败')
    } finally {
      setValidating(false)
    }
  }, [buildDraftDocument])

  const save = useCallback(async () => {
    if (!changes.length) return
    setSaving(true); setError(null); setMessage(null)
    try {
      const response = await patchConfig.mutateAsync(changes.map(({ path, after }) => ({ path, value: after })))
      if (!response.success || !response.data) throw new Error(displayError(response.error, '配置保存失败'))
      setRestartPending(response.data.restartRequired)
      setMessage(`已在一次原子替换中保存 ${changes.length} 个字段${response.data.restartRequired ? '；部分字段需要重启后生效' : '并生效'}`)
      toast.success('配置已原子保存')
    } catch (caught) { setError(caught instanceof Error ? caught.message : '配置保存失败') }
    finally { setSaving(false) }
  }, [changes, patchConfig])

  const restore = async () => {
    setError(null)
    try {
      const response = await restoreConfigMutation.mutateAsync()
      if (!response.success) throw new Error(displayError(response.error, '配置恢复失败'))
      toast.success('已恢复 last-good 配置')
    } catch (caught) { setError(caught instanceof Error ? caught.message : '配置恢复失败') }
  }

  const discard = () => {
    setDraft(Object.fromEntries(schema.map(f => [f.path, inputValue(valueAt(effective, f.path), f.type)])))
    setIssues([]); setError(null); setMessage(null)
  }

  function updateField(path: string, value: string) {
    setDraft(previous => ({ ...previous, [path]: value }))
    setIssues([]); setMessage(null); setError(null)
  }

  const diffSummary = changes.map(c => `${c.path} ${JSON.stringify(c.before)} → ${JSON.stringify(c.after)}`).join(' · ')

  return (
    <>
      <PageHeader
        title="配置"
        description={<>Schema 驱动的草稿、差异与单次原子保存。配置路径 <code className="break-all">{configPath || '~/.config/miobridge/config.yaml'}</code></>}
        actions={(
          <div className="flex flex-wrap gap-2">
            <OperationAction size="sm" variant="outline" onClick={validate} disabled={validating || loading}>
              {validating && <LoaderCircle aria-hidden="true" className="animate-spin" />}校验草稿
            </OperationAction>
            <ActionLink size="sm" variant="outline" href={withBasePath('/api/config/export')} download>导出脱敏配置</ActionLink>
            <ConfirmOperation trigger={<OperationAction size="sm" variant="outline" disabled={restoreConfigMutation.isPending}>恢复 last-good</OperationAction>} heading="恢复到上一次成功配置？" description="当前配置会保留为 pre-restore 备份。"
              confirmLabel="确认恢复" onConfirm={restore} />
          </div>
        )}
      />

      {effectiveQuery.data?.template && <p className="mb-3 text-sm text-muted-foreground">当前模板：{effectiveQuery.data.template}。可创建 template.user.yaml 自定义规则，升级时会保留。</p>}
      {(error ?? loadError) && (
        <OperationNotice variant="destructive" className="mb-3" heading={<><CircleAlert aria-hidden="true" size={16} />配置操作失败</>}>{error ?? loadError}</OperationNotice>
      )}
      {message && (
        <OperationNotice role="status" variant="success" className="mb-3" heading={<><CircleCheck aria-hidden="true" size={16} />配置结果</>}>{message}</OperationNotice>
      )}
      {restartPending && (
        <OperationNotice role="status" className="mb-3" heading={<><TriangleAlert aria-hidden="true" size={16} />存在待重启字段</>}>文件已安全保存，但相关进程需重启后才会读取新路径或端口。</OperationNotice>
      )}
      {groupsWithFields.length ? (
        <SectionTabs label="配置分组" sections={groupsWithFields} value={activeTab} onValueChange={setTab} panelClassName="grid gap-3 sm:grid-cols-2">
            {group => schema.filter(field => field.path.startsWith(group.key + '.')).map(field => {
                const value = draft[field.path] ?? ''
                const changed = changes.some(change => change.path === field.path)
                const issue = issues.find(item => item.path === field.path)
                return <ConfigField key={field.path} field={field} value={value} changed={changed} issue={issue}
                  effectiveValue={valueAt(effective, field.path)} onChange={next => updateField(field.path, next)} />
              })}
        </SectionTabs>
      ) : !loadError && (
        <DetailPanel contentRole="status" contentClassName="p-5 text-center text-sm text-muted-foreground">{loading ? '正在加载配置…' : '该分组暂无可编辑字段。'}</DetailPanel>
      )}

      {dirty && (
        <DetailPanel className="mt-4" contentClassName="flex flex-wrap items-center justify-between gap-3 p-4">
            <p className="min-w-0 break-words text-sm"><strong>{changes.length} 个待保存差异</strong><span className="text-muted-foreground"> — {diffSummary}</span></p>
            <div className="flex flex-wrap gap-2">
              <OperationAction size="sm" variant="outline" onClick={discard}>放弃草稿</OperationAction>
              <OperationAction size="sm" onClick={save} disabled={saving}>原子保存全部差异</OperationAction>
            </div>
          </DetailPanel>
      )}
    </>
  )
}
