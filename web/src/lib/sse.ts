import type { AgentEvent } from './types'
import { storedToken } from './api'

/**
 * Reading the agent's event stream.
 *
 * Not `EventSource`: that cannot send an Authorization header and cannot POST,
 * and the question has to be posted. So this is `fetch` with a streaming body
 * and a hand-written SSE parse — which is twenty lines, and the alternative
 * is putting the token in a query string where it lands in every access log.
 */

/** One `event:`/`data:` block from the wire. */
export interface RawEvent {
  name: string
  data: string
}

/**
 * Split an SSE byte stream into events.
 *
 * Stateful across chunks: a network read can land mid-event, mid-line and
 * mid-UTF-8-character, and a parser that assumes otherwise drops a Vietnamese
 * answer's diacritics at a chunk boundary.
 */
export class SseParser {
  private buffer = ''

  /** Feed a decoded chunk; get whatever complete events it finished. */
  push(chunk: string): RawEvent[] {
    this.buffer += chunk
    const events: RawEvent[] = []

    // Events are separated by a blank line. \r\n is legal, so both.
    let separator = this.findSeparator()
    while (separator !== null) {
      const block = this.buffer.slice(0, separator.index)
      this.buffer = this.buffer.slice(separator.index + separator.length)
      const parsed = parseBlock(block)
      if (parsed) events.push(parsed)
      separator = this.findSeparator()
    }
    return events
  }

  private findSeparator(): { index: number; length: number } | null {
    const lf = this.buffer.indexOf('\n\n')
    const crlf = this.buffer.indexOf('\r\n\r\n')
    if (crlf !== -1 && (lf === -1 || crlf < lf)) return { index: crlf, length: 4 }
    if (lf !== -1) return { index: lf, length: 2 }
    return null
  }
}

function parseBlock(block: string): RawEvent | null {
  let name = 'message'
  const data: string[] = []
  for (const rawLine of block.split(/\r?\n/)) {
    // A comment line: the keep-alive the server sends every 15s so a proxy
    // does not close an idle stream mid-answer.
    if (rawLine.startsWith(':') || rawLine.length === 0) continue
    const colon = rawLine.indexOf(':')
    const field = colon === -1 ? rawLine : rawLine.slice(0, colon)
    // One optional space after the colon is part of the protocol, not data.
    let value = colon === -1 ? '' : rawLine.slice(colon + 1)
    if (value.startsWith(' ')) value = value.slice(1)

    if (field === 'event') name = value
    else if (field === 'data') data.push(value)
  }
  if (data.length === 0) return null
  // Multiple data lines join with newlines, per the spec.
  return { name, data: data.join('\n') }
}

export interface AskRequest {
  question: string
  source_id: string
  conversation_id?: string
  locale: string
}

export interface AskHandlers {
  onEvent: (event: AgentEvent) => void
  /** The transport broke — not an agent error, which arrives as an event. */
  onTransportError: (error: unknown) => void
  onDone: () => void
}

/**
 * Post a question and deliver the agent's events as they arrive.
 *
 * Returns a function that aborts the stream. Aborting stops the reading; the
 * caller also tells the server to cancel the run, because a closed stream
 * does not stop a model that is already generating.
 */
export function ask(request: AskRequest, handlers: AskHandlers): () => void {
  const controller = new AbortController()

  void (async () => {
    try {
      const token = storedToken()
      const response = await fetch('/api/ask', {
        method: 'POST',
        headers: {
          'content-type': 'application/json',
          accept: 'text/event-stream',
          ...(token ? { authorization: `Bearer ${token}` } : {}),
        },
        body: JSON.stringify(request),
        signal: controller.signal,
      })

      if (!response.ok || !response.body) {
        // An error before the stream starts is a normal JSON body.
        const text = await response.text().catch(() => '')
        handlers.onTransportError(
          text ? (JSON.parse(text) as unknown) : { code: 'INTERNAL' },
        )
        return
      }

      const reader = response.body.getReader()
      // `stream: true` is what makes a multi-byte character split across two
      // chunks come back whole.
      const decoder = new TextDecoder()
      const parser = new SseParser()

      for (;;) {
        const { done, value } = await reader.read()
        if (done) break
        for (const raw of parser.push(decoder.decode(value, { stream: true }))) {
          const event = toAgentEvent(raw)
          if (event) handlers.onEvent(event)
        }
      }
      handlers.onDone()
    } catch (error) {
      // An abort is the caller's own doing, not a failure to report.
      if (controller.signal.aborted) handlers.onDone()
      else handlers.onTransportError(error)
    }
  })()

  return () => controller.abort()
}

/**
 * A raw event as a typed one.
 *
 * The SSE event name and the JSON `type` tag are the same string, asserted by
 * a test on the Rust side. The name is preferred because it survives a body
 * this frontend does not recognise yet.
 */
export function toAgentEvent(raw: RawEvent): AgentEvent | null {
  try {
    const parsed = JSON.parse(raw.data) as Record<string, unknown>
    if (raw.name && raw.name !== 'message') parsed.type = raw.name
    if (typeof parsed.type !== 'string') return null
    return parsed as unknown as AgentEvent
  } catch {
    // A malformed event must not take down a run that is otherwise fine.
    return null
  }
}
