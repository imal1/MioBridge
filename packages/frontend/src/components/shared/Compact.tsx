import type { ReactNode } from 'react';
import { badgeVariants } from '@/components/ui/badge';

export function StatusPill({ tone, children }: { tone: 'success' | 'warning' | 'danger' | 'muted'; children: ReactNode }) {
  const classes = { success: 'bg-[var(--success-bg)] text-[var(--success)]', warning: 'bg-[var(--warning-bg)] text-[var(--warning)]', danger: 'bg-[var(--danger-bg)] text-[var(--danger)]', muted: 'bg-muted text-muted-foreground' };
  return <span className={badgeVariants({ variant: "secondary", className: classes[tone] })}>{children}</span>;
}
export function InfoCell({ label, children }: { label: string; children: ReactNode }) {
  return <div style={{ padding: '9px 12px', borderRadius: 10, background: 'var(--card2)' }}><p style={{ margin: 0, fontSize: 10.5, color: 'var(--muted-foreground)' }}>{label}</p><p style={{ margin: '2px 0 0', fontSize: 12.5, fontWeight: 600 }}>{children}</p></div>;
}
