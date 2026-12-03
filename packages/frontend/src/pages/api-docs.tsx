import { OperationNotice } from '@/components/shared/OperationNotice'
import { DetailPanel } from '@/components/shared/DetailPanel'
import { ActionLink, OperationAction } from '@/components/shared/OperationAction'
import { useMemo, useState } from 'react'
import { ChevronDown, CircleAlert, LoaderCircle, RefreshCw } from 'lucide-react'
import { Terminal, TerminalContent } from '@/components/ai-elements/terminal'
import { toast } from 'sonner'
import { useOpenApi } from '@/lib/queries'
import { copyText } from '@/lib/clipboard'
import PageHeader from '@/components/shared/PageHeader'

const HTTP_METHODS = ['get', 'post', 'put', 'patch', 'delete', 'head', 'options'] as const

type OpenApiOperation = {
  tags?: string[]
  summary?: string
  description?: string
  parameters?: Array<{ name?: string; in?: string; required?: boolean; description?: string }>
  requestBody?: { required?: boolean; description?: string; content?: Record<string, unknown> }
  responses?: Record<string, { description?: string }>
}

type OpenApiDocument = {
  openapi?: string
  info?: { title?: string; version?: string; description?: string }
  servers?: Array<{ url?: string }>
  paths?: Record<string, Partial<Record<(typeof HTTP_METHODS)[number], OpenApiOperation>>>
}

export type ApiEndpoint = {
  method: string
  path: string
  tag: string
  summary: string
  description?: string
  operation: OpenApiOperation
}

export function readOpenApiEndpoints(document: OpenApiDocument): ApiEndpoint[] {
  return Object.entries(document.paths ?? {}).flatMap(([path, pathItem]) =>
    HTTP_METHODS.flatMap(method => {
      const operation = pathItem?.[method]
      if (!operation) return []
      return [{
        method: method.toUpperCase(),
        path,
        tag: operation.tags?.[0] || 'Other',
        summary: operation.summary || operation.description || '未提供摘要',
        ...(operation.description ? { description: operation.description } : {}),
        operation,
      }]
    }),
  )
}

export function canOpenEndpoint(endpoint: Pick<ApiEndpoint, 'method'>): boolean {
  return endpoint.method === 'GET'
}

function endpointUrl(endpoint: ApiEndpoint, serverUrl?: string) {
  const base = serverUrl || window.location.origin
  return new URL(endpoint.path, base.endsWith('/') ? base : `${base}/`).toString()
}

function curlFor(endpoint: ApiEndpoint, serverUrl?: string) {
  const url = endpointUrl(endpoint, serverUrl)
  if (endpoint.method === 'GET') return `curl -fsS '${url}'`
  const hasJson = Boolean(endpoint.operation.requestBody?.content?.['application/json'])
  return `curl -fsS -X ${endpoint.method}${hasJson ? " -H 'Content-Type: application/json' --data '<request-body>'" : ''} '${url}'`
}

const METHOD_COLOR: Record<string, string> = { GET: 'var(--primary)', POST: 'var(--info)', PATCH: 'var(--warning)', PUT: 'var(--warning)', DELETE: 'var(--danger)' }

export default function ApiDocsPage() {
  const [open, setOpen] = useState<string | null>(null)
  const openApiQuery = useOpenApi()
  const load = () => { void openApiQuery.refetch() }
  const loading = openApiQuery.isPending

  const raw = openApiQuery.data
  const document = raw && typeof raw === 'object' && 'paths' in raw && (raw as OpenApiDocument).paths ? raw as OpenApiDocument : null
  const error = openApiQuery.error
    ? (openApiQuery.error.message || 'OpenAPI 文档加载失败')
    : (!loading && raw && !document ? '服务端未返回有效的 OpenAPI 文档' : null)

  const endpoints = useMemo(() => document ? readOpenApiEndpoints(document) : [], [document])
  const groups = useMemo(() => {
    const grouped = new Map<string, ApiEndpoint[]>()
    for (const endpoint of endpoints) grouped.set(endpoint.tag, [...(grouped.get(endpoint.tag) ?? []), endpoint])
    return [...grouped.entries()]
  }, [endpoints])
  const serverUrl = document?.servers?.[0]?.url
  const copy = async (value: string, label: string) => {
    try { await copyText(value); toast.success(`已复制${label}`) }
    catch { toast.error(`复制${label}失败，请手动复制`) }
  }

  return (
    <>
      <PageHeader
        title="API"
        description={`OpenAPI ${document?.openapi || '3.1'} · ${endpoints.length} 个端点 · v${document?.info?.version || '未知'} · 内容实时来自 /api/openapi.json；写接口仅提供契约与命令复制。`}
        actions={<OperationAction onClick={load} disabled={openApiQuery.isFetching} size="sm" variant="outline">
          {openApiQuery.isFetching ? <LoaderCircle aria-hidden="true" className="animate-spin" /> : <RefreshCw aria-hidden="true" />}刷新文档
        </OperationAction>}
      />

      {error && (
        <OperationNotice variant="destructive" className="mb-3" heading={<><CircleAlert aria-hidden="true" size={16} />无法读取 API 契约</>}>{error}</OperationNotice>
      )}
      <div className="grid min-w-0 gap-4" aria-busy={openApiQuery.isFetching}>
        {groups.map(([groupName, groupEndpoints]) => (
          <DetailPanel key={groupName} className="min-w-0" heading={groupName} contentClassName="p-0">
              {groupEndpoints.map(endpoint => {
                const key = endpoint.method + ':' + endpoint.path
                const isOpen = open === key
                const panelId = 'api-endpoint-' + encodeURIComponent(key)
                return (
                  <div key={key} className="border-t border-border">
                    <OperationAction
                      variant="ghost" onClick={() => setOpen(isOpen ? null : key)} aria-expanded={isOpen} aria-controls={isOpen ? panelId : undefined}
                      className="h-auto w-full justify-start whitespace-normal rounded-lg px-4 py-2.5 text-left"
                    >
                      <span className="inline-flex min-w-12 justify-center rounded-full bg-secondary px-3 py-1 font-mono text-xs font-semibold" style={{ color: METHOD_COLOR[endpoint.method] }}>{endpoint.method}</span>
                      <code className="min-w-0 break-all text-xs">{endpoint.path}</code>
                      <span className="ml-auto hidden text-xs text-muted-foreground md:inline">{endpoint.summary}</span>
                      <ChevronDown aria-hidden="true" className={isOpen ? 'ml-auto rotate-180 md:ml-0' : 'ml-auto md:ml-0'} />
                    </OperationAction>
                    {isOpen && (
                      <div id={panelId} className="space-y-2 px-4 pb-3">
                        {endpoint.description && <p className="text-sm text-muted-foreground">{endpoint.description}</p>}
                        <Terminal output={curlFor(endpoint, serverUrl)} autoScroll={false}><TerminalContent /></Terminal>
                        <div className="flex flex-wrap gap-2">
                          <OperationAction size="sm" variant="outline" onClick={() => copy(endpointUrl(endpoint, serverUrl), ' URL')}>复制 URL</OperationAction>
                          <OperationAction size="sm" variant="outline" onClick={() => copy(curlFor(endpoint, serverUrl), ' cURL')}>复制 cURL</OperationAction>
                          {canOpenEndpoint(endpoint) && <ActionLink size="sm" variant="outline" href={endpointUrl(endpoint, serverUrl)} target="_blank" rel="noreferrer">打开 GET</ActionLink>}
                        </div>
                      </div>
                    )}
                  </div>
                )
              })}
            </DetailPanel>
        ))}
        {!error && endpoints.length === 0 && (
          <DetailPanel contentRole="status" contentClassName="p-6 text-center text-sm text-muted-foreground">{loading ? '正在加载 API 契约…' : '契约中没有可显示的 paths。'}</DetailPanel>
        )}
      </div>
    </>
  )
}
