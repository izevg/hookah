// Mounted worker integration tests for remote SSH hosts and paired Orca environments.
import { assert, mockHost, mountWorker, test } from 'orca/testing'
import type { Exec, ExecResult } from '../../src/hookah'
import { buildRemoteCommand } from '../../src/remote/ssh'
import * as main from '../../src/worker'

type Ctx = { workspaceId: string; branch: string; displayName: string; terminals: { id: string; title?: string }[] }
type Stub = {
  path: string; reportedRoot?: string; standing?: 'pass' | 'fail'; problems?: number; lines?: string[]
  changedIndex?: number; overallIndex?: number; setupDetect?: string; detectOut?: string; extra?: [string, ExecResult][]
}

const tick = () => new Promise((resolve) => setTimeout(resolve, 20))
const OK = (stdout: string): ExecResult => ({ code: 0, stdout, stderr: '', failed: null })
const ctx = (workspaceId: string, branch = 'main', displayName = branch): Ctx => ({ workspaceId, branch, displayName, terminals: [] })

const SSH_HOST_ID = 'ssh:ssh-1792757253897-nn6cdx'
const OFFLINE_HOST_ID = 'ssh:ssh-offline-1'
const REMOTE_MAIN = '/srv/repo-a/main'
const REMOTE_FIX = '/srv/repo-a/fix'
const LOCAL_PATH = '/local/app'
const LOCAL_WS = { id: 'local-1', kind: 'worktree', name: 'local-app', projectId: 'loc', path: LOCAL_PATH, branch: 'main', hostId: 'local' }
const SSH_MAIN_WS = { id: 'rem-1', kind: 'worktree', name: 'main', projectId: 'repo-a', path: REMOTE_MAIN, branch: 'main', hostId: SSH_HOST_ID }
const SSH_FIX_WS = { id: 'rem-2', kind: 'worktree', name: 'fix', projectId: 'repo-a', path: REMOTE_FIX, branch: 'fix', hostId: SSH_HOST_ID }
const OTHER_HOST_SAME_PROJECT_WS = { id: 'other-rem', kind: 'worktree', name: 'other-host', projectId: 'repo-a', path: '/other/repo-a', branch: 'other', hostId: OFFLINE_HOST_ID }
const OFFLINE_WS = { id: 'off-1', kind: 'worktree', name: 'offline-wt', projectId: 'repo-o', path: '/srv/off', branch: 'main', hostId: OFFLINE_HOST_ID }
const CLAUDE_MISSING = 'claude: installed (binary /usr/bin/claude); project: not configured; user: not configured\n'

const HOSTS_JSON = JSON.stringify({
  ok: true,
  result: {
    hosts: [
      { kind: 'ssh', name: 'strana-immers', id: 'ssh-1792757253897-nn6cdx', selector: '--host ssh:ssh-1792757253897-nn6cdx', connected: true, connectionStatus: 'connected' },
      { kind: 'ssh', name: 'offline-box', id: 'ssh-offline-1', selector: '--host ssh:ssh-offline-1', connected: false, connectionStatus: 'disconnected' },
      { kind: 'environment', name: 'strana-immers', id: 'env-1', platform: 'linux', selector: '--environment strana-immers' }
    ]
  }
})

const ENV_LIST_JSON = JSON.stringify({
  ok: true,
  result: {
    worktrees: [
      { id: `repo-a::${REMOTE_MAIN}`, repoId: 'repo-a', displayName: 'main', branch: 'refs/heads/main', path: REMOTE_MAIN, hostId: 'local' },
      { id: `repo-a::${REMOTE_FIX}`, repoId: 'repo-a', displayName: 'fix', branch: 'refs/heads/fix', path: REMOTE_FIX, hostId: 'local' }
    ]
  }
})

const statusJson = (root: string, standing: 'pass' | 'fail', problems: number, lines: string[]) =>
  JSON.stringify({ v: 1, root, overall: standing, projects: [{ root, status: { phase: 'stop', standing, problems, detail: null, at_ms: 99, lines } }] })

const slopJson = (root: string, index: number, files = [{ path: 'src/app.ts', score: index, sloc: 30, max_cc: 4, findings: 0, is_test: false }]) =>
  JSON.stringify({ v: 1, root, index, partial: false, scoring_version: '1', dimensions: [], files, findings: [] })

const sshKey = (target: string, cwd: string, file: string, ...args: string[]) =>
  ['ssh', '-o', 'BatchMode=yes', '-o', 'ConnectTimeout=5', '-T', '--', target, buildRemoteCommand(cwd, file, args)].join(' ')

function keyedExec(table: Map<string, ExecResult>, calls: string[]): Exec {
  return async (file, args) => {
    const key = [file, ...args].join(' ')
    calls.push(key)
    return table.get(key) ?? { code: 2, stdout: '', stderr: `unmatched: ${key}`, failed: null }
  }
}

function remoteStubEntries(target: string, {
  path, reportedRoot = path, standing = 'pass', problems = 0, lines = [], changedIndex = 0, overallIndex = 0,
  setupDetect = '', detectOut = `project: ${reportedRoot}\necosystem: rust\ncache: hit\ntools:\n  lint clippy: cargo clippy\n`, extra = []
}: Stub): [string, ExecResult][] {
  return [
    [sshKey(target, path, 'hookah', 'status', '--json', '--root', path), OK(statusJson(reportedRoot, standing, problems, lines))],
    [sshKey(target, path, 'hookah', 'slop', '--changed', '--json', '--root', path), OK(slopJson(reportedRoot, changedIndex))],
    [sshKey(target, path, 'hookah', 'slop', '--json', '--root', path), OK(slopJson(reportedRoot, overallIndex))],
    [sshKey(target, path, 'hookah', 'setup', '--detect'), OK(setupDetect)],
    [sshKey(target, path, 'hookah', 'detect', path), OK(detectOut)],
    ...extra
  ]
}

function localEntries(path: string, standing: 'pass' | 'fail' = 'pass', problems = 0, changedIndex = 4): [string, ExecResult][] {
  return [
    ['hookah --version', OK('hookah 0.7.2\n')],
    [`hookah status --json --root ${path}`, OK(statusJson(path, standing, problems, []))],
    [`hookah slop --changed --json --root ${path}`, OK(slopJson(path, changedIndex))],
    [`hookah slop --json --root ${path}`, OK(slopJson(path, 10))],
    ['hookah setup --detect', OK('')],
    [`hookah detect ${path}`, OK(`project: ${path}\necosystem: node\ncache: hit\ntools: none detected\n`)]
  ]
}

function remoteTable(target: string, stubs: Stub[], extra: [string, ExecResult][] = []): Map<string, ExecResult> {
  return new Map<string, ExecResult>([
    ['orca host list --json', OK(HOSTS_JSON)],
    [sshKey(target, '/', 'hookah', '--version'), OK('hookah 0.7.2\n')],
    ...stubs.flatMap((stub) => remoteStubEntries(target, stub)),
    ...extra
  ])
}

async function mountRemoteWorker(options: {
  table: Map<string, ExecResult>; readContext: Ctx | (() => Ctx); workspaces?: unknown[]; settings?: Record<string, string | number>
}) {
  const calls: string[] = []
  main.runner.exec = keyedExec(options.table, calls)
  const host = mockHost({
    settings: options.settings ?? {},
    results: {
      'workspace.list': { workspaces: options.workspaces ?? [LOCAL_WS, SSH_MAIN_WS, SSH_FIX_WS, OTHER_HOST_SAME_PROJECT_WS, OFFLINE_WS], truncated: false },
      'workspace.readContext': options.readContext,
      'statusBar.update': { ok: true },
      'notifications.show': { delivered: true }
    }
  })
  const worker = await mountWorker(main, { host })
  await tick()
  return { worker, host, calls }
}

test('focused SSH worktree loads status, slop, siblings, SSH badge, and real status bar standing', async () => {
  const table = remoteTable('strana-immers', [
    { path: REMOTE_MAIN, standing: 'fail', problems: 2, lines: ['src/app.ts:4: boom'], changedIndex: 14, overallIndex: 31 },
    { path: REMOTE_FIX, standing: 'pass', changedIndex: 3 }
  ])
  const { worker, host } = await mountRemoteWorker({ table, readContext: ctx('rem-1') })

  const answer = await worker.request('hookah.list')
  const lastBar = (host.callsOf('statusBar.update') as { text?: string; tone?: string }[]).at(-1)

  assert.deepEqual([answer.error, answer.unsupportedWorkspace, answer.focusedWorkspaceId, answer.worktrees[0].slop.overall?.index],
    [null, null, 'rem-1', 31])
  assert.deepEqual(answer.worktrees.map((w) => [w.workspaceId, w.hostLabel, w.overall, w.problems]),
    [['rem-1', 'SSH: strana-immers', 'fail', 2], ['rem-2', 'SSH: strana-immers', 'pass', 0]])
  assert.deepEqual([lastBar?.text, lastBar?.tone], ['hookah: 2 problems', 'danger'])
  await worker.deactivate()
})

test('paired environment worktree absent from workspace.list resolves via orca environment and SSH', async () => {
  const table = remoteTable('strana-immers', [
    { path: REMOTE_MAIN, standing: 'pass', changedIndex: 5, overallIndex: 11 },
    { path: REMOTE_FIX, standing: 'pass', changedIndex: 0 }
  ], [['orca worktree list --environment strana-immers --json', OK(ENV_LIST_JSON)]])
  const { worker } = await mountRemoteWorker({ table, workspaces: [LOCAL_WS], readContext: ctx(`repo-a::${REMOTE_MAIN}`) })

  const answer = await worker.request('hookah.list')

  assert.deepEqual([answer.error, answer.focusedWorkspaceId, answer.worktrees[0].hostLabel, answer.worktrees[0].slop.overall?.index],
    [null, `repo-a::${REMOTE_MAIN}`, 'Remote: strana-immers', 11])
  assert.deepEqual(answer.worktrees.map((w) => w.workspaceId), [`repo-a::${REMOTE_MAIN}`, `repo-a::${REMOTE_FIX}`])
  await worker.deactivate()
})

test('remote hookah client enforces verifyRoot and rejects mismatched status root', async () => {
  const table = remoteTable('strana-immers', [
    { path: REMOTE_MAIN, reportedRoot: '/srv/other-repo', standing: 'fail', problems: 5, lines: ['x.ts:1: wrong'], changedIndex: 50, overallIndex: 60 }
  ])
  const { worker } = await mountRemoteWorker({ table, readContext: ctx('rem-1') })

  const answer = await worker.request('hookah.list')

  assert.match(answer.worktrees[0].statusError ?? '', /root mismatch/)
  assert.deepEqual([answer.worktrees[0].overall, answer.worktrees[0].slop], [null, { overall: null, changed: null }])
  await worker.deactivate()
})

test('switching focus between local and remote SSH emits focusChanged and isolates state', async () => {
  let current = ctx('rem-1')
  const table = remoteTable('strana-immers', [
    { path: REMOTE_MAIN, standing: 'fail', problems: 1, lines: ['r.ts:1: err'], changedIndex: 20, overallIndex: 40 },
    { path: REMOTE_FIX }
  ], localEntries(LOCAL_PATH, 'pass', 0, 2))
  const { worker } = await mountRemoteWorker({ table, readContext: () => current })
  await worker.emit('workspace.changed', { context: current })
  await tick()
  const postsBefore = worker.posts.length

  current = ctx('local-1', 'main', 'local-app')
  await worker.emit('workspace.changed', { context: current })
  const localList = await worker.request('hookah.list')

  assert.deepEqual(worker.posts.slice(postsBefore).map(({ event, payload }) => ({ event, payload })),
    [{ event: 'hookah.changed', payload: { workspaceId: null, focusChanged: true } }])
  assert.deepEqual([localList.focusedWorkspaceId, localList.worktrees[0].hostLabel, localList.worktrees[0].overall],
    ['local-1', null, 'pass'])
  await worker.deactivate()
})

test('disconnected SSH host reports actionable diagnostic without spawning ssh', async () => {
  const table = new Map<string, ExecResult>([['orca host list --json', OK(HOSTS_JSON)]])
  const { worker, host, calls } = await mountRemoteWorker({ table, readContext: ctx('off-1', 'main', 'offline-wt') })

  const answer = await worker.request('hookah.list')
  const lastBar = (host.callsOf('statusBar.update') as { text?: string; tooltip?: string }[]).at(-1)

  assert.equal(answer.focusedWorkspaceId, null)
  assert.equal(answer.unsupportedWorkspace?.hostId, OFFLINE_HOST_ID)
  assert.match(answer.unsupportedWorkspace?.reason ?? '', /offline-box is disconnected/)
  assert.equal(lastBar?.text, 'hookah: remote')
  assert.match(lastBar?.tooltip ?? '', /offline-box is disconnected/)
  assert.equal(calls.some((call) => call.startsWith('ssh ')), false)
  await worker.deactivate()
})

test('missing remote hookah fails open, negative-caches SSH probe, and does not stall local worktrees', async () => {
  let current = ctx('rem-1')
  const versionKey = sshKey('strana-immers', '/', 'hookah', '--version')
  const table = new Map<string, ExecResult>([
    ['orca host list --json', OK(HOSTS_JSON)],
    [versionKey, { code: 127, stdout: '', stderr: 'sh: hookah: not found\n', failed: null }],
    ...localEntries(LOCAL_PATH, 'pass', 0, 1)
  ])
  const { worker, host, calls } = await mountRemoteWorker({ table, readContext: () => current })

  const first = await worker.request('hookah.list')
  const sshProbesAfterFirst = calls.filter((call) => call === versionKey).length
  const second = await worker.request('hookah.list')
  const sshProbesAfterSecond = calls.filter((call) => call === versionKey).length
  const remoteBar = (host.callsOf('statusBar.update') as { text?: string }[]).at(-1)
  current = ctx('local-1', 'main', 'local-app')
  const localList = await worker.request('hookah.list')

  assert.match(first.unsupportedWorkspace?.reason ?? '', /cannot run `hookah` on SSH host strana-immers/)
  assert.equal(second.unsupportedWorkspace?.reason, first.unsupportedWorkspace?.reason)
  assert.deepEqual([sshProbesAfterFirst, sshProbesAfterSecond], [1, 1])
  assert.equal(remoteBar?.text, 'hookah: unavailable')
  assert.deepEqual([localList.focusedWorkspaceId, localList.worktrees[0].overall], ['local-1', 'pass'])
  await worker.deactivate()
})

test('manual refresh clears negative remote cache and recovers when remote hookah becomes available', async () => {
  const versionKey = sshKey('strana-immers', '/', 'hookah', '--version')
  const table = remoteTable('strana-immers', [{ path: REMOTE_MAIN, standing: 'pass', changedIndex: 1 }, { path: REMOTE_FIX }])
  table.set(versionKey, { code: 127, stdout: '', stderr: 'not found\n', failed: null })
  const { worker } = await mountRemoteWorker({ table, readContext: ctx('rem-1') })

  const failed = await worker.request('hookah.list')
  table.set(versionKey, OK('hookah 0.7.2\n'))
  const recovered = await worker.request('hookah.list', { refresh: true })

  assert.equal(failed.focusedWorkspaceId, null)
  assert.deepEqual([recovered.focusedWorkspaceId, recovered.unsupportedWorkspace, recovered.worktrees[0].overall], ['rem-1', null, 'pass'])
  await worker.deactivate()
})

test('hookah.status reports both remote SSH focus and local worktree with host isolation', async () => {
  const table = remoteTable('strana-immers', [
    { path: REMOTE_MAIN, standing: 'pass', changedIndex: 7 }
  ], localEntries(LOCAL_PATH, 'pass', 0, 2))
  const { worker } = await mountRemoteWorker({ table, readContext: ctx('rem-1') })

  const report = String(await worker.command('hookah.status'))

  assert.match(report, /^\* main \(main\): Passed, diff 1f, slop 7\/100/m)
  assert.match(report, /^local-app \(main\): Passed, diff 1f, slop 2\/100/m)
  await worker.deactivate()
})

test('hookah.check, hookah.inspect, and hookah.setup route over SSH for verified remote worktrees', async () => {
  const checkKey = sshKey('strana-immers', REMOTE_MAIN, 'hookah', 'check', '--changed', '--root', REMOTE_MAIN)
  const setupKey = sshKey('strana-immers', REMOTE_MAIN, 'hookah', 'setup', 'claude', '--scope', 'project')
  const table = remoteTable('strana-immers', [
    { path: REMOTE_MAIN, setupDetect: CLAUDE_MISSING, extra: [[checkKey, OK('PASS .\n')], [setupKey, OK('wrote .claude/settings.json\n')]] },
    { path: REMOTE_FIX, standing: 'pass', overallIndex: 15 }
  ])
  const { worker, calls } = await mountRemoteWorker({ table, readContext: ctx('rem-1') })
  calls.length = 0

  const inspected = await worker.request('hookah.inspect', { workspaceId: 'rem-2' })
  const checked = await worker.request('hookah.check', { workspaceId: 'rem-1' })
  const setup = await worker.request('hookah.setup', { workspaceId: 'rem-1' })
  await tick()

  assert.deepEqual([inspected.error, inspected.worktree?.workspaceId, inspected.worktree?.slop.overall?.index], [null, 'rem-2', 15])
  assert.deepEqual([checked.started, setup.ok], [true, true])
  assert.equal(calls.includes(checkKey), true)
  assert.equal(calls.includes(setupKey), true)
  await worker.deactivate()
})

test('agent.launch.before in auto mode makes zero SSH calls on remote worktrees', async () => {
  const table = remoteTable('strana-immers', [{ path: REMOTE_MAIN, setupDetect: CLAUDE_MISSING }, { path: REMOTE_FIX }])
  const { worker, calls } = await mountRemoteWorker({ table, settings: { setup: 'auto' }, readContext: ctx('rem-1') })
  calls.length = 0
  const event = { agent: 'claude', workspaceId: 'rem-1', workspaceKind: 'worktree' as const, command: 'claude', env: {} }

  const decision = await worker.hooks.fire('agent.launch.before', event)

  assert.deepEqual(decision, { kind: 'continue', event })
  assert.deepEqual(calls, [])
  await worker.deactivate()
})

test('hookah.settings.set rejects invalid remoteHosts and saves trimmed valid mappings', async () => {
  const table = new Map<string, ExecResult>(localEntries(LOCAL_PATH))
  const { worker } = await mountRemoteWorker({ table, readContext: ctx('local-1', 'main', 'local-app') })

  const rejected = await worker.request('hookah.settings.set', { remoteHosts: 'ssh:box=-bad' })
  const saved = await worker.request('hookah.settings.set', { remoteHosts: '  ssh:box=dev@box.internal  ' })

  assert.match(rejected.error ?? '', /Invalid SSH target/)
  assert.equal(rejected.settings.remoteHosts, '')
  assert.equal(saved.error, null)
  assert.equal(saved.settings.remoteHosts, 'ssh:box=dev@box.internal')
  await worker.deactivate()
})
