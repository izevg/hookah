// Mounted worker integration tests for remote SSH hosts and paired Orca environments.
import { assert, mockHost, mountWorker, test } from 'orca/testing'
import type { ExecResult } from '../../src/hookah'
import { buildRemoteCommand } from '../../src/remote/ssh'
import * as main from '../../src/worker'
import {
  hookahStubEntries, keyedExec, okResult, slopJson, statusJson, tick, workspaceCtx,
  type TestContext, type WorktreeStub
} from '../fixtures/hookah'

const SSH_HOST_ID = 'ssh:ssh-1792757253897-nn6cdx'
const OFFLINE_HOST_ID = 'ssh:ssh-offline-1'
const REMOTE_MAIN = '/srv/repo-a/main'
const REMOTE_FIX = '/srv/repo-a/fix'
const LOCAL_PATH = '/local/app'
const LOCAL_WS = { id: 'local-1', kind: 'worktree', name: 'local-app', projectId: 'loc', path: LOCAL_PATH, branch: 'main', hostId: 'local' }
const SSH_MAIN_WS = { id: 'rem-1', kind: 'worktree', name: 'main', projectId: 'repo-a', path: REMOTE_MAIN, branch: 'main', hostId: SSH_HOST_ID }
const SSH_FIX_WS = { id: 'rem-2', kind: 'worktree', name: 'fix', projectId: 'repo-a', path: REMOTE_FIX, branch: 'fix', hostId: SSH_HOST_ID }
const OTHER_HOST_WS = { id: 'other-rem', kind: 'worktree', name: 'other-host', projectId: 'repo-a', path: '/other/repo-a', branch: 'other', hostId: OFFLINE_HOST_ID }
const OFFLINE_WS = { id: 'off-1', kind: 'worktree', name: 'offline-wt', projectId: 'repo-o', path: '/srv/off', branch: 'main', hostId: OFFLINE_HOST_ID }
const CLAUDE_MISSING = 'claude: installed (binary /usr/bin/claude); project: not configured; user: not configured\n'
const WSL_SH = 'PATH="$HOME/.local/bin:$PATH"; exec "$@"'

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

const sshKey = (target: string, cwd: string, file: string, ...args: string[]) =>
  ['ssh', '-o', 'BatchMode=yes', '-o', 'ConnectTimeout=5', '-T', '--', target, buildRemoteCommand(cwd, file, args)].join(' ')

function localEntries(path: string, standing: 'pass' | 'fail' = 'pass', problems = 0, changedIndex = 4): [string, ExecResult][] {
  return [
    ['hookah --version', okResult('hookah 0.7.2\n')],
    [`hookah status --json --root ${path}`, okResult(statusJson(path, standing, problems, []))],
    [`hookah slop --changed --json --root ${path}`, okResult(slopJson(path, changedIndex))],
    [`hookah slop --json --root ${path}`, okResult(slopJson(path, 10))],
    ['hookah setup --detect', okResult('')],
    [`hookah detect ${path}`, okResult(`project: ${path}\necosystem: node\ncache: hit\ntools: none detected\n`)]
  ]
}

function remoteTable(
  target: string,
  stubs: WorktreeStub[],
  extra: [string, ExecResult | Promise<ExecResult>][] = []
): Map<string, ExecResult | Promise<ExecResult>> {
  const keyFor = (cwd: string, file: string, ...args: string[]) => sshKey(target, cwd, file, ...args)
  return new Map<string, ExecResult | Promise<ExecResult>>([
    ['orca host list --json', okResult(HOSTS_JSON)],
    [sshKey(target, '/', 'hookah', '--version'), okResult('hookah 0.7.2\n')],
    ...stubs.flatMap((stub) => hookahStubEntries(keyFor, stub)),
    ...extra
  ])
}

function replaceSshResponses(table: Map<string, ExecResult | Promise<ExecResult>>, response: ExecResult): void {
  for (const key of [...table.keys()]) {
    if (key.startsWith('ssh ')) table.set(key, response)
  }
}

async function mountRemoteWorker(options: {
  table: Map<string, ExecResult | Promise<ExecResult>>; readContext: TestContext | (() => TestContext)
  workspaces?: unknown[]; settings?: Record<string, string | number>
}) {
  const calls: string[] = []
  main.runner.exec = keyedExec(options.table, calls)
  const host = mockHost({
    settings: options.settings ?? {},
    results: {
      'workspace.list': { workspaces: options.workspaces ?? [LOCAL_WS, SSH_MAIN_WS, SSH_FIX_WS, OTHER_HOST_WS, OFFLINE_WS], truncated: false },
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
  return { worker, host, calls, writeSetting }
}

const CHECK_MAIN_KEY = sshKey('strana-immers', REMOTE_MAIN, 'hookah', 'check', '--changed', '--root', REMOTE_MAIN)
const SETUP_MAIN_KEY = sshKey('strana-immers', REMOTE_MAIN, 'hookah', 'setup', 'claude', '--scope', 'project')
const VERSION_KEY = sshKey('strana-immers', '/', 'hookah', '--version')

async function mountMissingRemoteHookah() {
  const table = remoteTable('strana-immers', [{ path: REMOTE_MAIN, standing: 'pass', changedIndex: 1 }, { path: REMOTE_FIX }])
  table.set(VERSION_KEY, { code: 127, stdout: '', stderr: 'not found\n', failed: null })
  const mounted = await mountRemoteWorker({ table, readContext: workspaceCtx('rem-1') })
  return { ...mounted, restoreBinary: () => table.set(VERSION_KEY, okResult('hookah 0.7.2\n')) }
}

async function mountActionRemote(extra: [string, ExecResult][], setupDetect = '') {
  const table = remoteTable('strana-immers', [{ path: REMOTE_MAIN, setupDetect, extra }, { path: REMOTE_FIX }])
  const mounted = await mountRemoteWorker({ table, readContext: workspaceCtx('rem-1') })
  mounted.calls.length = 0
  return mounted
}

test('focused SSH worktree loads status, slop, siblings, SSH badge, and real status bar standing', async () => {
  const table = remoteTable('strana-immers', [
    { path: REMOTE_MAIN, standing: 'fail', problems: 2, lines: ['src/app.ts:4: boom'], changedIndex: 14, overallIndex: 31 },
    { path: REMOTE_FIX, standing: 'pass', changedIndex: 3 }
  ])
  const { worker, host } = await mountRemoteWorker({ table, readContext: workspaceCtx('rem-1') })

  const answer = await worker.request('hookah.list')
  const lastBar = (host.callsOf('statusBar.update') as { text?: string; tone?: string }[]).at(-1)

  assert.deepEqual([answer.error, answer.unsupportedWorkspace, answer.focusedWorkspaceId, answer.worktrees[0].slop.overall?.index],
    [null, null, 'rem-1', 31])
  assert.deepEqual(answer.worktrees.map((w) => [w.workspaceId, w.hostLabel, w.overall, w.problems]),
    [['rem-1', 'SSH: strana-immers', 'fail', 2], ['rem-2', 'SSH: strana-immers', 'pass', 0]])
  assert.deepEqual([lastBar?.text, lastBar?.tone], ['hookah: 2 problems', 'danger'])
  await worker.deactivate()
})

test('explicitly mapped remote worktree includes only same-host project siblings', async () => {
  const customMain = { id: 'c-1', kind: 'worktree', name: 'main', projectId: 'repo-a', path: REMOTE_MAIN, branch: 'main', hostId: 'ssh:custom-1' }
  const customFix = { id: 'c-2', kind: 'worktree', name: 'fix', projectId: 'repo-a', path: REMOTE_FIX, branch: 'fix', hostId: 'ssh:custom-1' }
  const table = remoteTable('dev@custom.internal', [{ path: REMOTE_MAIN }, { path: REMOTE_FIX }])
  table.set('orca host list --json', okResult(JSON.stringify({ ok: true, result: { hosts: [] } })))
  const { worker } = await mountRemoteWorker({
    table, settings: { remoteHosts: 'ssh:custom-1=dev@custom.internal' },
    workspaces: [customMain, customFix, SSH_MAIN_WS, OTHER_HOST_WS], readContext: workspaceCtx('c-1')
  })

  const answer = await worker.request('hookah.list')

  assert.deepEqual(answer.worktrees.map((w) => [w.workspaceId, w.hostLabel]),
    [['c-1', 'SSH: dev@custom.internal'], ['c-2', 'SSH: dev@custom.internal']])
  await worker.deactivate()
})

test('paired environment worktree absent from workspace.list resolves via orca environment and SSH', async () => {
  const table = remoteTable('strana-immers', [
    { path: REMOTE_MAIN, standing: 'pass', changedIndex: 5, overallIndex: 11 },
    { path: REMOTE_FIX, standing: 'pass', changedIndex: 0 }
  ], [['orca worktree list --environment strana-immers --json', okResult(ENV_LIST_JSON)]])
  const { worker } = await mountRemoteWorker({ table, workspaces: [LOCAL_WS], readContext: workspaceCtx(`repo-a::${REMOTE_MAIN}`) })

  const answer = await worker.request('hookah.list')

  assert.deepEqual([answer.error, answer.focusedWorkspaceId, answer.worktrees[0].hostLabel, answer.worktrees[0].slop.overall?.index],
    [null, `repo-a::${REMOTE_MAIN}`, 'Remote: strana-immers', 11])
  assert.deepEqual(answer.worktrees.map((w) => w.workspaceId), [`repo-a::${REMOTE_MAIN}`, `repo-a::${REMOTE_FIX}`])
  await worker.deactivate()
})

test('default wslDistro miss still resolves a matching paired remote environment by exact ID', async () => {
  const wslListKey = ['wsl.exe', '-d', 'Ubuntu', '--exec', 'sh', '-lc', WSL_SH, '_', 'orca', 'worktree', 'list', '--json'].join(' ')
  const table = remoteTable('strana-immers', [{ path: REMOTE_MAIN, standing: 'pass' }, { path: REMOTE_FIX }], [
    [wslListKey, okResult(JSON.stringify({ ok: true, result: { worktrees: [] } }))],
    ['orca worktree list --environment strana-immers --json', okResult(ENV_LIST_JSON)]
  ])
  const { worker } = await mountRemoteWorker({
    table, settings: { wslDistro: 'Ubuntu' }, workspaces: [LOCAL_WS], readContext: workspaceCtx(`repo-a::${REMOTE_MAIN}`)
  })

  const answer = await worker.request('hookah.list')

  assert.deepEqual([answer.error, answer.focusedWorkspaceId, answer.worktrees[0].hostLabel],
    [null, `repo-a::${REMOTE_MAIN}`, 'Remote: strana-immers'])
  await worker.deactivate()
})

test('remote hookah client enforces verifyRoot and rejects mismatched status root', async () => {
  const table = remoteTable('strana-immers', [
    { path: REMOTE_MAIN, reportedRoot: '/srv/other-repo', standing: 'fail', problems: 5, lines: ['x.ts:1: wrong'], changedIndex: 50, overallIndex: 60 }
  ])
  const { worker } = await mountRemoteWorker({ table, readContext: workspaceCtx('rem-1') })

  const answer = await worker.request('hookah.list')

  assert.match(String(answer.worktrees[0].statusError), /root mismatch/)
  assert.deepEqual([answer.worktrees[0].overall, answer.worktrees[0].slop], [null, { overall: null, changed: null }])
  await worker.deactivate()
})

test('switching focus between local and remote SSH emits focusChanged and isolates state', async () => {
  let current = workspaceCtx('rem-1')
  const table = remoteTable('strana-immers', [{ path: REMOTE_MAIN, standing: 'fail', problems: 1 }, { path: REMOTE_FIX }], localEntries(LOCAL_PATH, 'pass', 0, 2))
  const { worker } = await mountRemoteWorker({ table, readContext: () => current })
  await worker.emit('workspace.changed', { context: current })
  await tick()
  const postsBefore = worker.posts.length

  current = workspaceCtx('local-1', 'main', 'local-app')
  await worker.emit('workspace.changed', { context: current })
  const localList = await worker.request('hookah.list')

  assert.deepEqual(worker.posts.slice(postsBefore).map(({ event, payload }) => ({ event, payload })),
    [{ event: 'hookah.changed', payload: { workspaceId: null, focusChanged: true } }])
  assert.deepEqual([localList.focusedWorkspaceId, localList.worktrees[0].hostLabel, localList.worktrees[0].overall], ['local-1', null, 'pass'])
  await worker.deactivate()
})

test('pending SSH status bar scan never blocks a local focus status bar update', async () => {
  let current = workspaceCtx('rem-1')
  let finishSsh!: (result: ExecResult) => void
  const slowSsh = new Promise<ExecResult>((resolve) => { finishSsh = resolve })
  const table = new Map<string, ExecResult | Promise<ExecResult>>([
    ['orca host list --json', okResult(HOSTS_JSON)],
    [VERSION_KEY, slowSsh],
    ...localEntries(LOCAL_PATH, 'pass', 0, 2)
  ])
  const { worker, host } = await mountRemoteWorker({ table, readContext: () => current })

  current = workspaceCtx('local-1', 'main', 'local-app')
  await worker.emit('workspace.changed', { context: current })
  await tick()
  const localBar = (host.callsOf('statusBar.update') as { text?: string; tooltip?: string }[]).at(-1)
  finishSsh({ code: 255, stdout: '', stderr: 'timed out\n', failed: null })
  await tick()
  const finalBar = (host.callsOf('statusBar.update') as { text?: string; tooltip?: string }[]).at(-1)

  assert.equal(localBar?.text, 'hookah: ok')
  assert.match(String(localBar?.tooltip), /local-app/)
  assert.equal(finalBar?.text, 'hookah: ok')
  await worker.deactivate()
})

test('disconnected SSH host makes zero SSH calls even when explicitly mapped in remoteHosts', async () => {
  const table = new Map<string, ExecResult>([['orca host list --json', okResult(HOSTS_JSON)]])
  const { worker, host, calls } = await mountRemoteWorker({
    table, settings: { remoteHosts: `${OFFLINE_HOST_ID}=ops@offline.internal` }, readContext: workspaceCtx('off-1', 'main', 'offline-wt')
  })

  const answer = await worker.request('hookah.list')
  const lastBar = (host.callsOf('statusBar.update') as { text?: string; tooltip?: string }[]).at(-1)

  assert.equal(answer.focusedWorkspaceId, null)
  assert.equal(answer.unsupportedWorkspace?.hostId, OFFLINE_HOST_ID)
  assert.match(String(answer.unsupportedWorkspace?.reason), /offline-box is disconnected/)
  assert.equal(lastBar?.text, 'hookah: remote')
  assert.equal(calls.some((call) => call.startsWith('ssh ')), false)
  await worker.deactivate()
})

test('host discovery failure surfaces discovery error in hookah.list and hookah.status alongside local rows', async () => {
  const table = new Map<string, ExecResult>([
    ['orca host list --json', { code: 1, stdout: '', stderr: 'daemon offline\n', failed: null }],
    ...localEntries(LOCAL_PATH, 'pass', 0, 2)
  ])
  const { worker } = await mountRemoteWorker({ table, readContext: workspaceCtx('rem-1') })

  const list = await worker.request('hookah.list')
  const report = String(await worker.command('hookah.status'))

  assert.match(String(list.unsupportedWorkspace?.reason), /Could not query Orca hosts: daemon offline/)
  assert.match(report, /^\* main \(main\): Status unavailable \(Could not query Orca hosts: daemon offline\)/m)
  assert.match(report, /^local-app \(main\): Passed, diff 1f, slop 2\/100/m)
  await worker.deactivate()
})

test('mid-session SSH transport failure invalidates warm binary and skips SSH on next list', async () => {
  const table = remoteTable('strana-immers', [{ path: REMOTE_MAIN }, { path: REMOTE_FIX }])
  const { worker, calls } = await mountRemoteWorker({ table, readContext: workspaceCtx('rem-1') })
  replaceSshResponses(table, { code: 255, stdout: '', stderr: 'Connection reset by peer\n', failed: null })
  calls.length = 0

  const first = await worker.request('hookah.list')
  const sshCountAfterDrop = calls.filter((call) => call.startsWith('ssh ')).length
  const second = await worker.request('hookah.list')
  const sshCountAfterSecond = calls.filter((call) => call.startsWith('ssh ')).length

  assert.match(String(first.unsupportedWorkspace?.reason), /cannot reach SSH host strana-immers: Connection reset by peer/)
  assert.equal(second.unsupportedWorkspace?.reason, first.unsupportedWorkspace?.reason)
  assert.equal(sshCountAfterSecond, sshCountAfterDrop)
  await worker.deactivate()
})

test('in-flight probe failure on old target after remoteHosts change does not poison new target', async () => {
  let finishOld!: (result: ExecResult) => void
  const oldPending = new Promise<ExecResult>((resolve) => { finishOld = resolve })
  const table = remoteTable('dev@good.internal', [{ path: REMOTE_MAIN, standing: 'pass' }, { path: REMOTE_FIX }], [
    [sshKey('dev@bad.internal', '/', 'hookah', '--version'), oldPending]
  ])
  const { worker } = await mountRemoteWorker({
    table, settings: { remoteHosts: `${SSH_HOST_ID}=dev@bad.internal` }, readContext: workspaceCtx('rem-1')
  })

  await worker.request('hookah.settings.set', { remoteHosts: `${SSH_HOST_ID}=dev@good.internal` })
  finishOld({ code: 255, stdout: '', stderr: 'Connection timed out\n', failed: null })
  await tick()
  const answer = await worker.request('hookah.list')

  assert.deepEqual([answer.unsupportedWorkspace, answer.focusedWorkspaceId, answer.worktrees[0].hostLabel],
    [null, 'rem-1', 'SSH: dev@good.internal'])
  await worker.deactivate()
})

test('hookah.settings.set clears warm negative HostCache and recovers remote access', async () => {
  const { worker, restoreBinary } = await mountMissingRemoteHookah()

  const failed = await worker.request('hookah.list')
  restoreBinary()
  await worker.request('hookah.settings.set', { checkTimeoutSeconds: 120 })
  const recovered = await worker.request('hookah.list')

  assert.equal(failed.focusedWorkspaceId, null)
  assert.deepEqual([recovered.focusedWorkspaceId, recovered.unsupportedWorkspace, recovered.worktrees[0].overall], ['rem-1', null, 'pass'])
  await worker.deactivate()
})

test('native orca.settings.onDidChange clears warm negative HostCache and recovers remote access', async () => {
  const { worker, writeSetting, restoreBinary } = await mountMissingRemoteHookah()

  const failed = await worker.request('hookah.list')
  restoreBinary()
  await writeSetting('checkTimeoutSeconds', 180)
  const recovered = await worker.request('hookah.list')

  assert.equal(failed.focusedWorkspaceId, null)
  assert.deepEqual([recovered.focusedWorkspaceId, recovered.unsupportedWorkspace, recovered.worktrees[0].overall], ['rem-1', null, 'pass'])
  await worker.deactivate()
})

test('manual refresh clears negative remote cache and recovers when remote hookah becomes available', async () => {
  const { worker, restoreBinary } = await mountMissingRemoteHookah()

  const failed = await worker.request('hookah.list')
  restoreBinary()
  const recovered = await worker.request('hookah.list', { refresh: true })

  assert.equal(failed.focusedWorkspaceId, null)
  assert.deepEqual([recovered.focusedWorkspaceId, recovered.unsupportedWorkspace, recovered.worktrees[0].overall], ['rem-1', null, 'pass'])
  await worker.deactivate()
})

test('hookah.status reports healthy local worktree even when remote SSH probe fails', async () => {
  const table = new Map<string, ExecResult>([
    ['orca host list --json', okResult(HOSTS_JSON)],
    [sshKey('strana-immers', '/', 'hookah', '--version'), { code: 255, stdout: '', stderr: 'Connection timed out\n', failed: null }],
    ...localEntries(LOCAL_PATH, 'pass', 0, 2)
  ])
  const { worker } = await mountRemoteWorker({ table, readContext: workspaceCtx('rem-1') })

  const report = String(await worker.command('hookah.status'))

  assert.match(report, /^\* main \(main\): Status unavailable \(cannot reach SSH host strana-immers: Connection timed out/m)
  assert.match(report, /^local-app \(main\): Passed, diff 1f, slop 2\/100/m)
  await worker.deactivate()
})

test('hookah.inspect reads a verified remote SSH sibling over SSH', async () => {
  const table = remoteTable('strana-immers', [{ path: REMOTE_MAIN }, { path: REMOTE_FIX, standing: 'pass', overallIndex: 15 }])
  const { worker } = await mountRemoteWorker({ table, readContext: workspaceCtx('rem-1') })

  const inspected = await worker.request('hookah.inspect', { workspaceId: 'rem-2' })

  assert.deepEqual([inspected.error, inspected.worktree?.workspaceId, inspected.worktree?.slop.overall?.index], [null, 'rem-2', 15])
  await worker.deactivate()
})

test('hookah.check panel request runs hookah check over SSH for a verified remote worktree', async () => {
  const { worker, calls } = await mountActionRemote([[CHECK_MAIN_KEY, okResult('PASS .\n')]])

  const checked = await worker.request('hookah.check', { workspaceId: 'rem-1' })
  await tick()

  assert.deepEqual(checked, { started: true, error: null })
  assert.equal(calls.includes(CHECK_MAIN_KEY), true)
  await worker.deactivate()
})

test('hookah.setup panel request installs missing project hooks over SSH', async () => {
  const { worker, calls } = await mountActionRemote([[SETUP_MAIN_KEY, okResult('wrote .claude/settings.json\n')]], CLAUDE_MISSING)

  const setup = await worker.request('hookah.setup', { workspaceId: 'rem-1' })

  assert.equal(setup.ok, true)
  assert.equal(calls.includes(SETUP_MAIN_KEY), true)
  await worker.deactivate()
})

test('hookah.check palette command runs hookah check over SSH for focused remote worktree', async () => {
  const { worker, calls } = await mountActionRemote([[CHECK_MAIN_KEY, okResult('PASS .\n')]])

  const message = String(await worker.command('hookah.check'))
  await tick()

  assert.match(message, /checking main/)
  assert.equal(calls.includes(CHECK_MAIN_KEY), true)
  await worker.deactivate()
})

test('hookah.setup palette command installs missing project hooks over SSH for focused remote worktree', async () => {
  const { worker, calls } = await mountActionRemote([[SETUP_MAIN_KEY, okResult('wrote .claude/settings.json\n')]], CLAUDE_MISSING)

  const message = String(await worker.command('hookah.setup'))

  assert.match(message, /claude: wrote its project config in main/)
  assert.equal(calls.includes(SETUP_MAIN_KEY), true)
  await worker.deactivate()
})

test('agent.launch.before in auto mode makes zero SSH calls on remote worktrees', async () => {
  const table = remoteTable('strana-immers', [{ path: REMOTE_MAIN, setupDetect: CLAUDE_MISSING }, { path: REMOTE_FIX }])
  const { worker, calls } = await mountRemoteWorker({ table, settings: { setup: 'auto' }, readContext: workspaceCtx('rem-1') })
  calls.length = 0
  const event = { agent: 'claude', workspaceId: 'rem-1', workspaceKind: 'worktree' as const, command: 'claude', env: {} }

  const decision = await worker.hooks.fire('agent.launch.before', event)

  assert.deepEqual(decision, { kind: 'continue', event })
  assert.deepEqual(calls, [])
  await worker.deactivate()
})

test('hookah.settings.set rejects invalid remoteHosts without saving', async () => {
  const table = new Map<string, ExecResult>(localEntries(LOCAL_PATH))
  const { worker } = await mountRemoteWorker({ table, readContext: workspaceCtx('local-1', 'main', 'local-app') })

  const rejected = await worker.request('hookah.settings.set', { remoteHosts: 'ssh:box=-bad' })

  assert.match(String(rejected.error), /Invalid SSH target/)
  assert.equal(rejected.settings.remoteHosts, '')
  await worker.deactivate()
})

test('hookah.settings.set saves trimmed valid remoteHosts mappings', async () => {
  const table = new Map<string, ExecResult>(localEntries(LOCAL_PATH))
  const { worker } = await mountRemoteWorker({ table, readContext: workspaceCtx('local-1', 'main', 'local-app') })

  const saved = await worker.request('hookah.settings.set', { remoteHosts: '  ssh:box=dev@box.internal  ' })

  assert.equal(saved.error, null)
  assert.equal(saved.settings.remoteHosts, 'ssh:box=dev@box.internal')
  await worker.deactivate()
})
