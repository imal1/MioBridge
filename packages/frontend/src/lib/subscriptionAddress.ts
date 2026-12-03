import { useQuery } from '@tanstack/react-query'
import { getBasePath, withBasePath } from './basePath'
import type { ArtifactState } from './types'

async function readAddress({ signal }: { signal: AbortSignal }) {
  const response = await fetch(withBasePath('/api/auth/session'), { signal, cache: 'no-store' })
  if (!response.ok) throw new Error('无法读取订阅地址')
  const session = await response.json()
  if (typeof session.subscriptionRequired !== 'boolean' ||
    (session.subscriptionRequired && !(typeof session.subscriptionToken === 'string' && session.subscriptionToken))) {
    throw new Error('无法读取订阅令牌设置')
  }
  const base = new URL(session.publicBaseUrl || `${window.location.origin}${getBasePath() || '/'}`)
  if (!['http:', 'https:'].includes(base.protocol)) throw new Error('订阅公网地址无效')
  base.pathname = base.pathname.replace(/\/*$/, '/')
  base.search = ''
  base.hash = ''
  return { base: base.href, token: session.subscriptionRequired ? String(session.subscriptionToken) : '' }
}

export function useSubscriptionAddress(enabled = true) {
  const session = useQuery({ queryKey: ['subscription-address'], queryFn: readAddress, enabled, gcTime: 0, staleTime: 0 })
  function address(name: ArtifactState['name'], download = false) {
    if (!session.data || session.isError) return ''
    const url = new URL(name, session.data.base)
    if (session.data.token) url.searchParams.set('token', session.data.token)
    if (download) url.searchParams.set('download', '1')
    return url.href
  }
  return { session, address }
}
