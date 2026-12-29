// Shared deterministic test fixtures for worker, WSL, and remote SSH test suites.
import { mockHost, mountWorker } from 'orca/testing'
import type { OrcaWorkerApi } from 'orca/worker'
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
  language: string | null
  status: string
  sloc: number
  max_cc: number | null
  decision_load: number
  structural_excess: number
  duplicated_lines: number
  review_sites: number
  findings: number
  is_test: boolean
}

export type BucketStub = {
  role: 'production' | 'test'
  language: string
  status: 'complete' | 'disabled' | 'incomplete_peer' | 'truncated'
  clone_search_truncated: boolean
  truncation_reason: string | null
  peers: string[]
  unavailable_peers: number[]
  eligible_tokens: number
  eligible_lines: number
  exact_tokens: number
  exact_lines: number
  parameterized_tokens: number
  parameterized_lines: number
  union_tokens: number
  union_lines: number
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

function roleSummaryStub(rows: SlopFileStub[], findingsOverride?: number) {
  const measured = rows.filter((row) => row.status === 'complete')
  const findingsCount = findingsOverride ?? rows.reduce((sum, row) => sum + row.findings, 0)
  return {
    files: rows.length,
    measured_files: measured.length,
    structural_excess: rows.reduce((sum, row) => sum + row.structural_excess, 0),
    over_limit_entities: rows.filter((row) => row.structural_excess > 0).length,
    duplicated_lines: rows.reduce((sum, row) => sum + row.duplicated_lines, 0),
    review_sites: rows.reduce((sum, row) => sum + row.review_sites, 0),
    findings_count: findingsCount
  }
}

function emptyMetric(excess = 0, overLimit = 0, n = 0) {
  return { excess, over_limit: overLimit, n, p50: null, p90: null, max: null }
}

export function slopDocument(root: string, structuralExcess: number, {
  files = [slopFile('src/app.rs', structuralExcess)], changedOnly = false, partial = false, findings = [],
  findingsCount, totalFindings, findingsTruncated, scope, peerUniverse = 'project', selectedPaths = [],
  buckets = [], reasons = partial ? ['Clone search budget exhausted'] : []
}: {
  files?: SlopFileStub[]
  changedOnly?: boolean
  partial?: boolean
  findings?: string[]
  findingsCount?: number
  totalFindings?: number
  findingsTruncated?: boolean
  scope?: 'project' | 'changed' | 'path' | 'branch'
  peerUniverse?: 'project' | 'local' | 'branch'
  selectedPaths?: string[]
  buckets?: BucketStub[]
  reasons?: string[]
} = {}) {
  const prodRows = files.filter((row) => !row.is_test)
  const testRows = files.filter((row) => row.is_test)
  const production = roleSummaryStub(prodRows, findingsCount)
  const test = roleSummaryStub(testRows)
  const total = totalFindings ?? (production.findings_count + test.findings_count)
  const sloc = prodRows.reduce((sum, row) => sum + row.sloc, 0)
  const complete = prodRows.length === 0 ? 'empty' : 'complete'
  const mode = scope ?? (changedOnly ? 'changed' : 'project')
  return {
    v: 2, schema_version: '2.0.0-evidence', analyzer_version: '0.9.0', rule_version: '2.0.0',
    root, scope: mode, changed_only: changedOnly,
    selection: {
      mode, selected_paths: selectedPaths, peer_universe: peerUniverse,
      total_files: files.length, displayed_files: files.length
    },
    partial, reasons,
    summary: {
      structural_excess: production.structural_excess, over_limit_entities: production.over_limit_entities,
      duplicated_lines: production.duplicated_lines, review_sites: production.review_sites,
      findings_count: production.findings_count, total_findings: total,
      measured_production_files: production.measured_files, measured_test_files: test.measured_files,
      production, test, partial
    },
    buckets,
    families: [
      {
        family: 'structural', status: complete, reasons: [],
        extensive: {
          cc_excess: production.structural_excess, nesting_excess: 0, arity_excess: 0, function_sloc_excess: 0,
          file_sloc_excess: 0, over_limit_entities: production.over_limit_entities,
          decision_load: prodRows.length * 4, decision_events: prodRows.length * 2
        },
        context: {
          functions: prodRows.length, files: prodRows.length, sloc, cc_p50: null, cc_p90: null, cc_max: null,
          over_limit_fraction: null, excess_per_ksloc: null,
          metrics: {
            cc: emptyMetric(production.structural_excess, production.over_limit_entities, prodRows.length),
            nesting: emptyMetric(0, 0, prodRows.length),
            arity: emptyMetric(0, 0, prodRows.length),
            function_sloc: emptyMetric(0, 0, prodRows.length),
            file_sloc: emptyMetric(0, 0, prodRows.length)
          },
          decision_histogram: []
        },
        summary: `${production.structural_excess} excess across ${production.over_limit_entities} entities`
      },
      {
        family: 'duplication', status: partial ? 'incomplete' : complete, reasons,
        extensive: {
          duplicated_lines: production.duplicated_lines, duplicated_tokens: production.duplicated_lines * 4,
          exact_lines: production.duplicated_lines, exact_tokens: production.duplicated_lines * 4,
          parameterized_lines: 0, parameterized_tokens: 0, clone_groups: Number(production.duplicated_lines > 0)
        },
        context: {
          eligible_lines: sloc, eligible_tokens: sloc * 4,
          duplicated_fraction: sloc === 0 ? null : production.duplicated_lines / sloc,
          clone_search_truncated: partial
        },
        summary: `${production.duplicated_lines} duplicated lines`
      },
      {
        family: 'review', status: complete, reasons: [],
        extensive: {
          review_sites: production.review_sites, handlers: production.review_sites, placeholders: 0,
          suppressions: 0, comment_spans: 0, suppression_affected_lines: 0
        },
        context: {
          sloc, sites_per_ksloc: sloc === 0 ? null : production.review_sites * 1000 / sloc, advisory_comments: 0,
          sites: { handlers: [], placeholders: [], suppressions: [], comment_spans: [], comment_regions: [], omitted: 0 }
        },
        summary: `${production.review_sites} review sites`
      }
    ],
    files,
    total_findings: total,
    findings_truncated: findingsTruncated ?? (total > findings.length),
    findings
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
  wrapHostCall?: (call: OrcaWorkerApi['host']['call']) => OrcaWorkerApi['host']['call']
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
      const wrapped = options.wrapHostCall
        ? { ...orca, host: { ...orca.host, call: options.wrapHostCall(orca.host.call.bind(orca.host)) } }
        : orca
      main.default(wrapped)
    }
  }, { host })
  await tick()
  return { worker, host, writeSetting }
}

export function captureThrow(action: () => unknown): unknown {
  try {
    action()
    return null
  } catch (error) {
    return error
  }
}

export async function rejectionMessage(promise: Promise<unknown>): Promise<string | null> {
  try {
    await promise
    return null
  } catch (error) {
    return error instanceof Error ? error.message : String(error)
  }
}
