// Mounted worker integration tests for remote SSH hosts and paired Orca environments.
import { assert, test } from 'orca/testing'
import type { ExecResult } from '../../src/hookah'
import {
  hookahStubEntries, keyedExec, localHookahEntries, mountHookahWorker, nativeEvidence, okResult, slopDocument, sshKey, statusJson, tick,
  workspaceCtx, type TestContext, type WorktreeStub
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
const RUNTIME_WS = { id: 'rt-1', kind: 'worktree', name: 'rt', projectId: 'repo-r', path: '/srv/rt', branch: 'main', hostId: 'runtime:other' }
const CLAUDE_MISSING = 'claude: installed (binary /usr/bin/claude); project: not configured; user: not configured\n'
const WSL_SH = 'PATH="$HOME/.local/bin:$PATH"; exec "$@"'
const WSL_LIST_KEY = ['wsl.exe', '-d', 'Ubuntu', '--exec', 'sh', '-lc', WSL_SH, '_', 'orca', 'worktree', 'list', '--json'].join(' ')
const EMPTY_WSL_JSON = JSON.stringify({ ok: true, result: { worktrees: [] } })
const EMPTY_HOSTS_JSON = JSON.stringify({ ok: true, result: { hosts: [] } })
const DAEMON_OFFLINE: ExecResult = { code: 1, stdout: '', stderr: 'daemon offline\n', failed: null }

const hostsJson = (hosts: unknown[]) => JSON.stringify({ ok: true, result: { hosts } })
const SSH_ONLINE_HOST = { kind: 'ssh', name: 'strana-immers', id: 'ssh-1792757253897-nn6cdx', selector: '--host ssh:ssh-1792757253897-nn6cdx', connected: true, connectionStatus: 'connected' }
const SSH_OFFLINE_HOST = { kind: 'ssh', name: 'offline-box', id: 'ssh-offline-1', selector: '--host ssh:ssh-offline-1', connected: false, connectionStatus: 'disconnected' }
const ENV_ONLINE_HOST = { kind: 'environment', name: 'strana-immers', id: 'env-1', platform: 'linux', selector: '--environment strana-immers' }
const ENV_OFFLINE_HOST = { kind: 'environment', name: 'offline-box', id: 'env-offline-1', platform: 'linux', selector: '--environment offline-box' }
const HOSTS_JSON = hostsJson([SSH_ONLINE_HOST, SSH_OFFLINE_HOST, ENV_ONLINE_HOST])
const OFFLINE_ENV_HOSTS_JSON = hostsJson([SSH_OFFLINE_HOST, ENV_OFFLINE_HOST])
const ENV_LIST_JSON = JSON.stringify({
  ok: true,
  result: { worktrees: [
    { id: `repo-a::${REMOTE_MAIN}`, repoId: 'repo-a', displayName: 'main', branch: 'refs/heads/main', path: REMOTE_MAIN, hostId: 'local' },
    { id: `repo-a::${REMOTE_FIX}`, repoId: 'repo-a', displayName: 'fix', branch: 'refs/heads/fix', path: REMOTE_FIX, hostId: 'local' }
  ] }
})

const CHECK_MAIN_KEY = sshKey('strana-immers', REMOTE_MAIN, 'hookah', 'check', '--changed', '--root', REMOTE_MAIN)
const SETUP_MAIN_KEY = sshKey('strana-immers', REMOTE_MAIN, 'hookah', 'setup', 'claude', '--scope', 'project')
const VERSION_KEY = sshKey('strana-immers', '/', 'hookah', '--version')
const STATUS_MAIN_KEY = sshKey('strana-immers', REMOTE_MAIN, 'hookah', 'status', '--json', '--root', REMOTE_MAIN)

function remoteTable(target: string, stubs: WorktreeStub[], extra: [string, ExecResult | Promise<ExecResult>][] = []) {
  const keyFor = (cwd: string, file: string, ...args: string[]) => sshKey(target, cwd, file, ...args)
  return new Map<string, ExecResult | Promise<ExecResult>>([
    ['orca host list --json', okResult(HOSTS_JSON)],
    [sshKey(target, '/', 'hookah', '--version'), okResult('hookah 0.7.2\n')],
    ...stubs.flatMap((stub) => hookahStubEntries(keyFor, stub)),
    ...extra
  ])
}

async function mountRemoteWorker(options: {
  table: Map<string, ExecResult | Promise<ExecResult>>; readContext: TestContext | (() => TestContext)
  workspaces?: unknown[]; settings?: Record<string, string | number>
}) {
  const calls: string[] = []
  const mounted = await mountHookahWorker({
    exec: keyedExec(options.table, calls),
    listing: { workspaces: options.workspaces ?? [LOCAL_WS, SSH_MAIN_WS, SSH_FIX_WS, OTHER_HOST_WS, OFFLINE_WS], truncated: false },
    readContext: options.readContext, settings: options.settings
  })
  return { ...mounted, calls }
}

async function listOnce(options: Parameters<typeof mountRemoteWorker>[0]) {
  const { worker, host, calls } = await mountRemoteWorker(options)
  const answer = await worker.request('hookah.list')
  await worker.deactivate()
  return { answer, host, calls }
}

async function listAfterSshDrop(failure: ExecResult) {
  const table = remoteTable('strana-immers', [{ path: REMOTE_MAIN }, { path: REMOTE_FIX }])
  const { worker, calls } = await mountRemoteWorker({ table, readContext: workspaceCtx('rem-1') })
  ;[...table.keys()].filter((key) => key.startsWith('ssh ')).forEach((key) => table.set(key, failure))
  calls.length = 0
  const first = await worker.request('hookah.list')
  const sshCountAfterDrop = calls.filter((call) => call.startsWith('ssh ')).length
  const second = await worker.request('hookah.list')
  const sshCountAfterSecond = calls.filter((call) => call.startsWith('ssh ')).length
  await worker.deactivate()
  return { first, second, sshCountAfterDrop, sshCountAfterSecond }
}

async function listAfterMissingRecovery(
  recover: (mounted: Awaited<ReturnType<typeof mountRemoteWorker>>) => Promise<unknown>,
  listInput?: { refresh?: boolean }
) {
  const table = remoteTable('strana-immers', [{ path: REMOTE_MAIN, standing: 'pass', changedDebt: 1 }, { path: REMOTE_FIX }])
  table.set(VERSION_KEY, { code: 127, stdout: '', stderr: 'not found\n', failed: null })
  const mounted = await mountRemoteWorker({ table, readContext: workspaceCtx('rem-1') })
  const failed = await mounted.worker.request('hookah.list')
  table.set(VERSION_KEY, okResult('hookah 0.7.2\n'))
  await recover(mounted)
  const recovered = await mounted.worker.request('hookah.list', listInput)
  await mounted.worker.deactivate()
  return { failed, recovered }
}

async function mountActionRemote(extra: [string, ExecResult][], setupDetect = '') {
  const table = remoteTable('strana-immers', [{ path: REMOTE_MAIN, setupDetect, extra }, { path: REMOTE_FIX }])
  const mounted = await mountRemoteWorker({ table, readContext: workspaceCtx('rem-1') })
  mounted.calls.length = 0
  return mounted
}

async function switchToLocalWhileRemotePending(
  table: Map<string, ExecResult | Promise<ExecResult>>, pendingKey: string, resolution: ExecResult
) {
  let current = workspaceCtx('rem-1')
  let finishPending!: (result: ExecResult) => void
  table.set(pendingKey, new Promise<ExecResult>((resolve) => { finishPending = resolve }))
  const { worker, host } = await mountRemoteWorker({ table, readContext: () => current })
  current = workspaceCtx('local-1', 'main', 'local-app')
  await worker.emit('workspace.changed', { context: current })
  await tick()
  const localBar = (host.callsOf('statusBar.update') as { text?: string; tooltip?: string }[]).at(-1)
  finishPending(resolution)
  await tick()
  const finalBar = (host.callsOf('statusBar.update') as { text?: string; tooltip?: string }[]).at(-1)
  await worker.deactivate()
  return { localBar, finalBar }
}

test('focused SSH worktree loads status, slop, siblings, SSH badge, and real status bar standing', async () => {
  const table = remoteTable('strana-immers', [
    { path: REMOTE_MAIN, standing: 'fail', problems: 2, lines: ['src/app.ts:4: boom'], changedDebt: 14, overallDebt: 31 },
    { path: REMOTE_FIX, standing: 'pass', changedDebt: 3 }
  ])
  const { answer, host } = await listOnce({ table, readContext: workspaceCtx('rem-1') })
  const lastBar = (host.callsOf('statusBar.update') as { text?: string; tone?: string; tooltip?: string }[]).at(-1)

  assert.deepEqual([answer.error, answer.unsupportedWorkspace, answer.focusedWorkspaceId, nativeEvidence(answer.worktrees[0].slop.overall).summary.structuralExcess], [null, null, 'rem-1', 31])
  assert.deepEqual(answer.worktrees.map((w) => [w.workspaceId, w.hostLabel, w.overall, w.problems]),
    [['rem-1', 'SSH: strana-immers', 'fail', 2], ['rem-2', 'SSH: strana-immers', 'pass', 0]])
  assert.deepEqual([lastBar?.text, lastBar?.tone], ['hookah: 2 problems', 'danger'])
  assert.match(String(lastBar?.tooltip), /diff 1f 14 debt/)
  assert.equal(String(lastBar?.tooltip).includes('/100'), false)
})

test('an older SSH binary keeps its labeled v1 index in the status tooltip and command', async () => {
  const legacy = { v: 1, root: REMOTE_MAIN, index: 37, files: [] }
  const table = remoteTable('strana-immers', [{ path: REMOTE_MAIN }, { path: REMOTE_FIX }], [
    [sshKey('strana-immers', REMOTE_MAIN, 'hookah', 'slop', '--json', '--root', REMOTE_MAIN), okResult(JSON.stringify(legacy))],
    [sshKey('strana-immers', REMOTE_MAIN, 'hookah', 'slop', '--changed', '--json', '--root', REMOTE_MAIN), okResult(JSON.stringify(legacy))]
  ])
  const { worker, host } = await mountRemoteWorker({ table, readContext: workspaceCtx('rem-1') })
  const answer = await worker.request('hookah.list')
  const report = String(await worker.command('hookah.status'))
  const lastBar = host.callsOf('statusBar.update').at(-1) as { tooltip?: string }

  assert.deepEqual(answer.worktrees[0].slop.changed, { version: 1, legacy: true, index: 37, partial: false, filesCount: 0 })
  assert.match(String(lastBar.tooltip), /37\/100 \(v1\)/)
  assert.match(report, /37\/100 \(v1\)/)
  await worker.deactivate()
})

test('unknown SSH evidence schemas leave check status available', async () => {
  const native = slopDocument(REMOTE_MAIN, 12)
  const table = remoteTable('strana-immers', [{ path: REMOTE_MAIN }, { path: REMOTE_FIX }], [
    [sshKey('strana-immers', REMOTE_MAIN, 'hookah', 'slop', '--json', '--root', REMOTE_MAIN),
      okResult(JSON.stringify({ ...native, schema_version: '3.0.0-evidence' }))],
    [sshKey('strana-immers', REMOTE_MAIN, 'hookah', 'slop', '--changed', '--json', '--root', REMOTE_MAIN),
      okResult(JSON.stringify({ ...native, v: 99, index: 12 }))]
  ])
  const { answer } = await listOnce({ table, readContext: workspaceCtx('rem-1') })

  assert.equal(answer.error, null)
  assert.equal(answer.worktrees[0].overall, 'pass')
  assert.deepEqual(answer.worktrees[0].slop, { overall: null, changed: null })
})

test('explicitly mapped remote worktree includes only same-host project siblings', async () => {
  const customMain = { id: 'c-1', kind: 'worktree', name: 'main', projectId: 'repo-a', path: REMOTE_MAIN, branch: 'main', hostId: 'ssh:custom-1' }
  const customFix = { id: 'c-2', kind: 'worktree', name: 'fix', projectId: 'repo-a', path: REMOTE_FIX, branch: 'fix', hostId: 'ssh:custom-1' }
  const table = remoteTable('dev@custom.internal', [{ path: REMOTE_MAIN }, { path: REMOTE_FIX }])
  table.set('orca host list --json', okResult(EMPTY_HOSTS_JSON))

  const { answer } = await listOnce({
    table, settings: { remoteHosts: 'ssh:custom-1=dev@custom.internal' },
    workspaces: [customMain, customFix, SSH_MAIN_WS, OTHER_HOST_WS], readContext: workspaceCtx('c-1')
  })

  assert.deepEqual(answer.worktrees.map((w) => [w.workspaceId, w.hostLabel]),
    [['c-1', 'SSH: dev@custom.internal'], ['c-2', 'SSH: dev@custom.internal']])
})

test('paired environment worktree absent from workspace.list resolves via orca environment and SSH', async () => {
  const table = remoteTable('strana-immers', [
    { path: REMOTE_MAIN, standing: 'pass', changedDebt: 5, overallDebt: 11 }, { path: REMOTE_FIX, standing: 'pass', changedDebt: 0 }
  ], [['orca worktree list --environment strana-immers --json', okResult(ENV_LIST_JSON)]])

  const { answer } = await listOnce({ table, workspaces: [LOCAL_WS], readContext: workspaceCtx(`repo-a::${REMOTE_MAIN}`) })

  assert.deepEqual([answer.error, answer.focusedWorkspaceId, answer.worktrees[0].hostLabel, nativeEvidence(answer.worktrees[0].slop.overall).summary.structuralExcess],
    [null, `repo-a::${REMOTE_MAIN}`, 'Remote: strana-immers', 11])
  assert.deepEqual(answer.worktrees.map((w) => w.workspaceId), [`repo-a::${REMOTE_MAIN}`, `repo-a::${REMOTE_FIX}`])
})

test('default wslDistro miss still resolves a matching paired remote environment by exact ID', async () => {
  const table = remoteTable('strana-immers', [{ path: REMOTE_MAIN, standing: 'pass' }, { path: REMOTE_FIX }], [
    [WSL_LIST_KEY, okResult(EMPTY_WSL_JSON)], ['orca worktree list --environment strana-immers --json', okResult(ENV_LIST_JSON)]
  ])
  const { answer } = await listOnce({ table, settings: { wslDistro: 'Ubuntu' }, workspaces: [LOCAL_WS], readContext: workspaceCtx(`repo-a::${REMOTE_MAIN}`) })

  assert.deepEqual([answer.error, answer.focusedWorkspaceId, answer.worktrees[0].hostLabel], [null, `repo-a::${REMOTE_MAIN}`, 'Remote: strana-immers'])
})

test('absent workspace ID preserves orca host list daemon failure without wslDistro', async () => {
  const { answer } = await listOnce({ table: new Map([['orca host list --json', DAEMON_OFFLINE]]), workspaces: [LOCAL_WS], readContext: workspaceCtx(`repo-a::${REMOTE_MAIN}`) })

  assert.equal(answer.focusedWorkspaceId, null)
  assert.match(String(answer.unsupportedWorkspace?.reason), /Could not query Orca hosts: daemon offline/)
})

test('absent workspace ID with default wslDistro miss preserves both WSL advice and host discovery error', async () => {
  const table = new Map<string, ExecResult>([[WSL_LIST_KEY, okResult(EMPTY_WSL_JSON)], ['orca host list --json', DAEMON_OFFLINE]])
  const { answer } = await listOnce({ table, settings: { wslDistro: 'Ubuntu' }, workspaces: [LOCAL_WS], readContext: workspaceCtx(`repo-a::${REMOTE_MAIN}`) })

  assert.equal(answer.focusedWorkspaceId, null)
  assert.match(String(answer.unsupportedWorkspace?.reason), /not found in WSL distribution Ubuntu/)
  assert.match(String(answer.unsupportedWorkspace?.reason), /Remote host discovery also failed: Could not query Orca hosts: daemon offline/)
})

test('remote row with default wslDistro miss combines WSL advice and host discovery failure', async () => {
  const table = new Map<string, ExecResult>([[WSL_LIST_KEY, okResult(EMPTY_WSL_JSON)], ['orca host list --json', DAEMON_OFFLINE]])
  const { answer } = await listOnce({ table, settings: { wslDistro: 'Ubuntu' }, workspaces: [LOCAL_WS, RUNTIME_WS], readContext: workspaceCtx('rt-1') })

  assert.equal(answer.focusedWorkspaceId, null)
  assert.match(String(answer.unsupportedWorkspace?.reason), /not found in WSL distribution Ubuntu/)
  assert.match(String(answer.unsupportedWorkspace?.reason), /Remote host discovery also failed: Could not query Orca hosts: daemon offline/)
})

test('remote row with default wslDistro miss returns WSL-only advice when host discovery succeeds empty', async () => {
  const table = new Map<string, ExecResult>([[WSL_LIST_KEY, okResult(EMPTY_WSL_JSON)], ['orca host list --json', okResult(EMPTY_HOSTS_JSON)]])
  const { answer } = await listOnce({ table, settings: { wslDistro: 'Ubuntu' }, workspaces: [LOCAL_WS, RUNTIME_WS], readContext: workspaceCtx('rt-1') })

  assert.equal(answer.focusedWorkspaceId, null)
  assert.match(String(answer.unsupportedWorkspace?.reason), /not found in WSL distribution Ubuntu/)
  assert.equal(String(answer.unsupportedWorkspace?.reason).includes('Remote host discovery also failed'), false)
})

test('remote hookah client enforces verifyRoot and rejects mismatched status root', async () => {
  const table = remoteTable('strana-immers', [
    { path: REMOTE_MAIN, reportedRoot: '/srv/other-repo', standing: 'fail', problems: 5, lines: ['x.ts:1: wrong'], changedDebt: 50, overallDebt: 60 }
  ])

  const { answer } = await listOnce({ table, readContext: workspaceCtx('rem-1') })

  assert.match(String(answer.worktrees[0].statusError), /root mismatch/)
  assert.deepEqual([answer.worktrees[0].overall, answer.worktrees[0].slop], [null, { overall: null, changed: null }])
})

test('switching focus between local and remote SSH emits focusChanged and isolates state', async () => {
  let current = workspaceCtx('rem-1')
  const table = remoteTable('strana-immers', [{ path: REMOTE_MAIN, standing: 'fail', problems: 1 }, { path: REMOTE_FIX }], localHookahEntries(LOCAL_PATH, 'pass', 0, 2))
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
  const table = new Map<string, ExecResult | Promise<ExecResult>>([
    ['orca host list --json', okResult(HOSTS_JSON)], ...localHookahEntries(LOCAL_PATH, 'pass', 0, 2)
  ])

  const { localBar, finalBar } = await switchToLocalWhileRemotePending(
    table, VERSION_KEY, { code: 255, stdout: '', stderr: 'timed out\n', failed: null }
  )

  assert.equal(localBar?.text, 'hookah: ok')
  assert.match(String(localBar?.tooltip), /local-app/)
  assert.equal(finalBar?.text, 'hookah: ok')
})

test('late successful remote status completion after focus switches to local does not overwrite local status bar', async () => {
  const table = remoteTable('strana-immers', [{ path: REMOTE_MAIN }, { path: REMOTE_FIX }], localHookahEntries(LOCAL_PATH, 'pass', 0, 2))

  const { finalBar } = await switchToLocalWhileRemotePending(
    table, STATUS_MAIN_KEY, okResult(statusJson(REMOTE_MAIN, 'fail', 2, ['src/app.ts:4: boom']))
  )

  assert.equal(finalBar?.text, 'hookah: ok')
  assert.match(String(finalBar?.tooltip), /local-app/)
})

test('explicit remoteHosts mapping to an offline paired environment makes zero SSH calls and returns disconnected diagnostic', async () => {
  const table = new Map<string, ExecResult>([
    ['orca host list --json', okResult(OFFLINE_ENV_HOSTS_JSON)], ['orca worktree list --environment offline-box --json', okResult(ENV_LIST_JSON)]
  ])
  const { answer, calls } = await listOnce({
    table, settings: { remoteHosts: 'env-offline-1=ops@offline.internal, offline-box=ops@offline.internal' },
    workspaces: [LOCAL_WS], readContext: workspaceCtx(`repo-a::${REMOTE_MAIN}`)
  })

  assert.equal(answer.focusedWorkspaceId, null)
  assert.match(String(answer.unsupportedWorkspace?.reason), /Remote host offline-box is disconnected/)
  assert.equal(calls.some((call) => call.startsWith('ssh ')), false)
})

test('disconnected SSH host makes zero SSH calls even when explicitly mapped in remoteHosts', async () => {
  const { answer, host, calls } = await listOnce({
    table: new Map([['orca host list --json', okResult(HOSTS_JSON)]]),
    settings: { remoteHosts: `${OFFLINE_HOST_ID}=ops@offline.internal` }, readContext: workspaceCtx('off-1', 'main', 'offline-wt')
  })
  const lastBar = (host.callsOf('statusBar.update') as { text?: string }[]).at(-1)

  assert.deepEqual([answer.focusedWorkspaceId, answer.unsupportedWorkspace?.hostId, lastBar?.text], [null, OFFLINE_HOST_ID, 'hookah: remote'])
  assert.match(String(answer.unsupportedWorkspace?.reason), /offline-box is disconnected/)
  assert.equal(calls.some((call) => call.startsWith('ssh ')), false)
})

test('host discovery failure surfaces discovery error in hookah.list and hookah.status alongside local rows', async () => {
  const table = new Map<string, ExecResult>([['orca host list --json', DAEMON_OFFLINE], ...localHookahEntries(LOCAL_PATH, 'pass', 0, 2)])
  const { worker } = await mountRemoteWorker({ table, readContext: workspaceCtx('rem-1') })

  const list = await worker.request('hookah.list')
  const report = String(await worker.command('hookah.status'))

  assert.match(String(list.unsupportedWorkspace?.reason), /Could not query Orca hosts: daemon offline/)
  assert.match(report, /^\* main \(main\): Status unavailable \(Could not query Orca hosts: daemon offline\)/m)
  assert.match(report, /^local-app \(main\): Passed, diff 1f, 2 debt/m)
  await worker.deactivate()
})

test('mid-session SSH transport failure invalidates warm binary and skips SSH on next list', async () => {
  const { first, second, sshCountAfterDrop, sshCountAfterSecond } = await listAfterSshDrop({ code: 255, stdout: '', stderr: 'Connection reset by peer\n', failed: null })

  assert.match(String(first.unsupportedWorkspace?.reason), /cannot reach SSH host strana-immers: Connection reset by peer/)
  assert.deepEqual([second.unsupportedWorkspace?.reason, sshCountAfterSecond], [first.unsupportedWorkspace?.reason, sshCountAfterDrop])
})

test('warm-cache spawn ENOENT invalidates binary, caches transport failure, and returns unsupportedWorkspace', async () => {
  const { first, second, sshCountAfterDrop, sshCountAfterSecond } = await listAfterSshDrop({ code: null, stdout: '', stderr: '', failed: 'spawn ssh ENOENT' })

  assert.equal(first.focusedWorkspaceId, null)
  assert.match(String(first.unsupportedWorkspace?.reason), /cannot reach SSH host strana-immers: spawn ssh ENOENT/)
  assert.deepEqual([second.unsupportedWorkspace?.reason, sshCountAfterSecond], [first.unsupportedWorkspace?.reason, sshCountAfterDrop])
})

test('in-flight probe failure on old target after remoteHosts change does not poison new target', async () => {
  let finishOld!: (result: ExecResult) => void
  const table = remoteTable('dev@good.internal', [{ path: REMOTE_MAIN, standing: 'pass' }, { path: REMOTE_FIX }], [
    [sshKey('dev@bad.internal', '/', 'hookah', '--version'), new Promise<ExecResult>((resolve) => { finishOld = resolve })]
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
  const { failed, recovered } = await listAfterMissingRecovery(({ worker }) =>
    worker.request('hookah.settings.set', { checkTimeoutSeconds: 120 }))

  assert.equal(failed.focusedWorkspaceId, null)
  assert.deepEqual([recovered.focusedWorkspaceId, recovered.unsupportedWorkspace, recovered.worktrees[0].overall], ['rem-1', null, 'pass'])
})

test('native orca.settings.onDidChange clears warm negative HostCache and recovers remote access', async () => {
  const { failed, recovered } = await listAfterMissingRecovery(({ writeSetting }) => writeSetting('checkTimeoutSeconds', 180))

  assert.equal(failed.focusedWorkspaceId, null)
  assert.deepEqual([recovered.focusedWorkspaceId, recovered.unsupportedWorkspace, recovered.worktrees[0].overall], ['rem-1', null, 'pass'])
})

test('manual refresh clears unreachable SSH cache and retries immediately while empty input stays cached', async () => {
  const table = remoteTable('strana-immers', [{ path: REMOTE_MAIN, standing: 'pass', changedDebt: 1 }, { path: REMOTE_FIX }])
  table.set(VERSION_KEY, { code: 255, stdout: '', stderr: 'Connection reset by peer\n', failed: null })
  const { worker, calls } = await mountRemoteWorker({ table, readContext: workspaceCtx('rem-1') })
  const failed = await worker.request('hookah.list')
  table.set(VERSION_KEY, okResult('hookah 0.7.2\n'))
  calls.length = 0

  const cached = await worker.request('hookah.list', {})
  const sshCallsWithoutRefresh = calls.filter((call) => call.startsWith('ssh ')).length
  const recovered = await worker.request('hookah.list', { refresh: true })
  await worker.deactivate()

  assert.match(String(failed.unsupportedWorkspace?.reason), /Connection reset by peer/)
  assert.deepEqual([cached.unsupportedWorkspace?.reason, sshCallsWithoutRefresh], [failed.unsupportedWorkspace?.reason, 0])
  assert.deepEqual([recovered.focusedWorkspaceId, recovered.unsupportedWorkspace, recovered.worktrees[0].overall], ['rem-1', null, 'pass'])
})

test('manual refresh clears cached disconnected host discovery and loads reconnected SSH worktree', async () => {
  const disconnected = { ...SSH_ONLINE_HOST, connected: false, connectionStatus: 'disconnected' }
  const table = remoteTable('strana-immers', [{ path: REMOTE_MAIN, standing: 'pass', changedDebt: 1 }, { path: REMOTE_FIX }])
  table.set('orca host list --json', okResult(hostsJson([disconnected])))
  const { worker, calls } = await mountRemoteWorker({ table, readContext: workspaceCtx('rem-1') })
  const before = await worker.request('hookah.list')
  table.set('orca host list --json', okResult(hostsJson([SSH_ONLINE_HOST])))
  calls.length = 0

  const stillCached = await worker.request('hookah.list', {})
  const refreshed = await worker.request('hookah.list', { refresh: true })
  await worker.deactivate()

  assert.match(String(before.unsupportedWorkspace?.reason), /strana-immers is disconnected/)
  assert.equal(stillCached.unsupportedWorkspace?.reason, before.unsupportedWorkspace?.reason)
  assert.equal(calls.includes('orca host list --json'), true)
  assert.deepEqual([refreshed.focusedWorkspaceId, refreshed.unsupportedWorkspace, refreshed.worktrees[0].overall], ['rem-1', null, 'pass'])
})

test('hookah.status reports healthy local worktree even when remote SSH probe fails', async () => {
  const table = new Map<string, ExecResult>([
    ['orca host list --json', okResult(HOSTS_JSON)],
    [VERSION_KEY, { code: 255, stdout: '', stderr: 'Connection timed out\n', failed: null }],
    ...localHookahEntries(LOCAL_PATH, 'pass', 0, 2)
  ])
  const { worker } = await mountRemoteWorker({ table, readContext: workspaceCtx('rem-1') })

  const report = String(await worker.command('hookah.status'))

  assert.match(report, /^\* main \(main\): Status unavailable \(cannot reach SSH host strana-immers: Connection timed out/m)
  assert.match(report, /^local-app \(main\): Passed, diff 1f, 2 debt/m)
  await worker.deactivate()
})

test('hookah.inspect reads a verified remote SSH sibling over SSH', async () => {
  const table = remoteTable('strana-immers', [{ path: REMOTE_MAIN }, { path: REMOTE_FIX, standing: 'pass', overallDebt: 15 }])
  const { worker } = await mountRemoteWorker({ table, readContext: workspaceCtx('rem-1') })

  const inspected = await worker.request('hookah.inspect', { workspaceId: 'rem-2' })

  assert.deepEqual([inspected.error, inspected.worktree?.workspaceId, nativeEvidence(inspected.worktree?.slop.overall).summary.structuralExcess], [null, 'rem-2', 15])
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
  const { worker } = await mountRemoteWorker({ table: new Map(localHookahEntries(LOCAL_PATH)), readContext: workspaceCtx('local-1', 'main', 'local-app') })

  const rejected = await worker.request('hookah.settings.set', { remoteHosts: 'ssh:box=-bad' })

  assert.match(String(rejected.error), /Invalid SSH target/)
  assert.equal(rejected.settings.remoteHosts, '')
  await worker.deactivate()
})

test('hookah.settings.set saves trimmed valid remoteHosts mappings', async () => {
  const { worker } = await mountRemoteWorker({ table: new Map(localHookahEntries(LOCAL_PATH)), readContext: workspaceCtx('local-1', 'main', 'local-app') })

  const saved = await worker.request('hookah.settings.set', { remoteHosts: '  ssh:box=dev@box.internal  ' })

  assert.equal(saved.error, null)
  assert.equal(saved.settings.remoteHosts, 'ssh:box=dev@box.internal')
  await worker.deactivate()
})
