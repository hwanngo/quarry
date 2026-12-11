import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { ChevronDown, ChevronRight, Database, Lock, RefreshCw, Unlock } from 'lucide-react'
import { useState } from 'react'
import { SourceStatusPill } from '@/components/StatusPill'
import { Button } from '@/components/ui/button'
import { Card, CardBody, CardHeader, Empty, Input, Skeleton } from '@/components/ui/primitives'
import { Table, TableWrap, Td, Th, Tr } from '@/components/ui/table'
import { plural, useI18n } from '@/i18n'
import { api } from '@/lib/api'
import { formatCount, formatDateTime } from '@/lib/format'
import type { TableInfo } from '@/lib/types'

/**
 * Sources, and the schema annotation that makes retrieval work.
 *
 * The two things an admin does here are both inline — no modal, because a
 * modal per column would make describing thirty columns unbearable, and
 * describing columns is the single highest-leverage thing anyone can do for
 * answer quality.
 */
export function Sources() {
  const { dict, locale, t } = useI18n()
  const queryClient = useQueryClient()
  const [open, setOpen] = useState<string | null>(null)

  const { data: sources, isLoading } = useQuery({ queryKey: ['sources'], queryFn: api.sources })

  const sync = useMutation({
    mutationFn: api.syncSource,
    onSuccess: async (_, id) => {
      await queryClient.invalidateQueries({ queryKey: ['sources'] })
      await queryClient.invalidateQueries({ queryKey: ['schema', id] })
    },
  })

  if (isLoading) {
    return (
      <div className="space-y-3 p-4">
        <Skeleton className="h-16 w-full" />
        <Skeleton className="h-16 w-full" />
      </div>
    )
  }

  if (!sources || sources.length === 0) {
    return (
      <Empty
        icon={<Database className="size-6" aria-hidden />}
        title={dict.sources.emptyTitle}
        body={dict.sources.emptyBody}
      />
    )
  }

  return (
    <div className="mx-auto max-w-[1200px] space-y-3 p-4">
      <h1 className="text-[20px] font-semibold">{dict.sources.title}</h1>

      {sources.map((source) => {
        const isOpen = open === source.id
        return (
          <Card key={source.id}>
            {/* Wraps on a phone: the name keeps its width and the status and
                sync button move to a second line instead of out of the card. */}
            <CardHeader className="flex-wrap gap-y-2">
              <button
                type="button"
                className="flex min-w-0 flex-[1_1_auto] cursor-pointer items-center gap-2 text-left"
                onClick={() => setOpen(isOpen ? null : source.id)}
                aria-expanded={isOpen}
              >
                {isOpen ? (
                  <ChevronDown className="size-4 shrink-0" aria-hidden />
                ) : (
                  <ChevronRight className="size-4 shrink-0" aria-hidden />
                )}
                <span className="min-w-0 truncate text-[14px] font-medium">{source.name}</span>
                <span className="shrink-0 text-[12px] text-muted-foreground">
                  {dict.sourceKind[source.kind]}
                </span>
              </button>
              <div className="ml-auto flex shrink-0 items-center gap-2">
                <SourceStatusPill status={source.status} />
                <span className="hidden text-[12px] text-muted-foreground sm:inline">
                  {source.schema_synced_at
                    ? formatDateTime(source.schema_synced_at, locale)
                    : dict.sources.neverSynced}
                </span>
                <Button
                  variant="outline"
                  size="sm"
                  onClick={() => sync.mutate(source.id)}
                  disabled={sync.isPending && sync.variables === source.id}
                >
                  <RefreshCw
                    className={
                      sync.isPending && sync.variables === source.id ? 'animate-spin' : ''
                    }
                    aria-hidden
                  />
                  {sync.isPending && sync.variables === source.id
                    ? dict.sources.syncing
                    : dict.sources.sync}
                </Button>
              </div>
            </CardHeader>

            {/* The status detail is a stable code, translated here — the
                backend never writes the sentence. */}
            {source.status_detail ? (
              <CardBody className="border-b border-border py-2">
                <p className="text-[12px] text-destructive">
                  {t((d) => d.error[source.status_detail as keyof typeof d.error] ?? '')}
                </p>
              </CardBody>
            ) : null}

            {isOpen ? <SchemaPanel sourceId={source.id} /> : null}
          </Card>
        )
      })}
    </div>
  )
}

function SchemaPanel({ sourceId }: { sourceId: string }) {
  const { dict, locale, t } = useI18n()
  const { data, isLoading } = useQuery({
    queryKey: ['schema', sourceId],
    queryFn: () => api.schema(sourceId),
  })

  if (isLoading) {
    return (
      <CardBody className="space-y-2">
        <Skeleton className="h-6 w-48" />
        <Skeleton className="h-32 w-full" />
      </CardBody>
    )
  }
  if (!data || data.length === 0) {
    return (
      <CardBody>
        <p className="text-[13px] text-muted-foreground">{dict.error.NO_SCHEMA_INDEXED}</p>
      </CardBody>
    )
  }

  return (
    <CardBody className="space-y-4">
      <p className="text-[12px] text-muted-foreground">
        {t((d) => d.sources.tables, { count: formatCount(data.length, locale) })}
      </p>
      {data.map((table) => (
        <TablePanel key={`${table.schema}.${table.name}`} sourceId={sourceId} table={table} />
      ))}
    </CardBody>
  )
}

function TablePanel({ sourceId, table }: { sourceId: string; table: TableInfo }) {
  const { dict, locale, t } = useI18n()
  const queryClient = useQueryClient()
  const qualified = `${table.schema}.${table.name}`

  const annotate = useMutation({
    mutationFn: (body: {
      column: string
      description?: string
      description_vi?: string
      sensitive?: boolean
    }) => {
      const { column, ...rest } = body
      return api.annotateColumn(sourceId, qualified, column, rest)
    },
    onSuccess: () => queryClient.invalidateQueries({ queryKey: ['schema', sourceId] }),
  })

  return (
    <section className="space-y-2">
      <header className="flex flex-wrap items-baseline gap-2">
        <h3 className="font-mono text-[13px] font-medium text-foreground">{qualified}</h3>
        <span className="text-[12px] text-muted-foreground">
          {t((d) => d.sources.columns, { count: table.columns.length })}
          {' · '}
          {table.approx_rows === undefined || table.approx_rows === null
            ? // Honest about not knowing rather than printing 0: a 0 would
              // tell the reader the table is empty.
              dict.sources.rowsUnknown
            : t(
                (d) =>
                  plural(
                    locale,
                    { one: d.sources.rowsApproxOne, other: d.sources.rowsApprox },
                    table.approx_rows!,
                  ),
                { count: formatCount(table.approx_rows!, locale) },
              )}
        </span>
      </header>
      {table.description ? (
        <p className="text-[12px] text-muted-foreground">{table.description}</p>
      ) : null}

      <TableWrap label={dict.sources.schema}>
        <Table>
          <thead>
            <Tr>
              <Th>{dict.sources.name}</Th>
              <Th>{dict.sources.kind}</Th>
              <Th>{dict.sources.describe}</Th>
              <Th>{dict.sources.sensitive}</Th>
            </Tr>
          </thead>
          <tbody>
            {table.columns.map((column) => (
              <Tr key={column.name}>
                <Td>
                  <span className="font-mono text-[13px]">{column.name}</span>
                  {column.primary_key ? (
                    <span className="ml-1.5 text-[11px] text-accent">
                      {dict.sources.primaryKey}
                    </span>
                  ) : null}
                </Td>
                <Td>
                  <span className="font-mono text-[12px] text-muted-foreground">
                    {column.data_type}
                    {column.nullable ? ` · ${dict.sources.nullable}` : ''}
                  </span>
                </Td>
                <Td>
                  <Input
                    aria-label={`${dict.sources.describe}: ${column.name}`}
                    defaultValue={
                      locale === 'vi-VN'
                        ? (column.description_vi ?? '')
                        : (column.description ?? '')
                    }
                    placeholder={dict.sources.describePlaceholder}
                    className="h-8 text-[13px]"
                    // On blur, not on every keystroke: a request per
                    // character would be thirty requests per description.
                    onBlur={(event) => {
                      const value = event.target.value.trim()
                      const current =
                        locale === 'vi-VN' ? column.description_vi : column.description
                      if (value === (current ?? '')) return
                      annotate.mutate({
                        column: column.name,
                        ...(locale === 'vi-VN'
                          ? { description_vi: value }
                          : { description: value }),
                      })
                    }}
                  />
                </Td>
                <Td>
                  <Button
                    variant={column.sensitive ? 'secondary' : 'ghost'}
                    size="sm"
                    aria-pressed={column.sensitive}
                    title={column.sensitive ? dict.sources.sensitiveOn : dict.sources.sensitiveOff}
                    onClick={() =>
                      annotate.mutate({ column: column.name, sensitive: !column.sensitive })
                    }
                  >
                    {column.sensitive ? (
                      <Lock className="text-warning" aria-hidden />
                    ) : (
                      <Unlock aria-hidden />
                    )}
                    <span className="hidden sm:inline">
                      {column.sensitive ? dict.sources.sensitiveOn : dict.sources.sensitiveOff}
                    </span>
                  </Button>
                </Td>
              </Tr>
            ))}
          </tbody>
        </Table>
      </TableWrap>
      <p className="text-[12px] text-muted-foreground">{dict.sources.descriptionHelp}</p>
    </section>
  )
}
