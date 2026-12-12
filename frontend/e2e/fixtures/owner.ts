import { readFileSync } from 'node:fs'
import path from 'node:path'

// Exchange the owner bearer outside Playwright so it never enters a trace or storage snapshot.
export async function ownerSession(origin: string, home: string) {
  const token = readFileSync(path.join(home, 'runtime/owner.token'), 'utf8')
  const response = await fetch(`${origin}/auth/session`, {
    method: 'POST', redirect: 'error', headers: { Authorization: `Bearer ${token}` },
  })
  const value = response.headers.get('set-cookie')?.match(/^spark_owner_session=([^;]+)/)?.[1]
  if (response.status !== 204 || !value) throw new Error(`Spark sign-in failed (${response.status})`)
  return {
    cookies: [{ name: 'spark_owner_session', value, domain: new URL(origin).hostname, path: '/', expires: -1, httpOnly: true, secure: false, sameSite: 'Strict' as const }],
    origins: [],
  }
}
