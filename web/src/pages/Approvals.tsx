import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Check, ClipboardCheck, X } from 'lucide-react'
import { useState } from 'react'
import { ActionStatusPill } from '@/components/StatusPill'
import { Button } from '@/components/ui/button'
import { Card, CardBody, CardHeader, Empty, Field, Input, Skeleton } from '@/components/ui/primitives'
import { Table, TableWrap, Td, Th, Tr } from '@/components/ui/table'
import { useI18n } from '@/i18n'
import { api } from '@/lib/api'
import { formatDateTime, formatRelative } from '@/lib/format'
import type { PendingAction } from '@/lib/types'

/**
 * The approvals queue.
 *
 * Nothing on this page has happened yet, and the page says so at the top —
 * the whole guarantee of this product is that a write waits for a person, and
 * a person looking at a list of writes needs to know immediately whether they
 * are reading a plan or a log.
 *
 * Approve is affirmative. Reject is outline, not red: rejecting a write is a
 * normal decision, and a red button would make a routine act look like a
 * warning.
 *
 * Decided rows stay. Nothing disappears from an audit surface.
 */
export function Approvals() {
  const { dict } = useI18n()
  const { data: actions, isLoading } = useQuery({
    queryKey: ['actions'],
    queryFn: api.actions,
    // Someone else may approve while this is open, and a stale queue invites
    // two people to decide the same thing.
    refetchInterval: 15_000,
  })

  if (isLoading) {
    return (
      <div className="space-y-3 p-4">
        <Skeleton className="h-40 w-full" />
      </div>
    )
  }

  const pending = actions?.filter((a) => a.status === 'pending') ?? []
  const decided = actions?.filter((a) => a.status !== 'pending') ?? []

  return (
    <div className="mx-auto max-w-[900px] space-y-4 p-4">
      <div>
        <h1 className="text-[20px] font-semibold">{dict.approvals.title}</h1>
        <p className="text-[13px] text-muted-foreground">{dict.approvals.subtitle}</p>
      </div>

      {pending.length === 0 && decided.length === 0 ? (
        <Empty
          icon={<ClipboardCheck className="size-6" aria-hidden />}
          title={dict.approvals.emptyTitle}
          body={dict.approvals.emptyBody}
        />
      ) : null}

      {pending.map((action) => (
        <ActionCard key={action.id} action={action} />
      ))}

      {decided.length > 0 ? (
        <section className="space-y-2 pt-2">
          {decided.map((action) => (
            <ActionCard key={action.id} action={action} />
          ))}
        </section>
      ) : null}
    </div>
  )
}

function ActionCard({ action }: { action: PendingAction }) {
  const { dict, locale, t, te } = useI18n()
  const queryClient = useQueryClient()
  const [note, setNote] = useState('')
  const [confirming, setConfirming] = useState(false)

  const decide = useMutation({
    mutationFn: (verdict: 'approve' | 'reject') =>
      verdict === 'approve'
        ? api.approveAction(action.id, note || undefined)
        : api.rejectAction(action.id, note || undefined),
    onSuccess: () => queryClient.invalidateQueries({ queryKey: ['actions'] }),
  })

  const pending = action.status === 'pending'
  const expired = new Date(action.expires_at).getTime() < Date.now()

  return (
    <Card>
      <CardHeader>
        <div className="min-w-0 flex-1">
          <p className="text-[14px] font-medium">{action.summary}</p>
          <p className="text-[12px] text-muted-foreground">
            <span className="font-mono">{action.tool}</span>
            {action.requested_by
              ? ` · ${t((d) => d.approvals.requestedBy, { who: action.requested_by! })}`
              : null}
            {pending
              ? ` · ${
                  expired
                    ? dict.approvals.expired
                    : t((d) => d.approvals.expires, {
                        when: formatRelative(action.expires_at, locale),
                      })
                }`
              : action.decided_at
                ? ` · ${t((d) => d.approvals.decidedBy, {
                    who: action.decided_by ?? dict.common.none,
                    when: formatDateTime(action.decided_at, locale),
                  })}`
                : null}
          </p>
        </div>
        <ActionStatusPill status={action.status} />
      </CardHeader>

      <CardBody className="space-y-3">
        {/* Exactly what would change, as a table. A JSON blob would be
            unreviewable, and an unreviewable approval is a rubber stamp. */}
        <div>
          <p className="mb-1.5 text-[12px] font-medium uppercase tracking-wide text-muted-foreground">
            {dict.approvals.payload}
          </p>
          <PayloadTable payload={action.payload} />
        </div>

        {action.error_code ? (
          <p role="alert" className="text-[13px] text-destructive">
            {te({ code: action.error_code })}
          </p>
        ) : null}
        {action.result && !pending ? (
          <p className="font-mono text-[12px] text-muted-foreground">{action.result}</p>
        ) : null}

        {pending && !expired ? (
          <div className="space-y-3 border-t border-border pt-3">
            <Field label={dict.approvals.note} htmlFor={`note-${action.id}`}>
              <Input
                id={`note-${action.id}`}
                value={note}
                placeholder={dict.approvals.notePlaceholder}
                onChange={(event) => setNote(event.target.value)}
              />
            </Field>

            {confirming ? (
              <div className="flex flex-wrap items-center gap-2 rounded-md bg-warning/10 p-3">
                <p className="min-w-0 flex-1 text-[13px] text-warning">
                  {dict.approvals.approveConfirm}
                </p>
                <Button
                  variant="success"
                  size="sm"
                  onClick={() => decide.mutate('approve')}
                  disabled={decide.isPending}
                >
                  <Check aria-hidden />
                  {dict.common.confirm}
                </Button>
                <Button variant="ghost" size="sm" onClick={() => setConfirming(false)}>
                  {dict.common.cancel}
                </Button>
              </div>
            ) : (
              <div className="flex items-center gap-2">
                <Button variant="success" onClick={() => setConfirming(true)}>
                  <Check aria-hidden />
                  {dict.approvals.approve}
                </Button>
                <Button
                  variant="outline"
                  onClick={() => decide.mutate('reject')}
                  disabled={decide.isPending}
                >
                  <X aria-hidden />
                  {dict.approvals.reject}
                </Button>
              </div>
            )}
          </div>
        ) : null}
      </CardBody>
    </Card>
  )
}

/** The payload as a table when it is rows, as formatted JSON when it is not. */
function PayloadTable({ payload }: { payload: unknown }) {
  const { dict } = useI18n()
  const rows =
    payload && typeof payload === 'object' && 'rows' in payload
      ? (payload as { rows?: unknown }).rows
      : null

  if (Array.isArray(rows) && rows.length > 0 && typeof rows[0] === 'object') {
    const columns = Object.keys(rows[0] as Record<string, unknown>)
    return (
      <TableWrap label={dict.approvals.payload} className="max-h-64 overflow-y-auto">
        <Table>
          <thead>
            <Tr>
              {columns.map((c) => (
                <Th key={c}>{c}</Th>
              ))}
            </Tr>
          </thead>
          <tbody>
            {rows.slice(0, 50).map((row, index) => (
              <Tr key={index}>
                {columns.map((c) => (
                  <Td key={c}>{String((row as Record<string, unknown>)[c] ?? '—')}</Td>
                ))}
              </Tr>
            ))}
          </tbody>
        </Table>
      </TableWrap>
    )
  }

  return (
    <pre className="thin-scroll max-h-64 overflow-auto rounded-md border border-border bg-background p-3">
      <code className="font-mono text-[12px]">{JSON.stringify(payload, null, 2)}</code>
    </pre>
  )
}
