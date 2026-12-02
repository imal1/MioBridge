// @vitest-environment jsdom
import { createElement } from 'react'
import { fireEvent, render, screen } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import ApiDocsPage, { canOpenEndpoint, readOpenApiEndpoints } from '../api-docs'

vi.mock('@/lib/queries', () => ({ useOpenApi: () => ({
  data: { paths: { '/health': { get: { summary: '健康检查' } }, '/api/jobs': { post: { summary: '创建任务' } } },
    servers: [{ url: 'https://example.test' }] },
  isPending: false, isFetching: false,
}) }))

describe('API 文档契约映射', () => {
  it('只从 OpenAPI paths 生成端点并保留 tag 与响应', () => {
    const endpoints = readOpenApiEndpoints({
      openapi: '3.1.0',
      paths: {
        '/api/nodes': {
          get: { tags: ['Nodes'], summary: '节点列表', responses: { 200: { description: '成功' } } },
          post: { tags: ['Nodes'], summary: '创建节点', responses: { 202: { description: '已接收' } } },
        },
      },
    })

    expect(endpoints).toHaveLength(2)
    expect(endpoints.map(endpoint => `${endpoint.method} ${endpoint.path}`)).toEqual([
      'GET /api/nodes',
      'POST /api/nodes',
    ])
    expect(endpoints[0].tag).toBe('Nodes')
    expect(endpoints[1].operation.responses?.[202]?.description).toBe('已接收')
  })

  it('展开的按钮关联对应命令，切换端点时收起此前的内容', () => {
    render(createElement(ApiDocsPage))
    const health = screen.getByRole('button', { name: /GET.*\/health/ })
    const jobs = screen.getByRole('button', { name: /POST.*\/api\/jobs/ })
    fireEvent.click(health)
    expect(health.getAttribute('aria-expanded')).toBe('true')
    expect(document.getElementById(health.getAttribute('aria-controls')!)?.textContent).toContain("curl -fsS 'https://example.test/health'")
    expect(screen.getByRole('link', { name: '打开 GET' }).getAttribute('href')).toBe('https://example.test/health')

    fireEvent.click(jobs)
    expect(health.getAttribute('aria-expanded')).toBe('false')
    expect(document.getElementById(jobs.getAttribute('aria-controls')!)?.textContent).toContain("curl -fsS -X POST 'https://example.test/api/jobs'")
    expect(screen.queryByRole('link', { name: '打开 GET' })).toBeNull()
  })

  it('只有 GET 端点允许在文档页打开', () => {
    expect(canOpenEndpoint({ method: 'GET' })).toBe(true)
    expect(canOpenEndpoint({ method: 'POST' })).toBe(false)
    expect(canOpenEndpoint({ method: 'PATCH' })).toBe(false)
    expect(canOpenEndpoint({ method: 'DELETE' })).toBe(false)
  })
})
