import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Link } from 'react-router-dom'
import qrcode from 'qrcode-generator'
import { toast } from 'sonner'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { apiService } from '@/lib/api'
import { copyText } from '@/lib/clipboard'
import { errorMessage } from '@/lib/errorMessage'
import type { ArtifactState } from '@/lib/types'

type FileName = ArtifactState['name']
const formats = [
  ['clash.yaml', 'Clash / mihomo'], ['subscription.txt', '通用 Base64'], ['raw.txt', '原始链接'],
] as const
const clients = [
  ['Clash Verge', 'clash.yaml', 'clash://install-config?url='],
  ['FlClash', 'clash.yaml', 'clash://install-config?url='],
  ['Stash', 'clash.yaml', 'stash://install-config?url='],
  ['Shadowrocket', 'subscription.txt', 'sub://'],
  ['v2rayN', 'subscription.txt', 'v2rayn://install-config?url='],
] as const

async function readAddress({ signal }: { signal: AbortSignal }) {
  const response = await fetch('/api/auth/session', { signal, cache: 'no-store' })
  if (!response.ok) throw new Error('无法读取订阅地址')
  const session = await response.json()
  if (typeof session.subscriptionRequired !== 'boolean' ||
    (session.subscriptionRequired && !(typeof session.subscriptionToken === 'string' && session.subscriptionToken))) {
    throw new Error('无法读取订阅令牌设置')
  }
  const base = new URL(session.publicBaseUrl || window.location.origin)
  if (!['http:', 'https:'].includes(base.protocol)) throw new Error('订阅公网地址无效')
  base.pathname = base.pathname.replace(/\/*$/, '/')
  base.search = ''
  base.hash = ''
  return { base: base.href, token: session.subscriptionRequired ? String(session.subscriptionToken) : '' }
}

interface LinksProps {
  file?: FileName
  onFileChange?: (file: FileName) => void
  availableFiles?: FileName[]
  updatedAt?: string
}

export function SubscriptionLinks({ file, onFileChange, availableFiles, updatedAt }: LinksProps) {
  const [localFile, setLocalFile] = useState<FileName>('clash.yaml')
  const selected = file ?? localFile
  const session = useQuery({ queryKey: ['subscription-address'], queryFn: readAddress, gcTime: 0, staleTime: 0 })
  const available = (name: FileName) => availableFiles === undefined || availableFiles.includes(name)
  function address(name: FileName) {
    if (!session.data || session.isError) return ''
    const url = new URL(name, session.data.base)
    if (session.data.token) url.searchParams.set('token', session.data.token)
    return url.href
  }
  const url = address(selected)
  const usable = available(selected) && Boolean(url)
  const local = session.data && /^(localhost$|127\.|10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.|\[::1\]$)/.test(new URL(session.data.base).hostname)

  return <section aria-label="订阅地址" className="min-w-0 space-y-4">
    <fieldset className="min-w-0">
      <legend className="mb-2 text-sm font-semibold">订阅格式</legend>
      <div className="flex flex-wrap gap-2">{formats.map(([name, label]) =>
        <Button key={name} size="sm" variant={selected === name ? 'secondary' : 'outline'} aria-pressed={selected === name}
          onClick={() => (onFileChange ?? setLocalFile)(name)}>{label}</Button>)}
      </div>
    </fieldset>
    <div className="flex min-w-0 flex-col gap-2 sm:flex-row sm:items-center">
      <Input className="min-w-0 flex-1 font-mono" readOnly aria-label="订阅地址" value={url}
        placeholder={session.isPending ? '正在读取订阅地址…' : '暂无地址'} onFocus={e => e.target.select()} />
      <Button disabled={!usable} onClick={async () => {
        try { await copyText(url); toast.success('订阅地址已复制') }
        catch { toast.error('复制失败，请选中地址手动复制') }
      }}>复制订阅地址</Button>
    </div>
    {session.isError && <p role="alert">{errorMessage(session.error)} <Button variant="link" size="sm" onClick={() => void session.refetch()}>重试读取地址</Button></p>}
    {local && <p className="text-sm text-muted-foreground">当前地址可能仅在本机或局域网可用。<Link className="underline" to="/config">设置公网地址</Link></p>}
    <FileActions key={`${selected}:${url}`} file={selected} updatedAt={updatedAt} url={url} usable={usable} />
    {session.data && !session.isError && clients.some(([, name]) => available(name)) &&
      <details><summary className="cursor-pointer text-sm font-semibold">客户端导入</summary>
        <div className="mt-2 flex flex-wrap gap-2">{clients.filter(([, name]) => available(name)).map(([client, name, prefix]) => {
          const target = address(name)
          return <Button asChild key={client} size="sm" variant="outline"><a href={prefix + (client === 'Shadowrocket' ? btoa(target) : encodeURIComponent(target))}>导入 {client}</a></Button>
        })}</div>
      </details>}
  </section>
}

function FileActions({ file, updatedAt, url, usable }: { file: FileName; updatedAt?: string; url: string; usable: boolean }) {
  const [qr, setQr] = useState('')
  const [previewOpen, setPreviewOpen] = useState(false)
  const preview = useQuery({
    queryKey: ['subscription-preview', file, updatedAt], enabled: usable && previewOpen, gcTime: 0, staleTime: 0,
    queryFn: async () => {
      const result = await apiService.previewArtifact(file)
      if (!result.success || !result.data) throw new Error(errorMessage(result.error, '无法读取文件预览'))
      return result.data
    },
  })
  const download = url && new URL(url)
  if (download) download.searchParams.set('download', '1')
  return <div className="space-y-3">
    <div className="flex flex-wrap gap-2">
      <Button size="sm" variant="outline" disabled={!usable} aria-expanded={Boolean(qr) && usable} onClick={() => {
        if (qr) { setQr(''); return }
        try {
          const code = qrcode(0, 'M'); code.addData(url); code.make(); setQr(code.createDataURL(4, 16))
        } catch { toast.error('地址过长，无法生成二维码') }
      }}>{qr && usable ? '关闭二维码' : '二维码'}</Button>
      <Button size="sm" variant="outline" disabled={!usable} aria-expanded={previewOpen && usable} onClick={() => setPreviewOpen(!previewOpen)}>{previewOpen && usable ? '关闭预览' : '预览'}</Button>
      {usable && download ? <Button size="sm" variant="outline" asChild><a href={download.href} download={file}>下载</a></Button> : <Button size="sm" variant="outline" disabled>下载</Button>}
    </div>
    {qr && usable && <img src={qr} alt="订阅地址二维码" width={240} height={240} className="h-auto max-w-full" />}
    {previewOpen && usable && <div className="min-w-0 rounded-lg bg-secondary p-3" aria-label="文件预览">
      {preview.isPending ? <p role="status">正在读取预览…</p> : preview.isError ? <p role="alert">{errorMessage(preview.error)}</p> : <>
        <p className="mb-2 text-sm font-semibold">{file} 预览{preview.data.truncated && '（仅显示前 50,000 字符）'}</p>
        <pre className="max-h-72 overflow-auto whitespace-pre-wrap text-xs [overflow-wrap:anywhere]">{preview.data.content}</pre>
      </>}
    </div>}
  </div>
}
