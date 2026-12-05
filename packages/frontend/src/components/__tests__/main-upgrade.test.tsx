// @vitest-environment jsdom
import { act, cleanup, fireEvent, screen, waitFor, within } from '@testing-library/react'
import { MemoryRouter } from 'react-router-dom'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import AppLayout from '@/components/layout/AppLayout'
import { ApiError, apiService, type MainUpgradeStatus } from '@/lib/api'
import { renderWithClient } from '@/test/renderWithClient'

const oldVersion = '2.1.4'
const newVersion = '2.1.5'

function status(state: NonNullable<MainUpgradeStatus['task']>['state'], currentVersion = oldVersion): MainUpgradeStatus {
  return {
    currentVersion,
    task: { id: 'job', targetVersion: newVersion, state, message: '当前任务信息', log: ['文件已校验', '本次任务日志'] },
  }
}

function renderLayout() {
  return renderWithClient(<MemoryRouter><AppLayout>控制台</AppLayout></MemoryRouter>)
}

function openVersion(location: 'complementary' | 'banner' = 'complementary') {
  const nav = within(screen.getByRole(location))
  fireEvent.click(nav.getByRole('button', { name: /MioBridge v2\.1\.4/ }))
}

describe('主控升级弹框', () => {
  beforeEach(() => {
    vi.spyOn(apiService, 'getMainUpgrade').mockResolvedValue({ currentVersion: oldVersion, task: null })
    vi.spyOn(apiService, 'checkMainUpgrade').mockResolvedValue({ targetVersion: newVersion })
    vi.spyOn(apiService, 'startMainUpgrade').mockResolvedValue(status('running'))
  })
  afterEach(() => {
    cleanup()
    vi.useRealTimers()
    vi.restoreAllMocks()
  })

  it.each(['complementary', 'banner'] as const)('从 %s 版本号打开时自动检查，在点击版本按钮后才升级', async location => {
    renderLayout()
    await screen.findAllByRole('button', { name: /MioBridge v2\.1\.4/ })
    expect(apiService.checkMainUpgrade).not.toHaveBeenCalled()
    openVersion(location)
    const dialog = within(await screen.findByRole('dialog', { name: '主控升级' }))
    const confirm = await dialog.findByRole('button', { name: '升级到 v2.1.5' })
    expect(apiService.checkMainUpgrade).toHaveBeenCalledTimes(1)
    expect(apiService.startMainUpgrade).not.toHaveBeenCalled()
    await waitFor(() => expect(confirm.hasAttribute('disabled')).toBe(false))
    fireEvent.click(confirm)
    await waitFor(() => expect(vi.mocked(apiService.startMainUpgrade).mock.calls).toEqual([[newVersion]]))
  })

  it('读取升级接口返回 404 时显示旧状态接口的版本及恢复办法，并支持重新检查', async () => {
    vi.mocked(apiService.getMainUpgrade).mockRejectedValue(new ApiError(404, 'Not Found'))
    const getStatus = vi.spyOn(apiService, 'getStatus').mockResolvedValue({
      version: oldVersion, clashExists: true, mihomoAvailable: true, uptime: 10,
    })
    renderLayout()
    fireEvent.click(await within(screen.getByRole('banner')).findByRole('button', { name: /MioBridge v2\.1\.4/ }))
    const dialog = within(await screen.findByRole('dialog', { name: '主控升级' }))
    expect(await dialog.findByText(`当前运行版本：v${oldVersion}`)).toBeDefined()
    expect(dialog.getByRole('alert').textContent).toContain('miobridge upgrade')
    expect(dialog.queryByText(/正在读取主控版本/)).toBeNull()
    expect(getStatus).toHaveBeenCalled()
    expect(apiService.checkMainUpgrade).not.toHaveBeenCalled()
    vi.mocked(apiService.getMainUpgrade).mockResolvedValue({ currentVersion: newVersion, task: null })
    fireEvent.click(dialog.getByRole('button', { name: '重新检查' }))
    expect(await dialog.findByText('当前已是最新版本')).toBeDefined()
    expect(dialog.queryByRole('alert')).toBeNull()
  })

  it('显示版本检查失败原因，允许重新检查到已是最新', async () => {
    vi.mocked(apiService.checkMainUpgrade)
      .mockRejectedValueOnce(new Error('发行服务暂时不可用'))
      .mockResolvedValue({ targetVersion: oldVersion })
    renderLayout()
    await screen.findAllByRole('button', { name: /MioBridge v2\.1\.4/ })
    openVersion()
    const dialog = within(await screen.findByRole('dialog', { name: '主控升级' }))
    expect(await dialog.findByText('发行服务暂时不可用')).toBeDefined()
    fireEvent.click(dialog.getByRole('button', { name: '重新检查' }))
    expect(await dialog.findByText('当前已是最新版本')).toBeDefined()
    expect(apiService.startMainUpgrade).not.toHaveBeenCalled()
  })

  it('重启断线后继续查询，读到目标运行版本才报告完成', async () => {
    vi.useFakeTimers()
    let snapshot: MainUpgradeStatus = status('running')
    let online = true
    vi.mocked(apiService.getMainUpgrade).mockImplementation(async () => {
      if (!online) throw new Error('连接已断开')
      return snapshot
    })
    const tick = async () => { await act(async () => { await vi.advanceTimersByTimeAsync(5_000) }) }
    renderLayout()
    await tick()
    openVersion()
    await tick()
    online = false
    await tick()
    const dialog = within(screen.getByRole('dialog', { name: '主控升级' }))
    expect(dialog.getByText(/重新连接/)).toBeDefined()
    online = true
    snapshot = status('installed')
    await tick()
    expect(dialog.queryByText(/升级完成/)).toBeNull()
    snapshot = status('installed', newVersion)
    await tick()
    expect(dialog.getByText(/升级完成/)).toBeDefined()
  })

  it('当前 CLI 已是目标版本时仍可重试未完成的安装', async () => {
    vi.mocked(apiService.getMainUpgrade).mockResolvedValue(status('failed', newVersion))
    renderLayout()
    const [version] = await screen.findAllByRole('button', { name: /MioBridge v2\.1\.5/ })
    fireEvent.click(version!)
    const retry = await screen.findByRole('button', { name: '重试升级到 v2.1.5' })
    fireEvent.click(retry)
    await waitFor(() => expect(apiService.startMainUpgrade).toHaveBeenCalledWith(newVersion))
  })

  it.each([
    ['manual', /重启控制台/],
    ['partial', /本机 Agent 升级失败/],
  ] as const)('重新打开弹框时恢复 %s 结果和已落盘的任务日志', async (state, result) => {
    vi.mocked(apiService.getMainUpgrade).mockResolvedValue(status(state))
    renderLayout()
    await screen.findAllByRole('button', { name: /MioBridge v2\.1\.4/ })
    openVersion()
    const dialog = within(await screen.findByRole('dialog', { name: '主控升级' }))
    expect(await dialog.findByText(result)).toBeDefined()
    fireEvent.click(dialog.getByText(/^任务日志/))
    expect(dialog.getByText(/本次任务日志/)).toBeDefined()
    expect(dialog.queryByText(/升级完成/)).toBeNull()
  })
})
