import { useCallback, useSyncExternalStore } from 'react'
import { useIsMutating, useMutation, useQueryClient } from '@tanstack/react-query'
import { apiService } from './api'
import { errorMessage } from './errorMessage'
import { queryKeys } from './queries/keys'
import type { TemplateDraft } from './templateTypes'

const draftKey = ['unsaved-template'] as const
const saveKey = ['save-template'] as const

export function useTemplateDraft() {
  const client = useQueryClient()
  const subscribe = useCallback((notify: () => void) => client.getQueryCache().subscribe(event => {
    if (event.query.queryKey[0] === draftKey[0]) notify()
  }), [client])
  const draft = useSyncExternalStore(subscribe, () => client.getQueryData<TemplateDraft>(draftKey) ?? null)
  function edit(next: TemplateDraft) {
    // Route changes may leave this client-only query without an observer for an entire editing session.
    client.setQueryDefaults(draftKey, { gcTime: Infinity })
    client.setQueryData(draftKey, next)
  }
  return { draft, edit }
}

export function useSaveTemplateDraft() {
  const client = useQueryClient()
  const saving = useIsMutating({ mutationKey: saveKey }) > 0
  const mutation = useMutation({
    mutationKey: saveKey,
    scope: { id: 'save-template' },
    mutationFn: async (fallback: TemplateDraft | void) => {
      // Read when the save actually starts; another queued save may have finished.
      let draft = client.getQueryData<TemplateDraft | null>(draftKey)
      let current = draft ?? fallback
      while (current) {
        const saved = await apiService.saveTemplate(current)
        if (!saved.success || !saved.data) throw new Error(errorMessage(saved.error, '保存模板失败'))
        await client.cancelQueries({ queryKey: queryKeys.template })
        client.setQueryData(queryKeys.template, saved.data)
        const latest = client.getQueryData<TemplateDraft | null>(draftKey)
        if (latest === draft) {
          if (draft) client.setQueryData(draftKey, null)
          break
        }
        current = latest ?? undefined
        draft = latest
      }
      if (current) void client.invalidateQueries({ queryKey: queryKeys.effectiveConfig })
    },
  })
  return { saving, save: mutation.mutateAsync }
}
