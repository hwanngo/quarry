import { useQuery } from '@tanstack/react-query'
import { Send, Sparkles, ThumbsDown, ThumbsUp, X } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { LazyChart } from '@/components/LazyChart'
import { ResultTable } from '@/components/ResultTable'
import { SqlBlock } from '@/components/SqlBlock'
import { Trace, TraceFooter, rowsFromEvents } from '@/components/Trace'
import { Button } from '@/components/ui/button'
import { Card, CardBody, Empty, Label, Textarea } from '@/components/ui/primitives'
import { useI18n } from '@/i18n'
import { useAsk } from '@/hooks/useAsk'
import { api } from '@/lib/api'

const EXAMPLES: Record<string, string[]> = {
  'en-US': [
    'What is revenue by product category?',
    'Which customers owe the most, and how overdue are they?',
    'How many appointments were no-shows last month?',
  ],
  'vi-VN': [
    'Doanh thu theo từng danh mục sản phẩm?',
    'Đại lý nào đang nợ nhiều nhất và quá hạn bao lâu?',
    'Tháng trước có bao nhiêu lịch hẹn bệnh nhân không đến?',
  ],
}

/**
 * The main screen.
 *
 * Left: the question, the answer, and under it the SQL, the rows and the
 * chart. Right: what the agent did, arriving as it happens — because a local
 * model takes 20–40 seconds and a spinner for 40 seconds reads as broken,
 * while a list of steps reads as work.
 */
export function Ask({ onSourcePicked }: { onSourcePicked?: (id: string) => void }) {
  const { dict, locale, t, te } = useI18n()
  const { state, send, cancel, reset } = useAsk()
  const [question, setQuestion] = useState('')
  const [sourceId, setSourceId] = useState<string>('')
  const [feedbackSent, setFeedbackSent] = useState(false)
  const answerRef = useRef<HTMLDivElement>(null)

  const { data: sources = [] } = useQuery({ queryKey: ['sources'], queryFn: api.sources })

  // The first ready source, chosen for them: a picker that starts empty makes
  // the first question fail for a reason that is not the user's fault.
  useEffect(() => {
    if (!sourceId && sources.length > 0) {
      const ready = sources.find((s) => s.status === 'ready') ?? sources[0]
      if (ready) {
        setSourceId(ready.id)
        onSourcePicked?.(ready.id)
      }
    }
  }, [sources, sourceId, onSourcePicked])

  const running = state.status === 'running'

  function submit(event?: React.FormEvent) {
    event?.preventDefault()
    const text = question.trim()
    if (!text || !sourceId || running) return
    setFeedbackSent(false)
    send(text, sourceId, locale)
  }

  async function vote(verdict: 'good' | 'bad') {
    if (!state.runId) return
    setFeedbackSent(true)
    await api.feedback(state.runId, { verdict }).catch(() => undefined)
  }

  const traceRows = rowsFromEvents(state.events, dict, t, te)

  return (
    <div className="flex h-[calc(100vh-3rem)] min-w-0">
      <section className="thin-scroll flex min-w-0 flex-1 flex-col overflow-y-auto">
        <div className="mx-auto w-full max-w-[920px] flex-1 px-4 py-4">
          {state.status === 'idle' ? (
            <Empty
              icon={<Sparkles className="size-6" aria-hidden />}
              title={dict.ask.emptyTitle}
              body={dict.ask.emptyBody}
              action={
                <div className="mt-2 flex flex-col items-stretch gap-2">
                  <Label className="text-center">{dict.ask.examples}</Label>
                  {(EXAMPLES[locale] ?? EXAMPLES['en-US']!).map((example) => (
                    <button
                      key={example}
                      type="button"
                      onClick={() => setQuestion(example)}
                      className="cursor-pointer rounded-md border border-border px-3 py-2 text-left text-[13px] text-muted-foreground transition-colors duration-150 hover:border-primary/40 hover:text-foreground"
                    >
                      {example}
                    </button>
                  ))}
                </div>
              }
            />
          ) : (
            <div className="space-y-4">
              <h1 className="text-[15px] font-semibold text-foreground">{state.question}</h1>

              <Card>
                <CardBody className="space-y-4">
                  {/* Polite, not assertive: an answer that interrupts the
                      user's own screen reader mid-sentence is worse than one
                      announced a moment later. */}
                  <div
                    ref={answerRef}
                    aria-live="polite"
                    aria-busy={running}
                    className="min-h-6 whitespace-pre-wrap text-[15px] leading-relaxed text-foreground"
                  >
                    {state.answer ||
                      (running ? (
                        <span className="text-muted-foreground">{dict.ask.thinking}</span>
                      ) : null)}
                  </div>

                  {state.error ? (
                    <p role="alert" className="text-[13px] text-destructive">
                      {te(state.error)}
                    </p>
                  ) : null}

                  {/* Provenance, not an appendix: the SQL sits directly under
                      the number it produced. */}
                  {state.sql.map((sql, index) => (
                    <SqlBlock key={index} sql={sql} />
                  ))}

                  {state.result ? <ResultTable result={state.result} /> : null}
                  {state.chart && state.result ? (
                    <LazyChart spec={state.chart} result={state.result} />
                  ) : null}

                  {/* Below 1280px there is no room for the side column, and
                      without this the whole 20-40s wait would be the word
                      "Working…" — which is the spinner-for-40-seconds problem
                      the side panel exists to avoid. Same rows, same
                      component, folded into the answer instead. */}
                  {traceRows.length > 0 ? (
                    <details
                      open={running}
                      className="rounded-md border border-border xl:hidden"
                    >
                      <summary className="cursor-pointer px-3 py-2 text-[12px] font-medium uppercase tracking-wide text-muted-foreground">
                        {dict.ask.trace}
                        {running ? ` · ${dict.ask.thinking}` : ''}
                      </summary>
                      <div className="max-h-64 overflow-y-auto">
                        <Trace rows={traceRows} />
                      </div>
                    </details>
                  ) : null}

                  {state.status !== 'running' && state.answer ? (
                    <div className="flex items-center gap-2 border-t border-border pt-3">
                      {feedbackSent ? (
                        <span className="text-[12px] text-success">
                          {dict.ask.feedbackThanks}
                        </span>
                      ) : (
                        <>
                          <Button variant="ghost" size="sm" onClick={() => vote('good')}>
                            <ThumbsUp aria-hidden />
                            {dict.ask.helpful}
                          </Button>
                          <Button variant="ghost" size="sm" onClick={() => vote('bad')}>
                            <ThumbsDown aria-hidden />
                            {dict.ask.notHelpful}
                          </Button>
                        </>
                      )}
                      <Button variant="ghost" size="sm" className="ml-auto" onClick={reset}>
                        {dict.ask.newConversation}
                      </Button>
                    </div>
                  ) : null}
                </CardBody>
              </Card>
            </div>
          )}
        </div>

        <form
          onSubmit={submit}
          className="sticky bottom-0 border-t border-border bg-surface/95 px-4 py-3 backdrop-blur"
        >
          <div className="mx-auto flex w-full max-w-[920px] items-end gap-2">
            <div className="min-w-0 flex-1">
              <label className="sr-only" htmlFor="question">
                {dict.ask.send}
              </label>
              <Textarea
                id="question"
                rows={2}
                value={question}
                placeholder={dict.ask.placeholder}
                onChange={(event) => setQuestion(event.target.value)}
                onKeyDown={(event) => {
                  // Return sends, shift+return is a newline: the shape every
                  // chat has, and surprising people here is pointless.
                  if (event.key === 'Enter' && !event.shiftKey) {
                    event.preventDefault()
                    submit()
                  }
                }}
              />
            </div>
            {running ? (
              <Button type="button" variant="outline" size="lg" onClick={() => void cancel()}>
                <X aria-hidden />
                {dict.ask.cancel}
              </Button>
            ) : (
              <Button
                type="submit"
                variant="primary"
                size="lg"
                disabled={!question.trim() || !sourceId}
              >
                <Send aria-hidden />
                {dict.ask.send}
              </Button>
            )}
          </div>
        </form>
      </section>

      {/* The trace. Hidden below 1280px, where there is no room for two
          columns; the steps are still in the run's history. */}
      <aside className="hidden w-[340px] shrink-0 border-l border-border bg-surface xl:block">
        <Trace
          rows={traceRows}
          footer={
            state.status !== 'idle' ? (
              <TraceFooter
                tokensIn={state.tokensIn}
                tokensOut={state.tokensOut}
                costUsd={state.cost}
                latencyMs={state.latencyMs}
              />
            ) : undefined
          }
        />
      </aside>
    </div>
  )
}
