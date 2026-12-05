// @vitest-environment jsdom
import { cleanup, fireEvent, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import ExternalSources from '@/components/ExternalSources'
import { apiService } from '@/lib/api'
import type { SubscriptionSource } from '@/lib/types'
import { renderWithClient } from '@/test/renderWithClient'

const ok = <T,>(data: T) => ({ success: true, data, timestamp: '2026-06-01T12:00:00Z' })
const source: SubscriptionSource = {
  id: 's1', name: '备用来源', maskedUrl: 'https://feeds.example/…', enabled: true,
  status: 'pending', lastAttemptAt: null, lastSuccessAt: null, nodeCount: 0,
  usedCache: false, error: null, skippedCount: 0, skipReasons: [],
}
const click = (name: string) => fireEvent.click(screen.getByRole('button', { name }))
const fill = (label: string, value: string) => fireEvent.change(screen.getByLabelText(label), { target: { value } })
const secretUrl = 'https://feeds.example/private-path?token=test-secret'

beforeEach(() => {
  vi.spyOn(apiService, 'getSubscriptionSources').mockResolvedValue(ok({ sources: [] }))
  vi.spyOn(apiService, 'getSubscriptionJobs').mockResolvedValue(ok({ jobs: [] }))
  vi.spyOn(apiService, 'getArtifacts').mockResolvedValue(ok({ artifacts: [] }))
})
afterEach(() => { cleanup(); vi.restoreAllMocks() })

describe('ExternalSources', () => {
  it('validates a new source, keeps a masked draft on save failure and reloads saved sources', async () => {
    const create = vi.spyOn(apiService, 'createSubscriptionSource')
      .mockRejectedValueOnce(new Error(`上游拒绝了 ${secretUrl}`))
      .mockImplementationOnce(async () => {
        vi.mocked(apiService.getSubscriptionSources).mockResolvedValue(ok({ sources: [source] }))
        return ok({ source })
      })
    const view = renderWithClient(<ExternalSources />)
    await screen.findByText(/暂无外部订阅源/)
    click('添加外部源')
    click('保存')
    expect(screen.getByRole('alert').textContent).toBe('请输入来源名称')
    fill('来源名称', ` ${source.name} `)
    fill('上游订阅地址', 'file:///tmp')
    click('保存')
    expect(screen.getByRole('alert').textContent).toContain('HTTP 或 HTTPS')
    expect(create).not.toHaveBeenCalled()
    fill('上游订阅地址', secretUrl)
    click('保存')
    expect((await screen.findByRole('alert')).textContent).toContain('上游拒绝')
    expect(document.body.textContent).not.toContain('test-secret')
    expect(screen.getByLabelText('上游订阅地址').getAttribute('type')).toBe('password')
    click('保存')
    expect(await screen.findByText(source.maskedUrl)).toBeDefined()
    expect(create).toHaveBeenLastCalledWith({ name: source.name, url: secretUrl })
    view.unmount()
    renderWithClient(<ExternalSources />)
    await screen.findByText(source.name)
  })

  it('redacts URLs in list errors and lets the administrator retry', async () => {
    vi.mocked(apiService.getSubscriptionSources).mockRejectedValueOnce(new Error(`读取失败 ${secretUrl}`))
    renderWithClient(<ExternalSources />)
    await screen.findByText(/读取失败/)
    expect(document.body.textContent).not.toContain('test-secret')
    click('重试')
    await screen.findByText(/暂无外部订阅源/)
  })

  it('omits the unchanged URL, supports replacement, cancel, toggle, and confirmed deletion', async () => {
    let saved = { ...source }
    vi.mocked(apiService.getSubscriptionSources).mockImplementation(async () => ok({ sources: [saved] }))
    const update = vi.spyOn(apiService, 'updateSubscriptionSource').mockImplementation(async (_id, patch) => {
      saved = { ...saved, name: patch.name ?? saved.name, enabled: patch.enabled ?? saved.enabled }
      return ok({ source: saved })
    })
    const remove = vi.spyOn(apiService, 'deleteSubscriptionSource').mockImplementation(async () => {
      vi.mocked(apiService.getSubscriptionSources).mockResolvedValue(ok({ sources: [] }))
      return ok({ id: source.id })
    })
    renderWithClient(<ExternalSources />)
    await screen.findByText(source.name)
    click('编辑'); fill('来源名称', '临时名称'); click('取消')
    expect(update).not.toHaveBeenCalled()
    click('编辑')
    expect((screen.getByLabelText('上游订阅地址') as HTMLInputElement).value).toBe('')
    fill('来源名称', '主来源'); click('保存')
    await screen.findByText('主来源')
    expect(update).toHaveBeenLastCalledWith(source.id, { name: '主来源' })
    click('编辑'); fill('上游订阅地址', secretUrl); click('保存')
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(update).toHaveBeenLastCalledWith(source.id, { name: '主来源', url: secretUrl })
    click('停用')
    await screen.findByRole('button', { name: '重新启用' })
    click('重新启用')
    await screen.findByRole('button', { name: '停用' })
    click('删除'); click('取消')
    expect(remove).not.toHaveBeenCalled()
    click('删除'); click('确认删除')
    await screen.findByText(/暂无外部订阅源/)
    expect(remove).toHaveBeenCalledWith(source.id)
  })

  it('polls a refresh already running in another request and loads its completed directory', async () => {
    let current: SubscriptionSource = { ...source, refreshProgress: { phase: 'fetching' } }
    vi.mocked(apiService.getSubscriptionSources).mockImplementation(async () => ok({ sources: [current] }))
    vi.spyOn(apiService, 'getSubscriptionSourceLines').mockResolvedValue(ok({ lines: [] }))
    renderWithClient(<ExternalSources />)
    await screen.findByText('正在获取上游订阅')
    expect((screen.getByRole('button', { name: '刷新中…' }) as HTMLButtonElement).disabled).toBe(true)
    click('查看线路')
    await screen.findByText('目录内暂无线路。')
    current = { ...source, refreshProgress: { phase: 'probing', completed: 2, total: 5 } }
    await screen.findByText('正在检测线路，已处理 2 / 5 条', {}, { timeout: 2500 })
    current = { ...source, status: 'success', catalogUpdatedAt: '2026-08-01T12:00:00Z' }
    vi.mocked(apiService.getSubscriptionSourceLines).mockResolvedValue(ok({ lines: [{ id: 'line', name: '示例线路', sourceId: source.id,
      sourceName: source.name, protocol: 'trojan', health: 'untested', checkedAt: null, untestedReason: 'missing-kernel' }] }))
    await screen.findByText('示例线路', {}, { timeout: 2500 })
    expect(screen.getByText(/主控未找到 Mihomo 内核/)).toBeDefined()
    expect(screen.queryByText(/正在检测线路/)).toBeNull()
    expect((screen.getByRole('button', { name: '刷新线路' }) as HTMLButtonElement).disabled).toBe(false)
  })

  it('labels the retained directory after background collection succeeds and identifies a source without a catalog', async () => {
    vi.mocked(apiService.getSubscriptionSources).mockResolvedValue(ok({ sources: [
      { ...source, status: 'success', catalogRefreshFailedAt: '2026-08-02T12:00:00Z', catalogUpdatedAt: '2026-08-01T12:00:00Z' },
      { ...source, id: 's2', name: '首次刷新', status: 'failed' },
    ] }))
    renderWithClient(<ExternalSources />)
    const cards = await screen.findAllByRole('listitem')
    expect(within(cards[0]!).getByText(/当前沿用上次成功的线路目录/)).toBeDefined()
    expect(within(cards[1]!).getByText('尚无成功保存的线路目录。')).toBeDefined()
    expect(within(cards[1]!).queryByText(/沿用上次/)).toBeNull()
    expect(within(cards[1]!).queryByText('未使用')).toBeNull()
  })

  it('updates only the selected source without starting a generation job', async () => {
    const backup = { ...source, id: 's2', name: '第二个来源' }
    vi.mocked(apiService.getSubscriptionSources).mockResolvedValue(ok({ sources: [source, backup] }))
    const refresh = vi.spyOn(apiService, 'refreshSubscriptionSource').mockImplementation(async () => {
      const updated = { ...backup, status: 'success' as const }
      vi.mocked(apiService.getSubscriptionSources).mockResolvedValue(ok({ sources: [source, updated] }))
      return ok({ source: updated, lines: [] })
    })
    vi.spyOn(apiService, 'getSubscriptionSourceLines').mockResolvedValue(ok({ lines: [] }))
    const generate = vi.spyOn(apiService, 'startSubscriptionJob')
    renderWithClient(<ExternalSources />)
    const cards = await screen.findAllByRole('listitem')
    fireEvent.click(within(cards[1]!).getByRole('button', { name: '刷新线路' }))
    await within(cards[1]!).findByText('刷新成功')
    expect(within(cards[0]!).getByText('尚未刷新')).toBeDefined()
    expect(refresh.mock.calls).toEqual([[backup.id]])
    expect(generate).not.toHaveBeenCalled()
    expect(apiService.getSubscriptionJobs).not.toHaveBeenCalled()
    expect(apiService.getArtifacts).not.toHaveBeenCalled()
    expect(screen.queryByRole('button', { name: /生成订阅|更新订阅/ })).toBeNull()
  })
})
