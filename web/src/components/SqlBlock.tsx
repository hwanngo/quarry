import { Check, Copy, Pencil } from 'lucide-react'
import { useState } from 'react'
import { Button } from './ui/button'
import { useI18n } from '@/i18n'

/**
 * The SQL that produced an answer.
 *
 * Open by default and styled as content, not as debug output. This is the
 * provenance of the number above it: an analyst who cannot see the query has
 * to take the answer on faith, and nobody should take a number on faith.
 *
 * Copyable, because the next thing a real analyst does is paste it into their
 * own client and check it. Correctable, because a correction is the most
 * valuable feedback this system can collect.
 */
export function SqlBlock({
  sql,
  onCorrect,
}: {
  sql: string
  onCorrect?: (() => void) | undefined
}) {
  const { dict } = useI18n()
  const [copied, setCopied] = useState(false)

  async function copy() {
    try {
      await navigator.clipboard.writeText(sql)
      setCopied(true)
      window.setTimeout(() => setCopied(false), 1500)
    } catch {
      // A browser without clipboard permission still shows the SQL, which is
      // the part that matters; the user can select it by hand.
    }
  }

  return (
    <div className="rounded-md border border-border bg-background">
      <div className="flex items-center justify-between gap-2 border-b border-border px-3 py-1.5">
        <span className="text-[12px] font-medium uppercase tracking-wide text-muted-foreground">
          {dict.ask.sql}
        </span>
        <div className="flex items-center gap-1">
          {onCorrect ? (
            <Button variant="ghost" size="sm" onClick={onCorrect}>
              <Pencil aria-hidden />
              {dict.ask.correctSql}
            </Button>
          ) : null}
          <Button
            variant="ghost"
            size="sm"
            onClick={copy}
            aria-label={dict.ask.copySql}
          >
            {copied ? <Check aria-hidden /> : <Copy aria-hidden />}
            {copied ? dict.ask.copied : dict.ask.copySql}
          </Button>
        </div>
      </div>
      <pre className="thin-scroll overflow-x-auto px-3 py-2">
        <code className="font-mono text-[13px] leading-relaxed text-foreground">{sql}</code>
      </pre>
    </div>
  )
}
