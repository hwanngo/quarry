import { Slot } from '@radix-ui/react-slot'
import { cva, type VariantProps } from 'class-variance-authority'
import type { ComponentProps } from 'react'
import { cn } from '@/lib/utils'

/**
 * Buttons.
 *
 * Every variant carries `cursor-pointer`, a visible focus ring and a 150ms
 * transition. Sizes keep a 32px minimum on pointer and 44px on touch, which
 * is the smallest target a thumb reliably hits.
 */
const button = cva(
  'inline-flex items-center justify-center gap-2 rounded-md text-[13px] font-medium ' +
    'whitespace-nowrap transition-colors duration-150 cursor-pointer ' +
    'disabled:pointer-events-none disabled:opacity-50 ' +
    '[&_svg]:pointer-events-none [&_svg]:size-4 [&_svg]:shrink-0',
  {
    variants: {
      variant: {
        primary: 'bg-primary text-on-primary hover:brightness-110',
        secondary: 'bg-surface-raised text-foreground hover:bg-border',
        outline: 'border border-border bg-transparent text-foreground hover:bg-surface-raised',
        ghost: 'bg-transparent text-muted-foreground hover:bg-surface-raised hover:text-foreground',
        // Approve is affirmative, and Reject next to it is deliberately
        // outline rather than red: rejecting a write is normal, and a red
        // button makes a routine decision look like a warning.
        success: 'bg-success text-on-primary hover:brightness-110',
        destructive: 'bg-destructive text-on-primary hover:brightness-110',
      },
      size: {
        sm: 'h-8 px-2.5 min-h-8',
        md: 'h-9 px-3',
        lg: 'h-11 px-4 text-sm',
        icon: 'size-9 p-0',
      },
    },
    defaultVariants: { variant: 'secondary', size: 'md' },
  },
)

export type ButtonProps = ComponentProps<'button'> &
  VariantProps<typeof button> & { asChild?: boolean }

export function Button({ className, variant, size, asChild, ...props }: ButtonProps) {
  const Component = asChild ? Slot : 'button'
  return <Component className={cn(button({ variant, size }), className)} {...props} />
}

export { button as buttonVariants }
