import type { Key, ReactNode } from 'react'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { cn } from '@/lib/utils'

interface RecordTableProps<T> {
  label: string
  headings: string[]
  records: readonly T[]
  rowKey: (record: T) => Key
  error?: ReactNode
  empty: ReactNode
  children: (record: T) => ReactNode
  className?: string
  headerClassName?: string
  bodyClassName?: string
  rowClassName?: string
}

export function RecordTable<T>({ label, headings, records, rowKey, error, empty, children,
  className, headerClassName, bodyClassName, rowClassName }: RecordTableProps<T>) {
  return <Table aria-label={label} className={cn('[&_td]:p-2 [&_td]:align-middle', className)}>
    <TableHeader className={headerClassName}>
      <TableRow>
        {headings.map((heading, index) => <TableHead key={heading} scope="col"
          className={index === headings.length - 1 ? 'text-right' : undefined}>{heading}</TableHead>)}
      </TableRow>
    </TableHeader>
    <TableBody className={bodyClassName}>
      {records.map(record => <TableRow key={rowKey(record)} className={rowClassName}>{children(record)}</TableRow>)}
      {(error || !records.length) && <TableRow><TableCell colSpan={headings.length} className="text-center text-muted-foreground">{error || empty}</TableCell></TableRow>}
    </TableBody>
  </Table>
}
