// @vitest-environment jsdom
import '@testing-library/jest-dom/vitest'
import { cleanup, fireEvent, screen, waitFor } from '@testing-library/react'
import { MemoryRouter } from 'react-router-dom'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { apiService } from '@/lib/api'
import { queryKeys } from '@/lib/queries'
import type { SubscriptionJob } from '@/lib/types'
import SubscriptionHome from '@/pages/subscription-home'
import { renderWithClient } from '@/test/renderWithClient'

const ok = <T,>(data: T) => ({ success: true, data, timestamp: '2026-06-01T12:00:00Z' })

beforeEach(() => {
  vi.stubGlobal('fetch', vi.fn(async () => Response.json({ subscriptionRequired: false })))
  vi.spyOn(apiService, 'getArtifacts').mockResolvedValue(ok({ artifacts: [] }))
  vi.spyOn(apiService, 'getSubscriptionJobs').mockResolvedValue(ok({ jobs: [] }))
})

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
})

it('submits once and disables updates while submitting, queued or running', async () => {
  const job: SubscriptionJob = {
    id: 'job-1', status: 'queued', step: 'collect', progress: 0, message: '',
    sourcesTotal: 1, sourcesSucceeded: 0, nodesGenerated: 0, warnings: [], errors: [],
    createdAt: '2026-06-01T12:00:00Z',
  }
  let finishSubmission = () => {}
  const response = new Promise<void>(resolve => { finishSubmission = resolve })
  const start = vi.spyOn(apiService, 'startSubscriptionJob').mockImplementation(async () => {
    await response
    vi.mocked(apiService.getSubscriptionJobs).mockResolvedValue(ok({ jobs: [job] }))
    return ok({ jobId: job.id })
  })
  const { client } = renderWithClient(<MemoryRouter><SubscriptionHome /></MemoryRouter>)
  const update = screen.getByRole('button', { name: '生成订阅' })
  await waitFor(() => expect(update).toBeEnabled())
  fireEvent.click(update)
  fireEvent.click(update)
  const updating = await screen.findByRole('button', { name: '生成中…' })
  expect(updating).toBeDisabled()
  expect(start).toHaveBeenCalledTimes(1)

  finishSubmission()
  await waitFor(() => expect(client.getQueryData(queryKeys.subscriptionJobs)).toEqual([job]))
  expect(updating).toBeDisabled()

  client.setQueryData(queryKeys.subscriptionJobs, [{ ...job, status: 'running' }])
  await waitFor(() => expect(updating).toBeDisabled())
  client.setQueryData(queryKeys.subscriptionJobs, [{ ...job, status: 'succeeded' }])
  await waitFor(() => expect(update).toBeEnabled())
})

it('shows a redacted submission failure and allows retrying', async () => {
  const start = vi.spyOn(apiService, 'startSubscriptionJob')
    .mockResolvedValueOnce({ success: false, error: '无法读取 https://feeds.example/private?token=test-secret', timestamp: '' })
    .mockResolvedValueOnce(ok({ jobId: 'job-1' }))
  renderWithClient(<MemoryRouter><SubscriptionHome /></MemoryRouter>)
  const update = screen.getByRole('button', { name: '生成订阅' })
  await waitFor(() => expect(update).toBeEnabled())
  fireEvent.click(update)
  expect(await screen.findByRole('alert')).toHaveTextContent('提交生成任务失败：无法读取 （上游地址已隐藏）')
  expect(screen.getByRole('alert')).not.toHaveTextContent('test-secret')
  await waitFor(() => expect(update).toBeEnabled())
  fireEvent.click(update)
  await waitFor(() => expect(start).toHaveBeenCalledTimes(2))
  expect(screen.queryByRole('alert')).toBeNull()
})
