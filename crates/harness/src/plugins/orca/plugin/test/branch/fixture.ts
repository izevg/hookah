import { assert, mockHost, mount } from 'orca/testing'
import * as panel from '../../src/panel'
import { parseSlopBranch } from '../../src/hookah'
import type { BranchRequest, BranchResponse, FindingLocation, WorktreeList, WorktreeRow } from '../../src/protocol'
import { slopDocument } from '../fixtures/hookah'

export const workspaceId = 'branch-workspace'
export const root = '/branch-workspace'
export const focused: WorktreeRow = {
  workspaceId, hostId: 'local', path: root, name: 'feature', branch: 'feature', overall: null, problems: 0, atMs: null,
  running: false, statusError: null, checkError: null, projects: [], agentHooks: [],
  slop: { overall: null, changed: null }
}
export const sibling: WorktreeRow = { ...focused, workspaceId: 'sibling', path: '/sibling', name: 'sibling' }
export const listing: WorktreeList = {
  focusedWorkspaceId: workspaceId, projectId: 'p', error: null, unsupportedWorkspace: null,
  worktrees: [focused, sibling]
}
export const tabs = { type: 'Tabs', label: 'Sections' }
export const branchLink = { type: 'Link', text: 'Branch diff' }
export const request = { workspaceId, hostId: 'local', includeUncommitted: false }
export const empty: BranchResponse = { detectedBase: null, baseOverride: null, canOpen: true, report: null, error: null }

export function branchFlags(rootDir: string, base: string, working = false): string[] {
  return ['slop', '--base', base, ...(working ? ['--include-uncommitted'] : []),
    '--json', '--root', rootDir, '--report-limit', '4294967295']
}

export function branchDocument(rootDir: string, base = 'main', working = false) {
  const options = { scope: 'branch' as const, peerUniverse: 'branch' as const, selectedPaths: ['src/app.rs'] }
  const before = slopDocument(rootDir, 2, options)
  const after = slopDocument(rootDir, 5, {
    ...options,
    partial: true,
    findings: ['src/app.rs:2: unchanged declaration', 'src/app.rs:5:7: changed statement'],
    totalFindings: 2
  })
  return {
    v: 2, schema_version: '2.0.0-evidence', scope: 'branch', root: rootDir, partial: true,
    branch: {
      requested_base: base, resolved_base: base, merge_base: 'abcdef1234567890', target: working ? 'working_tree' : 'head',
      include_uncommitted: working, before, after,
      touched_files: { before: 1, after: 1, shared: 1, added: 0, modified: 1, renamed: 0, deleted: 0 },
      changed_lines: { 'src/app.rs': [[5, 8]] }
    }
  }
}

export function response(base: string, path = root, working = false): BranchResponse {
  return { ...empty, baseOverride: base, report: parseSlopBranch(JSON.stringify(branchDocument(path, base, working))) }
}

function requestKey(input: BranchRequest): string {
  return JSON.stringify([input.workspaceId, input.hostId ?? null, input.includeUncommitted, input.baseOverride ?? null,
    input.baseOverride === null, input.refresh === true])
}

function required<T>(table: Map<string, T>, key: string): T {
  const value = table.get(key)
  if (value === undefined) throw new Error(`No test response for ${key}`)
  return value
}

export type RefAnswer = { refs: string[]; error: string | null }
export type RefEntry = RefAnswer | Promise<RefAnswer>
export type View = Awaited<ReturnType<typeof mount>>

export async function mountBranch(
  entries: [BranchRequest, BranchResponse | Promise<BranchResponse>][],
  inspection: { worktree: WorktreeRow; error: null } | Promise<{ worktree: WorktreeRow; error: null }> =
    { worktree: sibling, error: null },
  refsByWorkspace: Map<string, RefEntry> = new Map([
    [workspaceId, { refs: ['main', 'origin/release/0.9.0', 'topic/fix'], error: null }]
  ])
) {
  const table = new Map(entries.map(([input, result]) => [requestKey(input), result]))
  const inspections = new Map([[sibling.workspaceId, inspection]])
  const refs = new Map(refsByWorkspace)
  const requests: BranchRequest[] = []
  const refRequests: { workspaceId: string }[] = []
  const opened: { workspaceId: string; location: FindingLocation }[] = []
  let listReply: WorktreeList | Promise<WorktreeList> = listing
  const view = await mount(panel, { host: mockHost({ requests: {
    'hookah.list': () => listReply,
    'hookah.inspect': ({ workspaceId: id }) => required(inspections, id),
    'hookah.slop.branch': (input) => {
      requests.push(input)
      return required(table, requestKey(input))
    },
    'hookah.slop.refs': ({ workspaceId: id }) => {
      refRequests.push({ workspaceId: id })
      return required(refs, id)
    },
    'hookah.openFile': ({ workspaceId: id, hostId: _hostId, ...location }) => {
      opened.push({ workspaceId: id, location })
      return { error: null }
    },
    'hookah.settings.get': () => ({
      hookahPath: 'hookah', setup: 'suggest', checkTimeoutSeconds: 300, wslDistro: '', remoteHosts: ''
    })
  } }) })
  return {
    view, requests, refRequests, opened, refs,
    setBranch: (input: BranchRequest, next: BranchResponse | Promise<BranchResponse>) => { table.set(requestKey(input), next) },
    setList: (next: WorktreeList | Promise<WorktreeList>) => { listReply = next }
  }
}

export function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((finish, fail) => { resolve = finish; reject = fail })
  return { promise, resolve, reject }
}

export async function verifyRender(view: View): Promise<void> {
  assert.deepEqual(view.errors, [])
  assert.deepEqual(view.warnings, [])
  await view.unmount()
}
