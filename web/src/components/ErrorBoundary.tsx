import { Component, type ErrorInfo, type ReactNode } from 'react'
import { AlertTriangle, RotateCcw } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { useI18n } from '@/i18n'

/**
 * Keeps one broken screen from blanking the application.
 *
 * React unmounts the whole tree when a render throws and nothing catches it.
 * The Usage screen did exactly that — it read a field the API does not send —
 * and because the only thing above it was the router, the navigation went
 * with it: a white page, and no way back short of editing the URL. A crash
 * should cost the screen, not the session.
 *
 * It must be a class: `getDerivedStateFromError` has no hook equivalent.
 */

interface Props {
  children: ReactNode
  /** Changing this clears the error — the route, so navigating away works. */
  resetKey?: string
  /**
   * True for the boundary inside the shell, where the menu is still on
   * screen. The outer one must not tell someone to use a menu that went down
   * with the thing that crashed.
   */
  keepsNavigation?: boolean
}

interface State {
  error: Error | null
}

export class ErrorBoundary extends Component<Props, State> {
  override state: State = { error: null }

  static getDerivedStateFromError(error: Error): State {
    return { error }
  }

  override componentDidCatch(error: Error, info: ErrorInfo) {
    // Kept in the console rather than sent anywhere: Quarry runs on someone
    // else's hardware, often with no outbound route, and a crash reporter
    // that phones home is not a thing to add quietly.
    console.error('a screen failed to render', error, info.componentStack)
  }

  override componentDidUpdate(previous: Props) {
    if (this.state.error && previous.resetKey !== this.props.resetKey) {
      this.setState({ error: null })
    }
  }

  private readonly reset = () => this.setState({ error: null })

  override render() {
    if (this.state.error) {
      return (
        <Crashed
          error={this.state.error}
          onRetry={this.reset}
          keepsNavigation={this.props.keepsNavigation ?? false}
        />
      )
    }
    return this.props.children
  }
}

/** Separate, because the boundary is a class and this needs the dictionary. */
function Crashed({
  error,
  onRetry,
  keepsNavigation,
}: {
  error: Error
  onRetry: () => void
  keepsNavigation: boolean
}) {
  const { dict } = useI18n()
  return (
    // `min-h-[60vh]`: the outer boundary has no flex parent to fill, and a
    // crash card pinned to the top of a blank page reads as a second fault.
    <div className="flex min-h-[60vh] flex-1 items-center justify-center p-6">
      <div className="max-w-[460px] space-y-3 text-center">
        <AlertTriangle className="mx-auto size-6 text-warning" aria-hidden />
        <h2 className="text-[16px] font-semibold text-foreground">{dict.crash.title}</h2>
        <p className="text-[13px] text-muted-foreground">
          {keepsNavigation ? dict.crash.bodyWithNav : dict.crash.body}
        </p>

        {/* The message itself, not hidden: whoever runs Quarry is usually
            also the person who can fix it, and "something went wrong" wastes
            their time. */}
        <details className="text-left">
          <summary className="cursor-pointer text-[12px] text-muted-foreground">
            {dict.crash.detail}
          </summary>
          <pre className="thin-scroll mt-2 max-h-40 overflow-auto rounded-md border border-border bg-surface-raised p-2 text-[12px] whitespace-pre-wrap text-foreground">
            {error.message}
          </pre>
        </details>

        <div className="flex justify-center gap-2 pt-1">
          <Button onClick={onRetry}>
            <RotateCcw aria-hidden />
            {dict.common.retry}
          </Button>
          <Button variant="outline" onClick={() => window.location.reload()}>
            {dict.crash.reload}
          </Button>
        </div>
      </div>
    </div>
  )
}
