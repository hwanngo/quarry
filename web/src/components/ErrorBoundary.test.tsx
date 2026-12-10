import { render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter } from 'react-router-dom'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { useState } from 'react'
import { ErrorBoundary } from './ErrorBoundary'
import { Shell } from './Shell'
import { I18nProvider } from '@/hooks/useI18nProvider'
import { dictionaries } from '@/i18n'

const en = dictionaries['en-US']

/** React prints the caught error itself; the test does not need it twice. */
beforeEach(() => vi.spyOn(console, 'error').mockImplementation(() => {}))
afterEach(() => vi.restoreAllMocks())

function Boom({ when = true }: { when?: boolean }) {
  if (when) throw new Error('data.days is not iterable')
  return <p>the screen</p>
}

describe('the error boundary', () => {
  it('shows the screen when nothing throws', () => {
    render(
      <I18nProvider>
        <ErrorBoundary>
          <Boom when={false} />
        </ErrorBoundary>
      </I18nProvider>,
    )
    expect(screen.getByText('the screen')).toBeInTheDocument()
  })

  it('catches a render that throws instead of unmounting the tree', () => {
    render(
      <I18nProvider>
        <ErrorBoundary>
          <Boom />
        </ErrorBoundary>
      </I18nProvider>,
    )
    expect(screen.getByText(en.crash.title)).toBeInTheDocument()
  })

  it('does not promise a menu when there is no menu left', () => {
    // The outer boundary catches the shell itself failing, and the shell is
    // what holds the menu.
    render(
      <I18nProvider>
        <ErrorBoundary>
          <Boom />
        </ErrorBoundary>
      </I18nProvider>,
    )
    expect(screen.getByText(en.crash.body)).toBeInTheDocument()
    expect(screen.queryByText(en.crash.bodyWithNav)).not.toBeInTheDocument()
  })

  it('shows the message, because whoever runs this can usually fix it', async () => {
    render(
      <I18nProvider>
        <ErrorBoundary>
          <Boom />
        </ErrorBoundary>
      </I18nProvider>,
    )
    await userEvent.click(screen.getByText(en.crash.detail))
    expect(screen.getByText('data.days is not iterable')).toBeInTheDocument()
  })

  it('clears when the route changes, so walking away works', async () => {
    function Harness() {
      const [path, setPath] = useState('/usage')
      return (
        <>
          <button onClick={() => setPath('/ask')}>navigate</button>
          <ErrorBoundary resetKey={path}>
            <Boom when={path === '/usage'} />
          </ErrorBoundary>
        </>
      )
    }
    render(
      <I18nProvider>
        <Harness />
      </I18nProvider>,
    )
    expect(screen.getByText(en.crash.title)).toBeInTheDocument()
    await userEvent.click(screen.getByText('navigate'))
    expect(screen.getByText('the screen')).toBeInTheDocument()
  })

  it('leaves the navigation usable, which is the whole point', () => {
    render(
      <I18nProvider>
        <MemoryRouter initialEntries={['/usage']}>
          <Shell theme="dark" onToggleTheme={() => {}} onSignOut={() => {}} pendingApprovals={0}>
            <ErrorBoundary resetKey="/usage" keepsNavigation>
              <Boom />
            </ErrorBoundary>
          </Shell>
        </MemoryRouter>
      </I18nProvider>,
    )
    expect(screen.getByText(en.crash.title)).toBeInTheDocument()
    // Says the menu works, and the menu does work.
    expect(screen.getByText(en.crash.bodyWithNav)).toBeInTheDocument()
    // Every destination still reachable, and the sign-out still there.
    for (const label of [en.nav.ask, en.nav.sources, en.nav.runs, en.nav.approvals, en.nav.usage]) {
      expect(screen.getByRole('link', { name: label })).toBeInTheDocument()
    }
    expect(screen.getByLabelText(en.nav.signOut)).toBeInTheDocument()
  })
})
