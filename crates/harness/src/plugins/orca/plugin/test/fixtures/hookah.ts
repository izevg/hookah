// Shared deterministic test fixtures for worker, WSL, and remote SSH test suites.
import { mockHost, mountWorker } from 'orca/testing'
import type { Exec, ExecResult } from '../../src/hookah'
import type { SlopEvidence, SlopSummary } from '../../src/protocol'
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
  language: string
  status: string
  sloc: number
  max_cc: number
  decision_load: number
  structural_excess: number
  duplicated_lines: number
  review_sites: number
  findings: number
  is_test: boolean
}

export type WorktreeStub = {
  path: string
  reportedRoot?: string
  standing?: 'pass' | 'fail'
  problems?: number
  lines?: string[]
  changedDebt?: number
  overallDebt?: number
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
  changedDebt = 4
): [string, ExecResult][] {
  return [
    ['hookah --version', okResult('hookah 0.7.2\n')],
    [`hookah status --json --root ${path}`, okResult(statusJson(path, standing, problems, []))],
    [`hookah slop --changed --json --root ${path}`, okResult(slopJson(path, changedDebt, { changedOnly: true }))],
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

export function slopFile(path: string, structuralExcess: number, extra: Partial<SlopFileStub> = {}): SlopFileStub {
  return {
    path, language: 'rust', status: 'complete', sloc: 30, max_cc: 4, decision_load: 4, findings: 0,
    is_test: false, structural_excess: structuralExcess, duplicated_lines: 0, review_sites: 0, ...extra
  }
}

export function slopDocument(root: string, debt: number, {
  files = [slopFile('src/app.rs', debt)], changedOnly = false, partial = false, findings = [],
  findingsCount = findings.length, reasons = partial ? ['Clone search budget exhausted'] : []
}: {
  files?: SlopFileStub[]
  changedOnly?: boolean
  partial?: boolean
  findings?: string[]
  findingsCount?: number
  reasons?: string[]
} = {}) {
  const structuralExcess = files.reduce((sum, row) => sum + row.structural_excess, 0)
  const overLimit = files.filter((row) => row.structural_excess > 0).length
  const duplicatedLines = files.reduce((sum, row) => sum + row.duplicated_lines, 0)
  const reviewSites = files.reduce((sum, row) => sum + row.review_sites, 0)
  const sloc = files.reduce((sum, row) => sum + row.sloc, 0)
  const complete = files.length === 0 ? 'empty' : 'complete'
  return {
    v: 2, schema_version: '2.0.0-evidence', analyzer_version: '0.9.0', rule_version: '2.0.0',
    root, scope: changedOnly ? 'changed' : 'project', changed_only: changedOnly, partial, reasons, files, findings,
    summary: {
      structural_excess: structuralExcess, over_limit_entities: overLimit, duplicated_lines: duplicatedLines,
      review_sites: reviewSites, findings_count: findingsCount, partial
    },
    families: [
      {
        family: 'structural', status: complete, reasons: [],
        extensive: {
          cc_excess: structuralExcess, nesting_excess: 0, arity_excess: 0, function_sloc_excess: 0,
          file_sloc_excess: 0, over_limit_entities: overLimit, decision_load: files.length * 4
        },
        context: {
          functions: files.length, files: files.length, sloc, cc_p50: null, cc_p90: null, cc_max: null,
          over_limit_fraction: null, excess_per_ksloc: null
        },
        summary: `${structuralExcess} excess across ${overLimit} entities`
      },
      {
        family: 'duplication', status: partial ? 'incomplete' : complete, reasons,
        extensive: {
          duplicated_lines: duplicatedLines, duplicated_tokens: duplicatedLines * 4, exact_lines: duplicatedLines,
          parameterized_lines: 0, clone_groups: Number(duplicatedLines > 0)
        },
        context: {
          eligible_lines: sloc, eligible_tokens: sloc * 4, duplicated_fraction: sloc === 0 ? null : duplicatedLines / sloc,
          clone_search_truncated: partial
        },
        summary: `${duplicatedLines} duplicated lines`
      },
      {
        family: 'review', status: complete, reasons: [],
        extensive: { review_sites: reviewSites, handlers: reviewSites, placeholders: 0, suppressions: 0, comment_spans: 0 },
        context: { sloc, sites_per_ksloc: sloc === 0 ? null : reviewSites * 1000 / sloc, advisory_comments: 0 },
        summary: `${reviewSites} review sites`
      }
    ]
  }
}

export function slopJson(...args: Parameters<typeof slopDocument>): string {
  return JSON.stringify(slopDocument(...args))
}

export function nativeEvidence(report: SlopSummary | null | undefined): SlopEvidence {
  if (report?.legacy !== false) throw new Error('Expected native slop evidence')
  return report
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
    path, reportedRoot = path, standing = 'pass', problems = 0, lines = [], changedDebt = 0, overallDebt = 0,
    setupDetect = '', detectOut = `project: ${reportedRoot}\necosystem: rust\ncache: hit\ntools: none detected\n`, extra = []
  }: WorktreeStub
): [string, ExecResult][] {
  return [
    [keyFor(path, 'hookah', 'status', '--json', '--root', path), okResult(statusJson(reportedRoot, standing, problems, lines))],
    [keyFor(path, 'hookah', 'slop', '--changed', '--json', '--root', path), okResult(slopJson(reportedRoot, changedDebt, { changedOnly: true }))],
    [keyFor(path, 'hookah', 'slop', '--json', '--root', path), okResult(slopJson(reportedRoot, overallDebt))],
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
