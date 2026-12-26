import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import './index.css'
import { OwnerSignIn } from './app/OwnerSignIn'
import App from './App.tsx'
import { applyTheme, cachedAppearance } from './lib/theme'

if (navigator.userAgent.includes('X11') && navigator.userAgent.includes('Linux')) {
  document.documentElement.classList.add('linux-desktop')
}

// Shows the last appearance at once; a new browser's System isn't a choice it made, so it isn't recorded.
applyTheme(cachedAppearance(), false)

const root = createRoot(document.getElementById('root')!)
window.addEventListener('spark:sign-in', () => root.render(<OwnerSignIn />), { once: true })
root.render(
  <StrictMode>
    <App />
  </StrictMode>,
)
