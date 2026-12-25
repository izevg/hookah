// Shared deterministic test fixtures for WSL and remote SSH worker/router test suites.
import type { Exec, ExecResult } from '../../src/hookah'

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

export async function rejectionMessage(promise: Promise<unknown>): Promise<string | null> {
  try {
    await promise
    return null
  } catch (error) {
    return error instanceof Error ? error.message : String(error)
  }
}
