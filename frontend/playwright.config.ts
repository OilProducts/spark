import { ownerSession } from './e2e/fixtures/owner'
import { mkdtempSync, rmSync } from "node:fs"
import { createServer } from "node:net"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { defineConfig } from "@playwright/test"

// ponytail: the port is released before the server binds it, so a stranger can
// take it in between; the server then fails to bind and the run fails loudly.
const freePort = () =>
  new Promise<number>((resolve, reject) => {
    const server = createServer()
    server.once("error", reject)
    server.listen(0, "127.0.0.1", () => {
      const address = server.address()
      server.close(() => (address && typeof address === "object" ? resolve(address.port) : reject(new Error("no port"))))
    })
  })

// Workers load this config again and inherit the port through the environment.
process.env.SPARK_UI_SMOKE_PORT ||= String(await freePort())
const smokePort = Number.parseInt(process.env.SPARK_UI_SMOKE_PORT, 10)
if (!Number.isInteger(smokePort) || smokePort <= 0 || smokePort > 65535) {
  throw new Error(`Invalid SPARK_UI_SMOKE_PORT: ${process.env.SPARK_UI_SMOKE_PORT}`)
}

const baseURL = `http://127.0.0.1:${smokePort}`
const evidence = process.env.SPARK_PR_EVIDENCE === "1"
const viewport = { width: 1440, height: 900 }
// Playwright empties outputDir before running. Give each capture a fresh private
// directory and pass it to workers. Never point Playwright at the work area itself.
const main = process.env.TEST_WORKER_INDEX === undefined
if (main && evidence) {
  process.env.SPARK_PR_CAPTURE = mkdtempSync(join(process.env.SPARK_PROJECT_WORK_DIR || tmpdir(), "pr-evidence-"))
}
// Playwright recreates the results directory. Keep its parent private.
const outputDir = evidence ? join(process.env.SPARK_PR_CAPTURE!, "results") : `test-results/${smokePort}`
if (main && evidence) console.log(`Private PR evidence: ${outputDir}`)

// The server script is killed outright, so the run's main process cleans up; a
// failed run keeps its traces.
if (main) {
  process.on("exit", code => {
    rmSync(`.tmp-ui-smoke-${smokePort}`, { recursive: true, force: true })
    if (code === 0 && !evidence) {
      rmSync(outputDir, { recursive: true, force: true })
    }
  })
}

export default defineConfig({
  testDir: "./e2e",
  // Playwright empties this at the start of a run; concurrent runs each keep their own.
  outputDir,
  // Generous for runs that share the machine.
  timeout: 120_000,
  expect: { timeout: 30_000 },
  fullyParallel: false,
  // Every test shares one Spark home, and some change workspace-wide settings
  // (such as the default model provider) that other tests' chats inherit.
  workers: 1,
  retries: 0,
  reporter: [["list"]],
  use: {
    baseURL,
    storageState: process.env.TEST_WORKER_INDEX === undefined ? undefined
      : await ownerSession(baseURL, `.tmp-ui-smoke-${smokePort}/spark-home`),
    headless: true,
    viewport,
    video: evidence ? { mode: "on", size: viewport } : "off",
    screenshot: evidence ? "on" : "off",
    trace: "retain-on-failure",
  },
  webServer: {
    command: `node ./scripts/run-rust-smoke-server.mjs --port ${smokePort}`,
    url: baseURL,
    reuseExistingServer: false,
    timeout: 180_000,
  },
})
