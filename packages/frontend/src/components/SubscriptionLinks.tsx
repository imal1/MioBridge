import { Terminal, TerminalContent, TerminalHeader, TerminalTitle } from '@/components/ai-elements/terminal'
import { TextField } from '@/components/shared/EditorFields'
import { ActionLink, OperationAction } from '@/components/shared/OperationAction'
import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import qrcode from 'qrcode-generator'
import { toast } from 'sonner'
import { apiService } from '@/lib/api'
import { copyText } from '@/lib/clipboard'
import { useSubscriptionAddress } from '@/lib/subscriptionAddress'
import { errorMessage } from '@/lib/errorMessage'

const clients = [
  ['Clash Verge', 'clash://install-config?url='],
  ['FlClash', 'clash://install-config?url='],
  ['Stash', 'stash://install-config?url='],
] as const

export function SubscriptionLinks({ available = true, updatedAt }: { available?: boolean; updatedAt?: string }) {
  const { session, address } = useSubscriptionAddress()
  const url = address('clash.yaml')
  const usable = available && Boolean(url)
  const local = session.data && /^(localhost$|127\.|10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.|\[::1\]$)/.test(new URL(session.data.base).hostname)

  return <section aria-label="订阅地址" className="min-w-0 space-y-4">
    <p className="text-sm font-semibold">Clash / mihomo</p>
    <div className="flex min-w-0 flex-col gap-2 sm:flex-row sm:items-center">
      <TextField className="min-w-0 flex-1 font-mono" readOnly hideLabel label="订阅地址" value={url}
        placeholder={session.isPending ? '正在读取订阅地址…' : '暂无地址'} onFocus={e => e.target.select()} />
      <OperationAction disabled={!usable} onClick={async () => {
        try { await copyText(url); toast.success('订阅地址已复制') }
        catch { toast.error('复制失败，请选中地址手动复制') }
      }}>复制订阅地址</OperationAction>
    </div>
    {session.isError && <p role="alert">{errorMessage(session.error)} <OperationAction variant="link" size="sm" onClick={() => void session.refetch()}>重试读取地址</OperationAction></p>}
    {local && <p className="text-sm text-muted-foreground">当前地址可能仅在本机或局域网可用。在主控服务器运行 <code className="break-words">miobridge config set app.public_base_url https://subscriptions.example.com</code>，将示例地址替换为客户端可访问的公网 HTTPS 地址。</p>}
    <FileActions key={url} updatedAt={updatedAt} url={url} downloadUrl={address('clash.yaml', true)} usable={usable} />
    {usable && <details><summary className="cursor-pointer text-sm font-semibold">客户端导入</summary>
      <div className="mt-2 flex flex-wrap gap-2">{clients.map(([client, prefix]) =>
        <ActionLink key={client} size="sm" variant="outline" href={prefix + encodeURIComponent(url)}>导入 {client}</ActionLink>)}
      </div>
    </details>}
  </section>
}

function FileActions({ updatedAt, url, downloadUrl, usable }: { updatedAt?: string; url: string; downloadUrl: string; usable: boolean }) {
  const [qr, setQr] = useState('')
  const [previewOpen, setPreviewOpen] = useState(false)
  const preview = useQuery({
    queryKey: ['subscription-preview', 'clash.yaml', updatedAt], enabled: usable && previewOpen, gcTime: 0, staleTime: 0,
    queryFn: async () => {
      const result = await apiService.previewArtifact('clash.yaml')
      if (!result.success || !result.data) throw new Error(errorMessage(result.error, '无法读取文件预览'))
      return result.data
    },
  })
  return <div className="space-y-3">
    <div className="flex flex-wrap gap-2">
      <OperationAction size="sm" variant="outline" disabled={!usable} aria-expanded={Boolean(qr) && usable} onClick={() => {
        if (qr) { setQr(''); return }
        try {
          const code = qrcode(0, 'M'); code.addData(url); code.make(); setQr(code.createDataURL(4, 16))
        } catch { toast.error('地址过长，无法生成二维码') }
      }}>{qr && usable ? '关闭二维码' : '二维码'}</OperationAction>
      <OperationAction size="sm" variant="outline" disabled={!usable} aria-expanded={previewOpen && usable} onClick={() => setPreviewOpen(!previewOpen)}>{previewOpen && usable ? '关闭预览' : '预览'}</OperationAction>
      {usable ? <ActionLink size="sm" variant="outline" href={downloadUrl} download="clash.yaml">下载</ActionLink> : <OperationAction size="sm" variant="outline" disabled>下载</OperationAction>}
    </div>
    {qr && usable && <img src={qr} alt="订阅地址二维码" width={240} height={240} className="h-auto max-w-full" />}
    {previewOpen && usable && <div className="min-w-0 rounded-lg bg-secondary p-3" aria-label="文件预览">
      {preview.isPending ? <p role="status">正在读取预览…</p> : preview.isError ? <p role="alert">{errorMessage(preview.error)}</p> : <Terminal output={preview.data.content} autoScroll={false}>
        <TerminalHeader><TerminalTitle>clash.yaml 预览{preview.data.truncated && '（仅显示前 50,000 字符）'}</TerminalTitle></TerminalHeader>
        <TerminalContent className="max-h-72 text-xs [overflow-wrap:anywhere]" />
      </Terminal>}
    </div>}
  </div>
}
