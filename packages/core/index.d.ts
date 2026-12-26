// Wire types consumed by the Vite dashboard. The implementation lives in Rust.
export type UntestedReason = 'not-run' | 'missing-kernel' | 'unsupported-config' | 'restricted-address' | 'dns-timeout' | 'probe-unavailable';
export type ExternalRefreshProgress = { phase: 'fetching' | 'parsing' | 'saving' }
  | { phase: 'probing'; completed: number; total: number };

export interface TemplateGroup { name: string; type: string; enabled: boolean; members: string[] }
export interface RulePack { id: string; name: string; target: string; rules: string[] }
export interface TemplateDraft {
  resetGroups?: boolean;
  overrides: Record<string, boolean>;
  groups: TemplateGroup[];
  rules: string[];
  packs: { id: string; target: string }[];
  fallback: string;
}

type Health = 'reachable' | 'unreachable' | 'untested';
export interface TemplateLine {
  id: string; name: string; protocol: string; ownerId: string; ownerName: string;
  kind: 'server' | 'external'; health: Health; checkedAt: string | null; selected: boolean; defaultSelected: boolean;
}
export interface TemplateEditorView {
  origin: 'user' | 'default';
  lines: TemplateLine[];
  draft: TemplateDraft;
  presets: TemplateGroup[];
  rulePacks: RulePack[];
  preview: string;
}
