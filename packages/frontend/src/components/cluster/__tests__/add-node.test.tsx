// @vitest-environment jsdom
import { describe, expect, it, vi } from 'vitest'
import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import * as setup from '@/lib/serverSetup'
import { apiService } from '@/lib/api'
import { AddNodeForm } from '@/components/cluster/AddNodeForm'

const passedPreflight = {
  success: true,
  data: {
    hostKey: 'sha256:fingerprint', architecture: 'x86_64',
    checks: [
      { key: 'ssh', label: 'SSH 认证', ok: true, detail: '连接与认证成功' },
      { key: 'systemd', label: 'systemd', ok: true, detail: '/usr/bin/systemctl' },
    ],
  },
  timestamp: '',
}

function fillPasswordForm() {
  fireEvent.change(screen.getByLabelText('服务器名称'), { target: { value: '新加坡' } })
  fireEvent.change(screen.getByLabelText('主机地址'), { target: { value: 'sg.example.com' } })
  fireEvent.change(screen.getByLabelText('地域标签'), { target: { value: 'SG' } })
  fireEvent.change(screen.getByLabelText('密码'), { target: { value: 'secret' } })
}

describe('AddNodeForm', () => {
  it('renders node and SSH fields without deployment controls', () => {
    render(<AddNodeForm isOpen onClose={() => {}} onComplete={() => {}} />)
    expect(screen.getByText('SSH 连接信息')).toBeDefined()
    expect(screen.getByRole('button', { name: '执行 SSH 预检' })).toBeDefined()
    expect(screen.queryByText('选择监听内核')).toBeNull()
  })

  it('uploads private-key files instead of accepting key text', async () => {
    render(<AddNodeForm isOpen onClose={() => {}} onComplete={() => {}} />)
    fireEvent.click(screen.getByRole('button', { name: '私钥' }))
    const file = new File(['private-key-content'], 'id_ed25519')
    fireEvent.change(screen.getByLabelText('私钥文件'), { target: { files: [file] } })
    await screen.findByText('id_ed25519')
    expect(screen.queryByLabelText('密码')).toBeNull()
  })

  it('runs SSH preflight, confirms host key, and creates only the node record', async () => {
    const preflightNode = vi.fn(async () => passedPreflight)
    const createNode = vi.fn(async () => ({ success: true, data: { id: 'node-sg' }, timestamp: '' }))
    const deployNode = vi.fn()
    const onComplete = vi.fn()
    render(<AddNodeForm isOpen onClose={() => {}} onComplete={onComplete} preflightNode={preflightNode} createNode={createNode} deployNode={deployNode} />)
    fillPasswordForm()
    fireEvent.click(screen.getByRole('button', { name: '执行 SSH 预检' }))
    const results = await screen.findByRole('button', { name: 'SSH 预检结果' })
    fireEvent.click(results)
    expect(results.getAttribute('aria-expanded')).toBe('false')
    expect(screen.getByText('sha256:fingerprint')).toBeDefined()
    fireEvent.click(results)
    expect(results.getAttribute('aria-expanded')).toBe('true')
    expect(screen.getByText('连接与认证成功')).toBeDefined()
    expect(preflightNode).toHaveBeenCalledTimes(1)
    expect(preflightNode).toHaveBeenCalledWith({ host: 'sg.example.com', user: 'root', port: 22, authMethod: 'password', password: 'secret' })
    fireEvent.click(screen.getByRole('checkbox', { name: '自动安装 Agent、识别协议内核并更新订阅' }))
    fireEvent.click(screen.getByRole('button', { name: '确认指纹并保存服务器' }))
    await waitFor(() => expect(onComplete).toHaveBeenCalledWith('node-sg'))
    expect(createNode).toHaveBeenCalledWith(expect.objectContaining({
      name: '新加坡', host: 'sg.example.com', location: 'SG', kernels: [], sshHostKey: 'sha256:fingerprint',
    }))
    expect(deployNode).not.toHaveBeenCalled()
  })

  it('keeps form values and creates nothing when preflight fails', async () => {
    const preflightNode = vi.fn(async () => { throw new Error('SSH 连接失败') })
    const createNode = vi.fn()
    render(<AddNodeForm isOpen onClose={() => {}} onComplete={() => {}} preflightNode={preflightNode} createNode={createNode} />)
    fillPasswordForm()
    fireEvent.click(screen.getByRole('button', { name: '执行 SSH 预检' }))
    expect(await screen.findByText('SSH 连接失败')).toBeDefined()
    expect((screen.getByLabelText('服务器名称') as HTMLInputElement).value).toBe('新加坡')
    expect(createNode).not.toHaveBeenCalled()
  })
})

it('shows live deployment progress and keeps the form open until installation settles', async () => {
  let finishInstall!: () => void
  const installing = new Promise<void>(resolve => { finishInstall = resolve })
  vi.spyOn(setup, 'deployAndWait').mockImplementationOnce(async (_node, _component, _operation, progress) => {
    progress('下载并安装已校验 Agent...')
    await installing
  })
  vi.spyOn(apiService, 'detectKernels').mockResolvedValueOnce([])
  const onClose = vi.fn()
  const onComplete = vi.fn()
  const createNode = vi.fn(async () => ({ success: true, data: { id: 'node-sg' }, timestamp: '' }))
  render(<AddNodeForm isOpen onClose={onClose} onComplete={onComplete} createNode={createNode} preflightNode={async () => passedPreflight} />)
  fillPasswordForm()
  fireEvent.click(screen.getByRole('button', { name: '执行 SSH 预检' }))
  fireEvent.click(await screen.findByRole('button', { name: '确认指纹并保存服务器' }))
  expect((await screen.findByRole('status')).textContent).toBe('下载并安装已校验 Agent...')
  fireEvent.keyDown(document, { key: 'Escape' })
  fireEvent.click(screen.getByRole('button', { name: '关闭弹窗' }))
  expect(onClose).not.toHaveBeenCalled()
  finishInstall()
  fireEvent.click(await screen.findByRole('button', { name: '稍后配置' }))
  expect(onComplete).toHaveBeenCalledWith('node-sg')
  vi.restoreAllMocks()
})

it('retries Agent installation without duplicating a saved server, then adopts and generates', async () => {
  const deploy = vi.spyOn(setup, 'deployAndWait').mockRejectedValueOnce(new Error('Agent 安装失败')).mockResolvedValue(undefined)
  const adopt = vi.spyOn(setup, 'adoptAndGenerate').mockResolvedValue(3)
  vi.spyOn(apiService, 'updateNode').mockResolvedValue({ success: true, timestamp: '' })
  vi.spyOn(apiService, 'detectKernels').mockResolvedValue([{ type: 'xray', installed: true, name: 'Xray', version: '1', defaultConfigPath: '/etc/xray/config.json' }])
  const createNode = vi.fn(async () => ({ success: true, data: { id: 'retry-server' }, timestamp: '' }))
  const onComplete = vi.fn()
  render(<AddNodeForm isOpen onClose={() => {}} onComplete={onComplete} createNode={createNode} preflightNode={async () => passedPreflight} />)
  fillPasswordForm()
  fireEvent.click(screen.getByRole('button', { name: '执行 SSH 预检' }))
  fireEvent.click(await screen.findByRole('button', { name: '确认指纹并保存服务器' }))
  await screen.findByText('Agent 安装失败')
  fireEvent.click(screen.getByRole('button', { name: '确认指纹并保存服务器' }))
  await waitFor(() => expect(onComplete).toHaveBeenCalledWith('retry-server'))
  expect(createNode).toHaveBeenCalledTimes(1)
  expect(deploy).toHaveBeenCalledTimes(2)
  expect(adopt).toHaveBeenCalledWith('retry-server', ['xray'])
  vi.restoreAllMocks()
})
