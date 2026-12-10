import {
  AlertTriangle,
  Ban,
  Check,
  CircleDashed,
  Clock,
  Hourglass,
  Loader2,
  XCircle,
} from 'lucide-react'
import type { ReactNode } from 'react'
import { Badge } from './ui/primitives'
import { useI18n } from '@/i18n'
import type { ActionStatus, RunStatus, SourceStatus } from '@/lib/types'

/**
 * Status, as an icon *and* a word.
 *
 * Never colour alone. Roughly 8% of men cannot separate the red from the
 * green, and a screenshot pasted into a chat loses whatever legend explained
 * it. So each state carries a shape and a label, and the colour is the third
 * signal rather than the only one.
 */

type Tone = 'neutral' | 'primary' | 'success' | 'warning' | 'destructive'

function Pill({ tone, icon, label }: { tone: Tone; icon: ReactNode; label: string }) {
  return (
    <Badge tone={tone}>
      {icon}
      {label}
    </Badge>
  )
}

export function RunStatusPill({ status }: { status: RunStatus }) {
  const { dict } = useI18n()
  const map: Record<RunStatus, { tone: Tone; icon: ReactNode }> = {
    running: { tone: 'primary', icon: <Loader2 className="animate-spin" aria-hidden /> },
    succeeded: { tone: 'success', icon: <Check aria-hidden /> },
    failed: { tone: 'destructive', icon: <XCircle aria-hidden /> },
    cancelled: { tone: 'neutral', icon: <Ban aria-hidden /> },
    awaiting_approval: { tone: 'warning', icon: <Hourglass aria-hidden /> },
    step_limit: { tone: 'warning', icon: <AlertTriangle aria-hidden /> },
    budget_exceeded: { tone: 'warning', icon: <AlertTriangle aria-hidden /> },
  }
  const { tone, icon } = map[status]
  return <Pill tone={tone} icon={icon} label={dict.runStatus[status]} />
}

export function SourceStatusPill({ status }: { status: SourceStatus }) {
  const { dict } = useI18n()
  const map: Record<SourceStatus, { tone: Tone; icon: ReactNode }> = {
    ready: { tone: 'success', icon: <Check aria-hidden /> },
    unreachable: { tone: 'destructive', icon: <XCircle aria-hidden /> },
    auth_failed: { tone: 'destructive', icon: <Ban aria-hidden /> },
    pending: { tone: 'neutral', icon: <CircleDashed aria-hidden /> },
  }
  const { tone, icon } = map[status]
  return <Pill tone={tone} icon={icon} label={dict.sourceStatus[status]} />
}

export function ActionStatusPill({ status }: { status: ActionStatus }) {
  const { dict } = useI18n()
  const map: Record<ActionStatus, { tone: Tone; icon: ReactNode; label: string }> = {
    pending: { tone: 'warning', icon: <Clock aria-hidden />, label: dict.approvals.pending.replace('{count} ', '') },
    approved: { tone: 'success', icon: <Check aria-hidden />, label: dict.approvals.approved },
    executed: { tone: 'success', icon: <Check aria-hidden />, label: dict.approvals.approved },
    rejected: { tone: 'neutral', icon: <Ban aria-hidden />, label: dict.approvals.rejected },
    failed: { tone: 'destructive', icon: <XCircle aria-hidden />, label: dict.approvals.failed },
    expired: { tone: 'neutral', icon: <Clock aria-hidden />, label: dict.approvals.expired },
  }
  const { tone, icon, label } = map[status]
  return <Pill tone={tone} icon={icon} label={label} />
}
