import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Link } from 'react-router-dom'
import qrcode from 'qrcode-generator'
import { toast } from 'sonner'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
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
      <Input className="min-w-0 flex-1 font-mono" readOnly aria-label="订阅地址" value={url}
        placeholder={session.isPending ? '正在读取订阅地址…' : '暂无地址'} onFocus={e => e.target.select()} />
      <Button disabled={!usable} onClick={async () => {
        try { await copyText(url); toast.success('订阅地址已复制') }
        catch { toast.error('复制失败，请选中地址手动复制') }
      }}>复制订阅地址</Button>
    </div>
    {session.isError && <p role="alert">{errorMessage(session.error)} <Button variant="link" size="sm" onClick={() => void session.refetch()}>重试读取地址</Button></p>}
    {local && <p className="text-sm text-muted-foreground">当前地址可能仅在本机或局域网可用。<Link className="underline" to="/config">设置公网地址</Link></p>}
    <FileActions key={url} updatedAt={updatedAt} url={url} downloadUrl={address('clash.yaml', true)} usable={usable} />
    {usable && <details><summary className="cursor-pointer text-sm font-semibold">客户端导入</summary>
      <div className="mt-2 flex flex-wrap gap-2">{clients.map(([client, prefix]) =>
        <Button asChild key={client} size="sm" variant="outline"><a href={prefix + encodeURIComponent(url)}>导入 {client}</a></Button>)}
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
      <Button size="sm" variant="outline" disabled={!usable} aria-expanded={Boolean(qr) && usable} onClick={() => {
        if (qr) { setQr(''); return }
        try {
          const code = qrcode(0, 'M'); code.addData(url); code.make(); setQr(code.createDataURL(4, 16))
        } catch { toast.error('地址过长，无法生成二维码') }
      }}>{qr && usable ? '关闭二维码' : '二维码'}</Button>
      <Button size="sm" variant="outline" disabled={!usable} aria-expanded={previewOpen && usable} onClick={() => setPreviewOpen(!previewOpen)}>{previewOpen && usable ? '关闭预览' : '预览'}</Button>
      {usable ? <Button size="sm" variant="outline" asChild><a href={downloadUrl} download="clash.yaml">下载</a></Button> : <Button size="sm" variant="outline" disabled>下载</Button>}
    </div>
    {qr && usable && <img src={qr} alt="订阅地址二维码" width={240} height={240} className="h-auto max-w-full" />}
    {previewOpen && usable && <div className="min-w-0 rounded-lg bg-secondary p-3" aria-label="文件预览">
      {preview.isPending ? <p role="status">正在读取预览…</p> : preview.isError ? <p role="alert">{errorMessage(preview.error)}</p> : <>
        <p className="mb-2 text-sm font-semibold">clash.yaml 预览{preview.data.truncated && '（仅显示前 50,000 字符）'}</p>
        <pre className="max-h-72 overflow-auto whitespace-pre-wrap text-xs [overflow-wrap:anywhere]">{preview.data.content}</pre>
      </>}
    </div>}
  </div>
}
