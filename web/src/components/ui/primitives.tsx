import type { ComponentProps, ReactNode } from 'react'
import { cn } from '@/lib/utils'

/** A panel. The dense scale means 12–16px padding, not 24. */
export function Card({ className, ...props }: ComponentProps<'div'>) {
  return (
    <div
      className={cn('rounded-lg border border-border bg-surface', className)}
      {...props}
    />
  )
}

export function CardHeader({ className, ...props }: ComponentProps<'div'>) {
  return (
    <div
      className={cn('flex items-center justify-between gap-3 border-b border-border px-4 py-3', className)}
      {...props}
    />
  )
}

export function CardBody({ className, ...props }: ComponentProps<'div'>) {
  return <div className={cn('p-4', className)} {...props} />
}

/** A section label: 12px, uppercase, muted. Used for every column header and
 *  panel title, so the eye learns one shape for "this is a label". */
export function Label({ className, ...props }: ComponentProps<'label'>) {
  return (
    <label
      className={cn(
        'block text-[12px] font-medium uppercase tracking-wide text-muted-foreground',
        className,
      )}
      {...props}
    />
  )
}

export function Input({ className, ...props }: ComponentProps<'input'>) {
  return (
    <input
      className={cn(
        'block h-9 w-full rounded-md border border-border bg-background px-3 text-[14px]',
        'text-foreground placeholder:text-muted-foreground',
        'transition-colors duration-150 hover:border-primary/40',
        'disabled:cursor-not-allowed disabled:opacity-50',
        className,
      )}
      {...props}
    />
  )
}

export function Textarea({ className, ...props }: ComponentProps<'textarea'>) {
  return (
    <textarea
      className={cn(
        // `block`: a textarea is inline-level by default, so it sits on the
        // parent's baseline and leaves ~7px of descender space beneath it.
        // A button aligned to the bottom of the row then hangs that far
        // below the field it belongs to.
        'block w-full rounded-md border border-border bg-background px-3 py-2 text-[14px]',
        'text-foreground placeholder:text-muted-foreground thin-scroll',
        'transition-colors duration-150 hover:border-primary/40 resize-y',
        className,
      )}
      {...props}
    />
  )
}

/**
 * A field: label, control, and — when there is one — an error *next to the
 * control it belongs to*, not collected at the top of the form where the
 * reader has to work out which input it means.
 */
export function Field({
  label,
  error,
  hint,
  htmlFor,
  children,
}: {
  label: string
  error?: string | undefined
  hint?: string | undefined
  htmlFor: string
  children: ReactNode
}) {
  const describedBy = error ? `${htmlFor}-error` : hint ? `${htmlFor}-hint` : undefined
  return (
    <div className="space-y-1.5">
      {/* A visible label, never a placeholder standing in for one: a
          placeholder vanishes the moment someone starts typing, which is
          exactly when they need to check what the field was. */}
      <Label htmlFor={htmlFor}>{label}</Label>
      <div aria-describedby={describedBy}>{children}</div>
      {error ? (
        <p id={`${htmlFor}-error`} role="alert" className="text-[12px] text-destructive">
          {error}
        </p>
      ) : hint ? (
        <p id={`${htmlFor}-hint`} className="text-[12px] text-muted-foreground">
          {hint}
        </p>
      ) : null}
    </div>
  )
}

/** A small count or state chip. */
export function Badge({
  tone = 'neutral',
  className,
  ...props
}: ComponentProps<'span'> & {
  tone?: 'neutral' | 'primary' | 'success' | 'warning' | 'destructive' | 'accent'
}) {
  // A `bg-<tone>/15` fill behind `text-<tone>` tints the background toward
  // the text's own hue, so the chip fights its own contrast: measured, every
  // tone landed between 2.50:1 and 4.50:1, under AA for 12px text, and
  // dropping the tint to 10% still left six of ten pairs failing. The chip
  // keeps the surface it sits on and carries its tone in the text and the
  // border instead, which measures 4.76:1 at worst across both themes.
  const tones = {
    neutral: 'border-border text-muted-foreground',
    primary: 'border-primary/40 text-primary',
    success: 'border-success/40 text-success',
    warning: 'border-warning/40 text-warning',
    destructive: 'border-destructive/40 text-destructive',
    accent: 'border-accent/40 text-accent',
  } as const
  return (
    <span
      className={cn(
        'inline-flex items-center gap-1 rounded border bg-surface px-1.5 py-0.5 text-[12px] font-medium',
        tones[tone],
        className,
      )}
      {...props}
    />
  )
}

/** The empty state for a whole screen: a title, a sentence, and whatever the
 *  caller wants the person to do next. */
export function Empty({
  icon,
  title,
  body,
  action,
}: {
  icon?: ReactNode
  title: string
  body: string
  action?: ReactNode
}) {
  return (
    <div className="flex flex-col items-center justify-center gap-3 px-6 py-16 text-center">
      {icon ? <div className="text-muted-foreground">{icon}</div> : null}
      <h2 className="text-[15px] font-semibold text-foreground">{title}</h2>
      <p className="max-w-md text-[13px] text-muted-foreground">{body}</p>
      {action}
    </div>
  )
}

/**
 * A skeleton.
 *
 * Shown for anything over ~300ms, which is everything on this backend. A
 * skeleton rather than a spinner where the shape of what is coming is known:
 * it reserves the space, so nothing jumps when the data lands.
 */
export function Skeleton({ className, ...props }: ComponentProps<'div'>) {
  return (
    <div
      aria-hidden
      className={cn('animate-pulse rounded bg-surface-raised', className)}
      {...props}
    />
  )
}
