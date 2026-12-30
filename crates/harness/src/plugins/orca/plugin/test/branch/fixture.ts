import { assert, mockHost, mount } from 'orca/testing'
import type { OrcaWorkerApi } from 'orca/worker'
import * as panel from '../../src/panel'
import { parseSlopBranch, type ExecResult } from '../../src/hookah'
import type {
  BranchRequest, BranchResponse, OpenFileRequest, RefsRequest, WorktreeList, WorktreeRow
} from '../../src/protocol'
import { keyedExec, localHookahEntries, mountHookahWorker, okResult, slopDocument, sshKey, workspaceCtx } from '../fixtures/hookah'
import { REMOTE_MAIN, remoteTable, SSH_MAIN_WS } from '../fixtures/remote'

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
  const refRequests: RefsRequest[] = []
  const opened: OpenFileRequest[] = []
  let listReply: WorktreeList | Promise<WorktreeList> = listing
  const view = await mount(panel, { host: mockHost({ requests: {
    'hookah.list': () => listReply,
    'hookah.inspect': ({ workspaceId: id }) => required(inspections, id),
    'hookah.slop.branch': (input) => {
      requests.push(input)
      return required(table, requestKey(input))
    },
    'hookah.slop.refs': (input) => {
      refRequests.push(input)
      return required(refs, input.workspaceId)
    },
    'hookah.openFile': (input) => {
      opened.push(input)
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

export async function within<T>(promise: Promise<T>, label: string, ms = 500): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined
  try {
    return await Promise.race([
      promise,
      new Promise<never>((_resolve, reject) => {
        timer = setTimeout(() => reject(new Error(`Timed out waiting for ${label}`)), ms)
      })
    ])
  } finally {
    clearTimeout(timer)
  }
}

export const localDraftCmd = ['hookah', ...branchFlags(REMOTE_MAIN, 'local-draft')].join(' ')
export const sshBranchRequest = { workspaceId: SSH_MAIN_WS.id, hostId: SSH_MAIN_WS.hostId, includeUncommitted: false }
export const sshRefsCmd = sshKey(
  'strana-immers', REMOTE_MAIN, 'git', 'for-each-ref', '--sort=-committerdate',
  '--format=%(refname:short)%09%(symref)', 'refs/heads', 'refs/remotes'
)

export function branchHookKey(input: Pick<BranchRequest, 'hostId' | 'baseOverride' | 'refresh'>): string {
  return JSON.stringify([input.hostId ?? null, input.baseOverride ?? null, input.refresh === true])
}

export type HostCall = OrcaWorkerApi['host']['call']
export type HostHook = (call: HostCall, method: string, ...args: unknown[]) => Promise<unknown>

export type CrossHostOptions = {
  contextWorkspaceId?: string
  localDisplayName?: string
  emitInitialFocus?: boolean
  execHooks?: Map<string, () => void>
  branchHooks?: Map<string, (reply: BranchResponse) => void>
  hostHooks?: Map<string, HostHook[]>
}

export async function mountCrossHostCollision(
  localDraftReply: ExecResult | Promise<ExecResult>,
  {
    contextWorkspaceId = SSH_MAIN_WS.id,
    localDisplayName = 'main',
    emitInitialFocus = true,
    execHooks = new Map(),
    branchHooks = new Map(),
    hostHooks = new Map()
  }: CrossHostOptions = {}
) {
  const localRow = { ...SSH_MAIN_WS, name: localDisplayName, hostId: 'local', baseRef: 'main' }
  const sshRow = { ...SSH_MAIN_WS, baseRef: 'main' }
  const workspaces: unknown[] = [localRow]
  let currentContext = workspaceCtx(contextWorkspaceId, 'main', localDisplayName)
  const calls: string[] = []
  const refRequests: RefsRequest[] = []
  const localCmd = (base: string) => ['hookah', ...branchFlags(REMOTE_MAIN, base)].join(' ')
  const sshCmd = (base: string) => sshKey('strana-immers', REMOTE_MAIN, 'hookah', ...branchFlags(REMOTE_MAIN, base))
  const table = remoteTable('strana-immers', [{ path: REMOTE_MAIN }], [
    ...localHookahEntries(REMOTE_MAIN),
    [localCmd('main'), okResult(JSON.stringify(branchDocument(REMOTE_MAIN, 'main')))],
    [localDraftCmd, localDraftReply],
    [sshCmd('main'), okResult(JSON.stringify(branchDocument(REMOTE_MAIN, 'main')))],
    [sshCmd('remote-main'), okResult(JSON.stringify(branchDocument(REMOTE_MAIN, 'remote-main')))],
    [sshCmd('local-draft'), okResult(JSON.stringify(branchDocument(REMOTE_MAIN, 'local-draft')))],
    [sshRefsCmd, okResult('remote-only\t\n')]
  ])
  const passThrough: HostHook = (call, method, ...args) =>
    (call as (m: string, ...a: unknown[]) => Promise<unknown>)(method, ...args)
  const { worker } = await mountHookahWorker({
    exec: keyedExec(table, calls, (key) => { execHooks.get(key)?.(); return key }),
    listing: { truncated: false, workspaces },
    readContext: () => currentContext,
    wrapHostCall: (call) => ((method: string, ...args: unknown[]) =>
      (hostHooks.get(method)?.shift() ?? passThrough)(call, method, ...args)) as HostCall
  })
  if (emitInitialFocus) await worker.emit('workspace.changed', { context: currentContext })
  const view = await mount(panel, { host: mockHost({ requests: {
    'hookah.list': (input) => worker.request('hookah.list', input),
    'hookah.inspect': (input) => worker.request('hookah.inspect', input),
    'hookah.slop.branch': async (input: BranchRequest) => {
      const reply = await worker.request('hookah.slop.branch', input)
      branchHooks.get(branchHookKey(input))?.(reply)
      return reply
    },
    'hookah.slop.refs': (input: RefsRequest) => {
      refRequests.push(input)
      return worker.request('hookah.slop.refs', input)
    },
    'hookah.openFile': (input) => worker.request('hookah.openFile', input),
    'hookah.settings.get': () => worker.request('hookah.settings.get')
  } }) })
  const seedSsh = async (base: string) => {
    const previousRows = [...workspaces]
    const previousContext = currentContext
    workspaces.splice(0, workspaces.length, sshRow)
    currentContext = workspaceCtx(contextWorkspaceId, 'main', 'main')
    const seeded = await worker.request('hookah.slop.branch', { ...sshBranchRequest, baseOverride: base })
    workspaces.splice(0, workspaces.length, ...previousRows)
    currentContext = previousContext
    return seeded
  }
  const switchListingToSsh = () => {
    workspaces.splice(0, workspaces.length, sshRow)
    currentContext = workspaceCtx(contextWorkspaceId, 'main', 'main')
  }
  const switchToSsh = async (awaitPost = true, seed = true) => {
    switchListingToSsh()
    if (seed) await worker.request('hookah.slop.branch', { ...sshBranchRequest, baseOverride: 'remote-main' })
    const postsBefore = worker.posts.length
    await worker.emit('workspace.changed', { context: currentContext })
    const post = worker.posts.slice(postsBefore).find(({ event }) => event === 'hookah.changed')
    const posted = post === undefined
      ? Promise.resolve()
      : view.post('hookah.changed', post.payload as { workspaceId: string | null; focusChanged?: boolean })
    if (awaitPost) await posted
    return { payload: post?.payload ?? null, posted }
  }
  const emitTerminalOnly = async () => {
    const postsBefore = worker.posts.length
    await worker.emit('workspace.changed', {
      context: { ...currentContext, terminals: [{ id: 't1', title: 'shell' }] }
    })
    return worker.posts.slice(postsBefore).filter(({ event }) => event === 'hookah.changed')
  }
  return {
    view, worker, calls, refRequests, sshLocalDraftCmd: sshCmd('local-draft'),
    seedSsh, switchListingToSsh, switchToSsh, emitTerminalOnly
  }
}
