import type { ReactNode } from 'react'
import { Tabs, TabsList, TabsTrigger, TabsContent } from '@/components/ui/tabs'

type Section = { key: string; label: string }
export function SectionTabs<T extends Section>({ label, sections, value, onValueChange, className, panelClassName, children }: {
  label: string; sections: readonly T[]; value: string; onValueChange: (value: string) => void; className?: string
  panelClassName?: string; children: (section: T) => ReactNode
}) {
  return <Tabs value={value} onValueChange={onValueChange} className={className}>
    <TabsList aria-label={label}>{sections.map(section => <TabsTrigger key={section.key} value={section.key}>{section.label}</TabsTrigger>)}</TabsList>
    {sections.map(section => <TabsContent key={section.key} value={section.key} className={panelClassName}>{children(section)}</TabsContent>)}
  </Tabs>
}
