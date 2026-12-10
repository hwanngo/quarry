import { describe, expect, it } from 'vitest'
import { SseParser, toAgentEvent } from './sse'

describe('the SSE parser', () => {
  it('reads one complete event', () => {
    const p = new SseParser()
    expect(p.push('event: routed\ndata: {"model":"fast"}\n\n')).toEqual([
      { name: 'routed', data: '{"model":"fast"}' },
    ])
  })

  it('reads several events out of one chunk', () => {
    const p = new SseParser()
    const events = p.push(
      'event: started\ndata: {"a":1}\n\nevent: delta\ndata: {"text":"hi"}\n\n',
    )
    expect(events.map((e) => e.name)).toEqual(['started', 'delta'])
  })

  it('holds an event that arrives in pieces until it is complete', () => {
    // A network read lands wherever it lands; a parser that assumes whole
    // events drops the ones that straddle a chunk boundary.
    const p = new SseParser()
    expect(p.push('event: rou')).toEqual([])
    expect(p.push('ted\ndata: {"model":')).toEqual([])
    expect(p.push('"fast"}\n')).toEqual([])
    expect(p.push('\n')).toEqual([{ name: 'routed', data: '{"model":"fast"}' }])
  })

  it('accepts CRLF as well as LF', () => {
    const p = new SseParser()
    expect(p.push('event: ping\r\ndata: {}\r\n\r\n')).toEqual([
      { name: 'ping', data: '{}' },
    ])
  })

  it('ignores the keep-alive comment the server sends on an idle stream', () => {
    // Without this the 15-second keep-alive would be parsed as an event with
    // no data and shown as a blank step.
    const p = new SseParser()
    expect(p.push(': keep-alive\n\n')).toEqual([])
    expect(p.push('event: delta\ndata: {"text":"x"}\n\n')).toHaveLength(1)
  })

  it('joins multiple data lines with newlines, as the spec says', () => {
    const p = new SseParser()
    expect(p.push('event: delta\ndata: line one\ndata: line two\n\n')).toEqual([
      { name: 'delta', data: 'line one\nline two' },
    ])
  })

  it('strips exactly one space after the colon', () => {
    // "data:  x" carries a leading space that is part of the value.
    const p = new SseParser()
    expect(p.push('data:  x\n\n')).toEqual([{ name: 'message', data: ' x' }])
  })

  it('does not emit an event with no data field', () => {
    const p = new SseParser()
    expect(p.push('event: nothing\n\n')).toEqual([])
  })
})

describe('turning a raw event into an agent event', () => {
  it('takes the type from the SSE event name', () => {
    // The name survives a body shape this frontend does not know yet.
    const event = toAgentEvent({ name: 'routed', data: '{"model":"smart","reason":"escalated"}' })
    expect(event).toEqual({ type: 'routed', model: 'smart', reason: 'escalated' })
  })

  it('keeps the type in the body when the name is the default', () => {
    expect(toAgentEvent({ name: 'message', data: '{"type":"delta","text":"x"}' })).toEqual({
      type: 'delta',
      text: 'x',
    })
  })

  it('returns null for malformed JSON instead of throwing', () => {
    // One bad event must not end a run that is otherwise fine.
    expect(toAgentEvent({ name: 'delta', data: '{not json' })).toBeNull()
  })

  it('returns null for an event with no type at all', () => {
    expect(toAgentEvent({ name: 'message', data: '{"text":"x"}' })).toBeNull()
  })
})

describe('a Vietnamese answer split mid-character', () => {
  it('survives the chunk boundary', () => {
    // This is the real reason the decoder is created once with stream: true
    // and the parser holds a buffer. "đồng" encodes to multi-byte sequences;
    // a boundary inside one produces U+FFFD if each chunk is decoded alone.
    const payload = 'event: delta\ndata: {"text":"Doanh thu là 3,7 tỷ đồng."}\n\n'
    const bytes = new TextEncoder().encode(payload)
    const decoder = new TextDecoder()
    const parser = new SseParser()

    const events = []
    // One byte at a time: the worst case, and the one that catches it.
    for (const byte of bytes) {
      events.push(...parser.push(decoder.decode(new Uint8Array([byte]), { stream: true })))
    }

    expect(events).toHaveLength(1)
    const event = toAgentEvent(events[0]!)
    expect(event).toEqual({ type: 'delta', text: 'Doanh thu là 3,7 tỷ đồng.' })
  })
})
