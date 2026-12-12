import { useState, type FormEvent } from 'react'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'

export function OwnerSignIn() {
  const [error, setError] = useState('')
  const [pending, setPending] = useState(false)
  const local = location.protocol === 'http:' && /^(localhost|127\.\d+\.\d+\.\d+|\[::1\])$/.test(location.hostname)

  async function signIn(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    const token = String(new FormData(event.currentTarget).get('token')).trim()
    setPending(true)
    setError('')
    try {
      const response = await fetch('/auth/session', {
        method: 'POST',
        redirect: 'error',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ token }),
      })
      if (response.status === 204) return location.reload()
      setError('Sign-in failed. Check the token for this running server.')
    } catch {
      setError('Could not reach Spark. Check that the server is running.')
    }
    setPending(false)
  }

  return (
    <main className="grid min-h-dvh place-items-center bg-ground p-6 text-foreground">
      <section className="w-full max-w-sm space-y-4 rounded-xl border bg-background p-6 shadow-sm">
        <h1 className="text-xl font-semibold">Sign in to Spark</h1>
        <p className="text-sm text-muted-foreground">Open the one-time local UI link printed by Spark on the computer running the server.</p>
        {local && <form onSubmit={signIn} className="space-y-3">
          <label className="block space-y-2 text-sm">
            <span>Or paste the owner token from <code>runtime/owner.token</code> in your Spark home.</span>
            <Input name="token" type="password" autoComplete="off" required />
          </label>
          {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
          <Button disabled={pending} className="w-full">{pending ? 'Signing in…' : 'Sign in'}</Button>
        </form>}
      </section>
    </main>
  )
}
