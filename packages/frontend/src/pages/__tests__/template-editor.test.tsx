// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, screen, waitFor, within } from '@testing-library/react'
import { Link, MemoryRouter, Route, Routes } from 'react-router-dom'
import { afterEach, expect, it, vi } from 'vitest'
import { apiService } from '@/lib/api'
import { renderWithClient } from '@/test/renderWithClient'
import AppLayout from '@/components/layout/AppLayout'
import TemplateEditorPage from '@/pages/template-editor'

const ok = <T,>(data: T) => ({ success: true, data, timestamp: '' })
const draft = {
  overrides: {}, groups: [{ name: '办公', type: 'select', enabled: true, members: [] }],
  rules: [], packs: [], fallback: '办公',
}
const view = {
  origin: 'default' as const, draft, presets: draft.groups, preview: 'rules:\n  - MATCH,办公',
  lines: [
    { id: 'first', name: '东京', ownerId: 'source-1', ownerName: '上游甲', protocol: 'vless', kind: 'external' as const, health: 'reachable' as const, checkedAt: '2026-01-01T00:00:00Z', selected: true, defaultSelected: true },
    { id: 'second', name: '东京', ownerId: 'source-1', ownerName: '上游甲', protocol: 'trojan', kind: 'external' as const, health: 'unreachable' as const, checkedAt: '2026-01-01T00:00:00Z', selected: false, defaultSelected: false },
  ],
  rulePacks: [{ id: 'office', name: '办公服务', target: '办公', rules: ['DOMAIN,office.example,DIRECT'] }],
}

afterEach(() => { cleanup(); vi.restoreAllMocks() })

it('打开模板只读，预览单条例外与保存模板分别操作', async () => {
  vi.spyOn(apiService, 'readTemplate').mockResolvedValue(ok(view))
  const preview = vi.spyOn(apiService, 'previewTemplate').mockResolvedValue(ok({ ...view, preview: 'DOMAIN,chat.example,办公' }))
  const save = vi.spyOn(apiService, 'saveTemplate').mockResolvedValue(ok({ ...view, origin: 'user' }))
  const generate = vi.spyOn(apiService, 'startSubscriptionJob')
  renderWithClient(<MemoryRouter><TemplateEditorPage /></MemoryRouter>)
  fireEvent.mouseDown(await screen.findByRole('tab', { name: '规则' }), { button: 0 })
  fireEvent.change(screen.getByRole('textbox', { name: '匹配值' }), { target: { value: 'chat.example' } })
  fireEvent.change(screen.getByRole('combobox', { name: '例外规则目标' }), { target: { value: '办公' } })
  fireEvent.click(screen.getByRole('button', { name: '添加例外' }))
  fireEvent.click(screen.getByRole('button', { name: '校验并预览' }))
  const dialog = await screen.findByRole('dialog', { name: '模板预览' })
  expect(dialog).toHaveTextContent('DOMAIN,chat.example,办公')
  expect(preview).toHaveBeenCalledWith(expect.objectContaining({ rules: ['DOMAIN,chat.example,办公'] }))
  expect(save).not.toHaveBeenCalled()
  fireEvent.click(within(dialog).getByRole('button', { name: '关闭弹窗' }))
  fireEvent.click(screen.getByRole('button', { name: '保存模板', exact: true }))
  await waitFor(() => expect(save).toHaveBeenCalledWith(expect.objectContaining({ rules: ['DOMAIN,chat.example,办公'] })))
  expect(generate).not.toHaveBeenCalled()
})

it('同名线路可分别覆盖、恢复自动或按来源批量选择', async () => {
  vi.spyOn(apiService, 'readTemplate').mockResolvedValue(ok(view))
  const preview = vi.spyOn(apiService, 'previewTemplate').mockResolvedValue(ok(view))
  renderWithClient(<MemoryRouter><TemplateEditorPage /></MemoryRouter>)
  const first = await screen.findByRole('checkbox', { name: /东京.*vless/ })
  const second = screen.getByRole('checkbox', { name: /东京.*trojan/ })
  expect(first).toBeChecked()
  expect(second).not.toBeChecked()
  const bulk = screen.getByRole('checkbox', { name: '选择上游甲的全部线路' })
  expect(bulk).toHaveAttribute('data-state', 'indeterminate')
  fireEvent.click(second)
  expect(bulk).toBeChecked()
  fireEvent.click(first)
  fireEvent.click(screen.getByRole('button', { name: /恢复东京.*vless.*自动选择/ }))
  expect(first).toBeChecked()
  fireEvent.click(screen.getByRole('button', { name: '校验并预览' }))
  await waitFor(() => expect(preview).toHaveBeenCalledWith(expect.objectContaining({ overrides: { second: true } })))
})

it('检测不通时恢复自动选择仍然保留原组归属', async () => {
  const groups = [{ ...draft.groups[0]!, members: ['second'] }]
  vi.spyOn(apiService, 'readTemplate').mockResolvedValue(ok({ ...view, draft: { ...draft, groups, overrides: { second: true } } }))
  const preview = vi.spyOn(apiService, 'previewTemplate').mockResolvedValue(ok(view))
  renderWithClient(<MemoryRouter><TemplateEditorPage /></MemoryRouter>)
  fireEvent.click(await screen.findByRole('button', { name: /恢复东京.*trojan.*自动选择/ }))
  expect(screen.getByRole('checkbox', { name: /东京.*trojan/ })).not.toBeChecked()
  fireEvent.click(screen.getByRole('button', { name: '校验并预览' }))
  await waitFor(() => expect(preview).toHaveBeenCalledWith(expect.objectContaining({ overrides: {}, groups })))
})

it('新建策略组只分配已选线路，重置组前提示覆盖范围', async () => {
  vi.spyOn(apiService, 'readTemplate').mockResolvedValue(ok(view))
  const preview = vi.spyOn(apiService, 'previewTemplate').mockResolvedValue(ok(view))
  renderWithClient(<MemoryRouter><TemplateEditorPage /></MemoryRouter>)
  fireEvent.mouseDown(await screen.findByRole('tab', { name: '策略组' }), { button: 0 })
  fireEvent.change(screen.getByRole('textbox', { name: '新组名称' }), { target: { value: '随身设备' } })
  fireEvent.click(screen.getByRole('button', { name: '新建策略组' }))
  const edit = within(await screen.findByRole('dialog', { name: '编辑随身设备' }))
  fireEvent.click(edit.getByRole('checkbox', { name: /东京.*vless/ }))
  expect(edit.queryByRole('checkbox', { name: /东京.*trojan/ })).toBeNull()
  fireEvent.click(edit.getByRole('button', { name: '完成' }))
  fireEvent.click(screen.getByRole('button', { name: '校验并预览' }))
  await waitFor(() => expect(preview).toHaveBeenCalledWith(expect.objectContaining({
    groups: [...draft.groups, { name: '随身设备', type: 'select', enabled: true, members: ['first'] }],
  })))
  fireEvent.click(within(await screen.findByRole('dialog', { name: '模板预览' })).getByRole('button', { name: '关闭弹窗' }))
  fireEvent.click(screen.getByRole('button', { name: '重置全部策略组' }))
  const reset = within(await screen.findByRole('dialog', { name: '恢复系统预置策略组？' }))
  expect(screen.getByRole('dialog')).toHaveTextContent('自建组')
  fireEvent.click(reset.getByRole('button', { name: '确认重置' }))
  expect(screen.queryByRole('checkbox', { name: '启用随身设备' })).toBeNull()
  fireEvent.click(screen.getByRole('button', { name: '校验并预览' }))
  await waitFor(() => expect(preview).toHaveBeenLastCalledWith(expect.objectContaining({
    resetGroups: true, groups: view.presets,
  })))
})

it('规则包可直接查看原规则，修改匹配目标时保留单条例外优先级', async () => {
  vi.spyOn(apiService, 'readTemplate').mockResolvedValue(ok(view))
  const preview = vi.spyOn(apiService, 'previewTemplate').mockResolvedValue(ok(view))
  renderWithClient(<MemoryRouter><TemplateEditorPage /></MemoryRouter>)
  fireEvent.mouseDown(await screen.findByRole('tab', { name: '规则' }), { button: 0 })
  fireEvent.click(screen.getByRole('button', { name: '查看办公服务的规则' }))
  const dialog = await screen.findByRole('dialog', { name: '办公服务' })
  expect(dialog).toHaveTextContent('DOMAIN,office.example,DIRECT')
  fireEvent.click(within(dialog).getByRole('button', { name: '关闭弹窗' }))
  fireEvent.click(screen.getByRole('checkbox', { name: '办公服务' }))
  fireEvent.change(screen.getByRole('combobox', { name: '办公服务目标' }), { target: { value: 'REJECT' } })
  fireEvent.click(screen.getByRole('button', { name: '校验并预览' }))
  await waitFor(() => expect(preview).toHaveBeenCalledWith(expect.objectContaining({
    packs: [{ id: 'office', target: 'REJECT' }], fallback: '办公',
  })))
})

it('跨页生成会先保存草稿，保存失败可以修正重试，缺少任务编号时提示核对', async () => {
  vi.spyOn(apiService, 'readTemplate').mockResolvedValue(ok(view))
  vi.spyOn(apiService, 'getMainUpgrade').mockResolvedValue({ currentVersion: '2.1.6', task: null })
  vi.spyOn(apiService, 'getSubscriptionJobs').mockResolvedValue(ok({ jobs: [] }))
  const save = vi.spyOn(apiService, 'saveTemplate').mockRejectedValueOnce(new Error('模板未通过校验')).mockResolvedValue(ok({ ...view, origin: 'user' }))
  const job = vi.spyOn(apiService, 'startSubscriptionJob').mockResolvedValue(ok({ jobId: '' }))
  renderWithClient(<MemoryRouter initialEntries={['/manage/template']}><AppLayout><Routes>
    <Route path="/manage/template" element={<><TemplateEditorPage /><Link to="/nodes">离开模板页</Link></>} />
    <Route path="/nodes" element={<Link to="/manage/template">返回模板编辑器</Link>} />
  </Routes></AppLayout></MemoryRouter>)
  fireEvent.click(await screen.findByRole('checkbox', { name: /东京.*trojan/ }))
  fireEvent.click(screen.getByRole('link', { name: '离开模板页' }))
  fireEvent.click(screen.getByRole('button', { name: '生成订阅' }))
  expect(await screen.findByRole('alert')).toHaveTextContent('模板未通过校验')
  expect(job).not.toHaveBeenCalled()
  fireEvent.click(screen.getByRole('link', { name: '返回模板编辑器' }))
  expect(await screen.findByText(/有未保存的修改/)).toBeVisible()
  expect(screen.getByRole('checkbox', { name: /东京.*trojan/ })).toBeChecked()
  fireEvent.click(screen.getByRole('button', { name: '生成订阅' }))
  await waitFor(() => expect(job).toHaveBeenCalledOnce())
  expect(save).toHaveBeenLastCalledWith(expect.objectContaining({ overrides: { second: true } }))
  expect(await screen.findByRole('alert')).toHaveTextContent('未能确认订阅生成任务，请查看任务历史。')
  expect(screen.queryByText(/有未保存的修改/)).toBeNull()
})
