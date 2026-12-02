// @vitest-environment jsdom
import { createElement } from 'react'
import { MemoryRouter } from 'react-router-dom'
import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { apiService } from '@/lib/api'
import LogsPage, { initialLogSource } from '../logs'

vi.mock('@/lib/queries', () => ({ useClusterStatus: () => ({ data: { nodes: [] } }) }))

describe('日志页来源路由', () => {
  it('任务 ID 关联校验说明，补齐后可提交并读取日志', async () => {
    const request = vi.spyOn(apiService, 'getLogs').mockResolvedValue({
      success: true, timestamp: '', data: { file: '', files: [], lines: ['first line', 'second line'], updatedAt: '' },
    })
    try {
      render(createElement(MemoryRouter, { initialEntries: ['/logs?source=deployment'] }, createElement(LogsPage)))
      const task = screen.getByRole('textbox', { name: '任务 ID' })
      const form = screen.getByRole('form', { name: '日志过滤' })
      fireEvent.submit(form)
      expect(task.getAttribute('aria-invalid')).toBe('true')
      expect(document.getElementById(task.getAttribute('aria-describedby')!)?.textContent).toBe('部署任务日志需要任务 ID')
      expect(request).not.toHaveBeenCalled()

      fireEvent.change(task, { target: { value: 'deploy-1' } })
      fireEvent.submit(form)
      expect(task.getAttribute('aria-invalid')).toBe('false')
      expect(request).toHaveBeenCalledWith(undefined, '', 'all', '', { source: 'deployment', taskId: 'deploy-1' })
      await waitFor(() => expect(screen.getByRole('figure').textContent).toContain('first line\nsecond line'))
    } finally {
      request.mockRestore()
    }
  })

  it('显式 source 优先', () => {
    expect(initialLogSource(new URLSearchParams('source=subscription&task=job-1'))).toBe('subscription')
  })

  it('旧任务链接映射到部署任务日志', () => {
    expect(initialLogSource(new URLSearchParams('task=deploy-1'))).toBe('deployment')
  })

  it('节点链接映射到 Agent，默认进入控制面', () => {
    expect(initialLogSource(new URLSearchParams('node=node-1'))).toBe('agent')
    expect(initialLogSource(new URLSearchParams())).toBe('control')
  })
})
