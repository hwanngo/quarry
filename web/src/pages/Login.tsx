import { useState } from 'react'
import { LOCALES, LOCALE_NAMES, useI18n } from '@/i18n'
import { ApiError } from '@/lib/api'
import { useAuth } from '@/hooks/useAuth'
import { Button } from '@/components/ui/button'
import { Card, CardBody, Field, Input } from '@/components/ui/primitives'

/**
 * Sign in.
 *
 * No marketing, no illustration: a 400px card on an empty background. The
 * only two things a person does here are type and press return.
 *
 * The failure message is the same for a wrong password and an unknown
 * address, because saying which was wrong tells an attacker whether the
 * address exists. The backend already answers identically; the copy has to
 * match or the distinction leaks here instead.
 */
export function Login() {
  const { dict, locale, setLocale, te } = useI18n()
  const { signIn, register } = useAuth()
  const [mode, setMode] = useState<'in' | 'up'>('in')
  const [email, setEmail] = useState('')
  const [password, setPassword] = useState('')
  const [name, setName] = useState('')
  const [workspace, setWorkspace] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)

  async function submit(event: React.FormEvent) {
    event.preventDefault()
    setError(null)

    if (mode === 'up' && password.length < 12) {
      setError(dict.auth.passwordTooShort)
      return
    }

    setBusy(true)
    try {
      if (mode === 'in') await signIn(email, password)
      else
        await register({
          email,
          password,
          ...(name ? { display_name: name } : {}),
          ...(workspace ? { workspace_name: workspace } : {}),
          locale,
        })
    } catch (caught) {
      if (caught instanceof ApiError) {
        setError(caught.isAuthFailure ? dict.auth.badCredentials : te(caught.body))
      } else {
        setError(dict.error.PROVIDER_UNAVAILABLE)
      }
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="flex min-h-screen items-center justify-center bg-background px-4">
      <div className="w-full max-w-[400px] space-y-4">
        <div className="space-y-1 text-center">
          <h1 className="font-mono text-[22px] font-semibold text-foreground">
            {dict.app.name}
          </h1>
          <p className="text-[13px] text-muted-foreground">{dict.app.tagline}</p>
        </div>

        {/* The switch in the shell header is behind the sign-in this screen
            is asking for, so without one here a Vietnamese speaker on an
            English browser has no way to read the form they must fill in. */}
        <div className="flex justify-center">
          <label className="sr-only" htmlFor="login-locale">
            {dict.nav.language}
          </label>
          <select
            id="login-locale"
            value={locale}
            onChange={(event) => setLocale(event.target.value as typeof locale)}
            className="h-9 cursor-pointer rounded-md border border-border bg-surface px-2 text-[13px] text-foreground"
          >
            {LOCALES.map((l) => (
              <option key={l} value={l}>
                {LOCALE_NAMES[l]}
              </option>
            ))}
          </select>
        </div>

        <Card>
          <CardBody>
            <form onSubmit={submit} className="space-y-4">
              <Field label={dict.auth.email} htmlFor="email">
                <Input
                  id="email"
                  type="email"
                  autoComplete="email"
                  required
                  autoFocus
                  value={email}
                  onChange={(e) => setEmail(e.target.value)}
                />
              </Field>

              <Field
                label={dict.auth.password}
                htmlFor="password"
                hint={mode === 'up' ? dict.auth.passwordTooShort : undefined}
              >
                <Input
                  id="password"
                  type="password"
                  autoComplete={mode === 'in' ? 'current-password' : 'new-password'}
                  required
                  value={password}
                  onChange={(e) => setPassword(e.target.value)}
                />
              </Field>

              {mode === 'up' ? (
                <>
                  <Field
                    label={`${dict.auth.displayName} (${dict.common.optional})`}
                    htmlFor="name"
                  >
                    <Input
                      id="name"
                      autoComplete="name"
                      value={name}
                      onChange={(e) => setName(e.target.value)}
                    />
                  </Field>
                  <Field
                    label={`${dict.auth.workspace} (${dict.common.optional})`}
                    htmlFor="workspace"
                  >
                    <Input
                      id="workspace"
                      value={workspace}
                      onChange={(e) => setWorkspace(e.target.value)}
                    />
                  </Field>
                </>
              ) : null}

              {/* By the submit button, which is where the person is looking
                  when they find out it failed. */}
              {error ? (
                <p role="alert" className="text-[13px] text-destructive">
                  {error}
                </p>
              ) : null}

              <Button type="submit" variant="primary" size="lg" className="w-full" disabled={busy}>
                {busy
                  ? dict.auth.signingIn
                  : mode === 'in'
                    ? dict.auth.signIn
                    : dict.auth.signUp}
              </Button>
            </form>
          </CardBody>
        </Card>

        <p className="text-center text-[13px] text-muted-foreground">
          {mode === 'in' ? dict.auth.noAccount : dict.auth.haveAccount}{' '}
          <button
            type="button"
            className="cursor-pointer text-primary underline-offset-2 hover:underline"
            onClick={() => {
              setMode(mode === 'in' ? 'up' : 'in')
              setError(null)
            }}
          >
            {mode === 'in' ? dict.auth.signUp : dict.auth.signIn}
          </button>
        </p>
      </div>
    </div>
  )
}
