import type { ComponentProps } from 'react'
import { cn } from '@/lib/utils'

/**
 * A real `<table>`, not a grid of divs: a screen reader announces a table's
 * rows and columns, and nothing reproduces that from CSS.
 *
 * The wrapper scrolls horizontally so a wide result never makes the page
 * scroll sideways.
 */
export function TableWrap({ className, label, ...props }: ComponentProps<'div'> & { label: string }) {
  return (
    // `tabIndex` is what lets a keyboard reach the scrollbar: without it a
    // wide result is readable with a mouse and truncated without one
    // (WCAG 2.1.1). A focusable region needs a name, hence `label`.
    <div
      role="region"
      aria-label={label}
      tabIndex={0}
      className={cn('thin-scroll overflow-x-auto rounded-md border border-border', className)}
      {...props}
    />
  )
}

export function Table({ className, ...props }: ComponentProps<'table'>) {
  return <table className={cn('w-full border-collapse text-[13px]', className)} {...props} />
}

export function Th({
  className,
  numeric,
  ...props
}: ComponentProps<'th'> & { numeric?: boolean }) {
  return (
    <th
      scope="col"
      className={cn(
        'sticky top-0 z-10 whitespace-nowrap border-b border-border bg-surface-raised',
        'px-3 py-2 text-left text-[12px] font-medium uppercase tracking-wide',
        'text-muted-foreground',
        numeric && 'text-right',
        className,
      )}
      {...props}
    />
  )
}

export function Td({
  className,
  numeric,
  ...props
}: ComponentProps<'td'> & { numeric?: boolean }) {
  return (
    <td
      className={cn(
        'border-b border-border/60 px-3 py-1.5 align-top',
        // Tabular figures, right-aligned: a column of numbers is only
        // comparable if the digits line up vertically.
        numeric && 'nums text-right',
        className,
      )}
      {...props}
    />
  )
}

export function Tr({ className, ...props }: ComponentProps<'tr'>) {
  return (
    <tr
      className={cn('transition-colors duration-150 hover:bg-surface-raised/60', className)}
      {...props}
    />
  )
}
