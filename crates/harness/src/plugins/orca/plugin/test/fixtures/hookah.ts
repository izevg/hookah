// Shared deterministic test fixtures for worker, WSL, and remote SSH test suites.
import { mockHost, mountWorker } from 'orca/testing'
import type { Exec, ExecResult } from '../../src/hookah'
import { buildRemoteCommand, defaultControlPath, processPlatform } from '../../src/remote/ssh'
import * as main from '../../src/worker'

export type TestContext = {
  workspaceId: string
  branch: string
  displayName: string
  terminals: { id: string; title?: string }[]
}

export type SlopFileStub = {
  path: string
  score: number
  sloc: number
  max_cc: number
  findings: number
  is_test: boolean
}

export type WorktreeStub = {
  path: string
  reportedRoot?: string
  standing?: 'pass' | 'fail'
  problems?: number
  lines?: string[]
  changedIndex?: number
  overallIndex?: number
  setupDetect?: string
  detectOut?: string
  extra?: [string, ExecResult][]
}

export const tick = () => new Promise((resolve) => setTimeout(resolve, 20))

export const okResult = (stdout: string): ExecResult => ({ code: 0, stdout, stderr: '', failed: null })

export const workspaceCtx = (workspaceId: string, branch = 'main', displayName = branch): TestContext => ({
  workspaceId, branch, displayName, terminals: []
})

const TEST_CONTROL_PATH = processPlatform() === 'win32' ? null : defaultControlPath()
const SSH_MUX_ARGS =
  TEST_CONTROL_PATH === null
    ? []
    : ['-o', 'ControlMaster=auto', '-o', `ControlPath=${TEST_CONTROL_PATH}`, '-o', 'ControlPersist=60']

export function sshKey(target: string, cwd: string, file: string, ...args: string[]): string {
  return ['ssh', '-o', 'BatchMode=yes', '-o', 'ConnectTimeout=10', ...SSH_MUX_ARGS, '-T', '--', target, buildRemoteCommand(cwd, file, args)].join(' ')
}

export function localHookahEntries(
  path: string,
  standing: 'pass' | 'fail' = 'pass',
  problems = 0,
  changedIndex = 4
): [string, ExecResult][] {
  return [
    ['hookah --version', okResult('hookah 0.7.2\n')],
    [`hookah status --json --root ${path}`, okResult(statusJson(path, standing, problems, []))],
    [`hookah slop --changed --json --root ${path}`, okResult(slopJson(path, changedIndex))],
    [`hookah slop --json --root ${path}`, okResult(slopJson(path, 10))],
    ['hookah setup --detect', okResult('')],
    [`hookah detect ${path}`, okResult(`project: ${path}\necosystem: node\ncache: hit\ntools: none detected\n`)]
  ]
}

export function statusJson(root: string, standing: 'pass' | 'fail', problems: number, lines: string[]): string {
  return JSON.stringify({
    v: 1,
    root,
    overall: standing,
    projects: [{ root, status: { phase: 'stop', standing, problems, detail: null, at_ms: 99, lines } }]
  })
}

export function slopJson(
  root: string,
  index: number,
  files: SlopFileStub[] = [{ path: 'src/app.ts', score: index, sloc: 30, max_cc: 4, findings: 0, is_test: false }]
): string {
  return JSON.stringify({ v: 1, root, index, partial: false, scoring_version: '1', dimensions: [], files, findings: [] })
}

export function keyedExec(
  table: Map<string, ExecResult | Promise<ExecResult>>,
  calls: string[],
  formatCall: (key: string, cwd: string) => string = (key) => key
): Exec {
  return async (file, args, options) => {
    const key = [file, ...args].join(' ')
    calls.push(formatCall(key, options.cwd))
    return table.get(key) ?? { code: 2, stdout: '', stderr: `unmatched: ${key}`, failed: null }
  }
}

export function hookahStubEntries(
  keyFor: (cwd: string, file: string, ...args: string[]) => string,
  {
    path, reportedRoot = path, standing = 'pass', problems = 0, lines = [], changedIndex = 0, overallIndex = 0,
    setupDetect = '', detectOut = `project: ${reportedRoot}\necosystem: rust\ncache: hit\ntools: none detected\n`, extra = []
  }: WorktreeStub
): [string, ExecResult][] {
  return [
    [keyFor(path, 'hookah', 'status', '--json', '--root', path), okResult(statusJson(reportedRoot, standing, problems, lines))],
    [keyFor(path, 'hookah', 'slop', '--changed', '--json', '--root', path), okResult(slopJson(reportedRoot, changedIndex))],
    [keyFor(path, 'hookah', 'slop', '--json', '--root', path), okResult(slopJson(reportedRoot, overallIndex))],
    [keyFor(path, 'hookah', 'setup', '--detect'), okResult(setupDetect)],
    [keyFor(path, 'hookah', 'detect', path), okResult(detectOut)],
    ...extra
  ]
}

export async function mountHookahWorker(options: {
  exec: Exec
  listing: { workspaces: unknown[]; truncated: boolean }
  readContext: TestContext | null | (() => TestContext | null)
  settings?: Record<string, string | number>
}) {
  main.runner.exec = options.exec
  const host = mockHost({
    settings: options.settings ?? {},
    results: {
      'workspace.list': options.listing,
      'workspace.readContext': options.readContext,
      'statusBar.update': { ok: true },
      'notifications.show': { delivered: true }
    }
  })
  let writeSetting!: (key: string, value: string | number) => Promise<void>
  const worker = await mountWorker({
    default(orca) {
      writeSetting = (key, value) => orca.settings.set(key, value)
      main.default(orca)
    }
  }, { host })
  await tick()
  return { worker, host, writeSetting }
}

export async function rejectionMessage(promise: Promise<unknown>): Promise<string | null> {
  try {
    await promise
    return null
  } catch (error) {
    return error instanceof Error ? error.message : String(error)
  }
}
