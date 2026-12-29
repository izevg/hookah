import { assert, mockHost, mountWorker, test } from 'orca/testing'
import type { ExecResult } from '../../src/hookah'
import { hookahClient } from '../../src/hookah'
import { baseStorageKey } from '../../src/branch/worktree'
import { registerBranchRequests } from '../../src/worker/branch'
import { hookahStubEntries, keyedExec, mountHookahWorker, okResult, sshKey, tick, workspaceCtx } from '../fixtures/hookah'
import { mountRemoteWorker, REMOTE_FIX, remoteTable, SSH_MAIN_WS } from '../fixtures/remote'
import { branchDocument, branchFlags, deferred } from './fixture'

const desktop = {
  id: 'w1', projectId: 'repo', kind: 'worktree', name: 'feature', branch: 'feature',
  path: '/worktree/one', hostId: 'local'
}

test('the local branch request loads Orca metadata, persists an override per worktree, and resets it', async () => {
  const sibling = { ...desktop, id: 'w2', path: '/worktree/two' }
  const calls: string[] = []
  const command = (...args: string[]) => args.join(' ')
  const stack = command('hookah', ...branchFlags(desktop.path, 'stack', true))
  const metadata = 'orca worktree list --environment local --repo id:repo --json'
  const table = new Map([
    ...[desktop, sibling].flatMap(({ path }) => hookahStubEntries((_cwd, ...args) => command(...args), { path })),
    ['hookah --version', okResult('hookah 0.9.0')],
    [metadata, okResult(JSON.stringify({ result: { worktrees: [{ ...desktop, baseRef: 'orca-base' }] } }))],
    [command('hookah', ...branchFlags(desktop.path, 'orca-base')), okResult(JSON.stringify(branchDocument(desktop.path, 'orca-base')))],
    [command('hookah', ...branchFlags(desktop.path, 'stack')), okResult(JSON.stringify(branchDocument(desktop.path, 'stack')))],
    [stack, okResult(JSON.stringify(branchDocument(desktop.path, 'stack', true)))]
  ] as const)
  const { worker } = await mountHookahWorker({
    exec: keyedExec(table, calls, (key, cwd) => `${key} @ ${cwd}`), listing: { truncated: false, workspaces: [desktop, sibling] },
    readContext: workspaceCtx(desktop.id, desktop.branch, desktop.name)
  })
  const request = { workspaceId: desktop.id, includeUncommitted: false }

  await worker.request('hookah.list')
  const listCalls = [...calls]
  const automatic = await worker.request('hookah.slop.branch', request)
  const manual = await worker.request('hookah.slop.branch', { ...request, baseOverride: 'stack', includeUncommitted: true })
  const saved = await worker.request('hookah.slop.branch', request)
  const other = await worker.request('hookah.slop.branch', { ...request, workspaceId: sibling.id })
  const reset = await worker.request('hookah.slop.branch', { ...request, baseOverride: null })

  assert.equal(listCalls.some((args) => args.includes('--base')), false)
  assert.equal(listCalls.some((call) => call.startsWith('orca worktree list')), false)
  assert.deepEqual([automatic.detectedBase, automatic.report?.resolvedBase, automatic.error], ['orca-base', 'orca-base', null])
  assert.deepEqual([manual.baseOverride, manual.report?.target], ['stack', 'working_tree'])
  assert.equal(saved.report?.requestedBase, 'stack')
  assert.deepEqual([other.detectedBase, other.baseOverride, other.report, other.error], [null, null, null, null])
  assert.equal(reset.report?.requestedBase, 'orca-base')
  assert.deepEqual(calls.filter((call) => call.startsWith('orca worktree list')), [`${metadata} @ .`])
  assert.ok(calls.includes(`${stack} @ ${desktop.path}`))
  await worker.deactivate()
})

test('invalid branch overrides leave the saved ref intact', async () => {
  const calls: string[] = []
  const branch = ['hookah', ...branchFlags(desktop.path, 'saved')].join(' ')
  const table = new Map([
    ['hookah --version', okResult('hookah 0.9.0')],
    [branch, okResult(JSON.stringify(branchDocument(desktop.path, 'saved')))]
  ])
  const { worker } = await mountHookahWorker({
    exec: keyedExec(table, calls), listing: { truncated: false, workspaces: [{ ...desktop, baseRef: 'main' }] },
    readContext: workspaceCtx(desktop.id)
  })
  const request = { workspaceId: desktop.id, includeUncommitted: false }
  await worker.request('hookah.slop.branch', { ...request, baseOverride: 'saved' })

  const invalid = await worker.request('hookah.slop.branch', { ...request, baseOverride: '--upload-pack' })
  const saved = await worker.request('hookah.slop.branch', request)

  assert.match(invalid.error ?? '', /without spaces or a leading dash/)
  assert.equal(invalid.baseOverride, 'saved')
  assert.equal(invalid.report, null)
  assert.equal(saved.baseOverride, 'saved')
  assert.deepEqual(calls.filter((call) => call.includes('--base')), [branch, branch])
  await worker.deactivate()
})

test('a slower Apply completing after a newer Apply does not overwrite the saved base', async () => {
  const pendingSlow = deferred<ExecResult>()
  const calls: string[] = []
  const slowCmd = ['hookah', ...branchFlags(desktop.path, 'slow')].join(' ')
  const freshCmd = ['hookah', ...branchFlags(desktop.path, 'b')].join(' ')
  const table = new Map<string, ExecResult | Promise<ExecResult>>([
    ['hookah --version', okResult('hookah 0.9.0')],
    [slowCmd, pendingSlow.promise],
    [freshCmd, okResult(JSON.stringify(branchDocument(desktop.path, 'b')))]
  ])
  const { worker } = await mountHookahWorker({
    exec: keyedExec(table, calls), listing: { truncated: false, workspaces: [{ ...desktop, baseRef: 'main' }] },
    readContext: workspaceCtx(desktop.id)
  })
  const request = { workspaceId: desktop.id, includeUncommitted: false }

  const slowApply = worker.request('hookah.slop.branch', { ...request, baseOverride: 'slow' })
  await tick()
  const freshApply = await worker.request('hookah.slop.branch', { ...request, baseOverride: 'b' })
  const beforeRelease = await worker.request('hookah.slop.branch', request)
  pendingSlow.resolve(okResult(JSON.stringify(branchDocument(desktop.path, 'slow'))))
  const lateResult = await slowApply
  const afterRelease = await worker.request('hookah.slop.branch', request)

  assert.equal(freshApply.baseOverride, 'b')
  assert.equal(beforeRelease.baseOverride, 'b')
  assert.equal(lateResult.baseOverride, 'b')
  assert.equal(afterRelease.baseOverride, 'b')
  assert.equal(afterRelease.report?.requestedBase, 'b')
  await worker.deactivate()
})

test('a slower Apply completing after Reset does not restore the discarded base', async () => {
  const pendingSlow = deferred<ExecResult>()
  const calls: string[] = []
  const metadata = 'orca worktree list --environment local --repo id:repo --json'
  const slowCmd = ['hookah', ...branchFlags(desktop.path, 'slow')].join(' ')
  const mainCmd = ['hookah', ...branchFlags(desktop.path, 'main')].join(' ')
  const table = new Map<string, ExecResult | Promise<ExecResult>>([
    ['hookah --version', okResult('hookah 0.9.0')],
    [metadata, okResult(JSON.stringify({ result: { worktrees: [{ ...desktop, baseRef: 'main' }] } }))],
    [slowCmd, pendingSlow.promise],
    [mainCmd, okResult(JSON.stringify(branchDocument(desktop.path, 'main')))]
  ])
  const { worker } = await mountHookahWorker({
    exec: keyedExec(table, calls), listing: { truncated: false, workspaces: [desktop] },
    readContext: workspaceCtx(desktop.id)
  })
  const request = { workspaceId: desktop.id, includeUncommitted: false }

  const slowApply = worker.request('hookah.slop.branch', { ...request, baseOverride: 'slow' })
  await tick()
  const resetResult = await worker.request('hookah.slop.branch', { ...request, baseOverride: null })
  pendingSlow.resolve(okResult(JSON.stringify(branchDocument(desktop.path, 'slow'))))
  const lateResult = await slowApply
  const afterRelease = await worker.request('hookah.slop.branch', request)

  assert.equal(resetResult.baseOverride, null)
  assert.equal(lateResult.baseOverride, null)
  assert.equal(afterRelease.baseOverride, null)
  assert.equal(afterRelease.report?.requestedBase, 'main')
  await worker.deactivate()
})

test('a slower Reset completing after a newer Apply does not delete the newer saved base', async () => {
  const worktree = {
    ...desktop, baseRef: 'main', wslDistro: null, remoteTarget: null, hostKey: null, pairedSelector: null
  }
  const pendingReset = deferred<typeof worktree | undefined>()
  const lookups = [
    Promise.resolve(worktree),
    pendingReset.promise,
    Promise.resolve(worktree),
    Promise.resolve(worktree)
  ]
  const calls: string[] = []
  const savedCmd = ['hookah', ...branchFlags(desktop.path, 'saved')].join(' ')
  const freshCmd = ['hookah', ...branchFlags(desktop.path, 'b')].join(' ')
  const mainCmd = ['hookah', ...branchFlags(desktop.path, 'main')].join(' ')
  const exec = keyedExec(new Map<string, ExecResult>([
    [savedCmd, okResult(JSON.stringify(branchDocument(desktop.path, 'saved')))],
    [freshCmd, okResult(JSON.stringify(branchDocument(desktop.path, 'b')))],
    [mainCmd, okResult(JSON.stringify(branchDocument(desktop.path, 'main')))]
  ]), calls)
  const worker = await mountWorker({
    default(orca) {
      registerBranchRequests(orca, exec, () => lookups.shift() ?? Promise.resolve(worktree), async () => hookahClient(exec, 'hookah'))
    }
  }, { host: mockHost() })
  const request = { workspaceId: desktop.id, includeUncommitted: false }
  await worker.request('hookah.slop.branch', { ...request, baseOverride: 'saved' })

  const slowReset = worker.request('hookah.slop.branch', { ...request, baseOverride: null })
  await tick()
  const freshApply = await worker.request('hookah.slop.branch', { ...request, baseOverride: 'b' })
  pendingReset.resolve(worktree)
  const lateReset = await slowReset
  const afterRelease = await worker.request('hookah.slop.branch', request)

  assert.equal(freshApply.baseOverride, 'b')
  assert.equal(lateReset.baseOverride, 'b')
  assert.equal(afterRelease.baseOverride, 'b')
  assert.equal(afterRelease.report?.requestedBase, 'b')
  await worker.deactivate()
})

test('identical workspace IDs on different hosts have separate override storage keys', async () => {
  const remote = { ...desktop, hostId: 'ssh:remote' }

  const [localKey, remoteKey, implicitLocal] = await Promise.all([
    baseStorageKey(desktop), baseStorageKey(remote), baseStorageKey({ ...desktop, hostId: null })
  ])

  assert.equal(implicitLocal, localKey)
  assert.ok(localKey !== remoteKey)
})

test('the local openFile handler passes the complete Orca worktree ID and exact location', async () => {
  const fsSpec = 'node:fs/promises'
  const osSpec = 'node:os'
  const pathSpec = 'node:path'
  const { mkdtemp, realpath, rm, writeFile } = await import(fsSpec) as {
    mkdtemp(prefix: string): Promise<string>
    realpath(path: string): Promise<string>
    rm(path: string, options: { recursive: boolean; force: boolean }): Promise<void>
    writeFile(path: string, contents: string): Promise<void>
  }
  const { tmpdir } = await import(osSpec) as { tmpdir(): string }
  const { join } = await import(pathSpec) as { join(...parts: string[]): string }
  const temp = await mkdtemp(join(tmpdir(), 'hookah-worker-open-'))
  try {
    const root = await realpath(temp)
    const file = join(root, 'source.rs')
    await writeFile(file, 'fn run() {}')
    const workspace = { ...desktop, path: root, id: `repo-id::${root}::workspace:abc`, projectId: 'github:izevg/hookah' }
    const command = `orca file open --path ${file} --worktree id:${workspace.id} --line 7 --column 3 --environment local --focus --json`
    const calls: string[] = []
    const { worker } = await mountHookahWorker({
      exec: keyedExec(new Map([[command, okResult('')]]), calls),
      listing: { truncated: false, workspaces: [workspace] }, readContext: workspaceCtx(workspace.id)
    })

    const result = await worker.request('hookah.openFile', { workspaceId: workspace.id, path: 'source.rs', line: 7, column: 3 })

    assert.deepEqual(result, { error: null })
    assert.deepEqual(calls.filter((call) => call.startsWith('orca file')), [command])
    await worker.deactivate()
  } finally {
    await rm(temp, { recursive: true, force: true })
  }
})

test('the openFile handler refuses a worktree from another project before navigation', async () => {
  const outside = { ...desktop, id: 'outside', projectId: 'other' }
  const calls: string[] = []
  const { worker } = await mountHookahWorker({
    exec: keyedExec(new Map(), calls), listing: { truncated: false, workspaces: [desktop, outside] },
    readContext: workspaceCtx(desktop.id)
  })

  const result = await worker.request('hookah.openFile', { workspaceId: outside.id, path: 'source.rs', line: 7, column: null })

  assert.match(result.error ?? '', /outside the focused project/)
  assert.deepEqual(calls.filter((call) => call.startsWith('orca ')), [])
  await worker.deactivate()
})

async function wslBranchWorker() {
  const root = '/srv/work/main'
  const workspaceId = `repo::${root}`
  const calls: string[] = []
  const wrap = (cwd: string | null, ...args: string[]) => [
    'wsl.exe', '-d', 'Ubuntu', ...(cwd === null ? [] : ['--cd', cwd]), '--exec', 'sh', '-lc',
    'PATH="$HOME/.local/bin:$PATH"; exec "$@"', '_', ...args
  ].join(' ')
  const key = wrap(root, 'hookah', ...branchFlags(root, 'origin/main'))
  const table = new Map([
    [wrap(null, 'orca', 'worktree', 'list', '--json'), okResult(JSON.stringify({ result: { worktrees: [
      { id: workspaceId, repoId: 'repo', path: root, branch: 'feature', baseRef: 'origin/main', hostId: 'local' }
    ] } }))],
    [wrap('/', 'hookah', '--version'), okResult('hookah 0.9.0')],
    [key, okResult(JSON.stringify(branchDocument(root, 'origin/main')))]
  ])
  const { worker } = await mountHookahWorker({
    exec: keyedExec(table, calls), listing: { truncated: false, workspaces: [] },
    readContext: workspaceCtx(workspaceId, 'feature', 'feature'), settings: { wslDistro: 'Ubuntu' }
  })
  return { worker, calls, workspaceId, command: key }
}

test('the WSL branch request takes the server base and runs Hookah from the Linux path', async () => {
  const { worker, calls, workspaceId, command } = await wslBranchWorker()
  const result = await worker.request('hookah.slop.branch', { workspaceId, includeUncommitted: false })

  assert.deepEqual([result.detectedBase, result.report?.requestedBase, result.canOpen, result.error],
    ['origin/main', 'origin/main', false, null])
  assert.deepEqual(calls.filter((call) => call.includes('--base')), [command])
  await worker.deactivate()
})

const serverId = `repo-a::${REMOTE_FIX}`

async function pairedBranchWorker(workspaceId: string, workspace: typeof SSH_MAIN_WS, working: boolean) {
  const target = 'strana-immers'
  const command = sshKey(target, REMOTE_FIX, 'hookah', ...branchFlags(REMOTE_FIX, 'stack', working))
  const metadata = 'orca worktree list --environment strana-immers --json'
  const table = remoteTable(target, [{ path: REMOTE_FIX }], [
    [metadata, okResult(JSON.stringify({ result: { worktrees: [
      { id: serverId, repoId: 'repo-a', projectId: 'github:izevg/hookah', path: REMOTE_FIX,
        branch: 'fix', baseRef: 'stack', hostId: 'local' }
    ] } }))],
    [command, okResult(JSON.stringify(branchDocument(REMOTE_FIX, 'stack', working)))]
  ])
  const mounted = await mountRemoteWorker({
    table, workspaces: [workspace], readContext: workspaceCtx(workspaceId, 'fix', 'fix')
  })
  return { ...mounted, workspaceId, command, metadata }
}

test('the paired environment branch request carries baseRef through SSH and checks its root', async () => {
  const { worker, calls, workspaceId, command } = await pairedBranchWorker(serverId, SSH_MAIN_WS, true)
  const result = await worker.request('hookah.slop.branch', { workspaceId, includeUncommitted: true })

  assert.deepEqual([result.detectedBase, result.report?.target, result.canOpen, result.error],
    ['stack', 'working_tree', false, null])
  assert.deepEqual(calls.filter((call) => call.includes('--base')), [command])
  await worker.deactivate()
})

test('a paired workspace already listed by Desktop looks up its base on the paired server', async () => {
  const workspaceId = 'desktop-paired-workspace'
  const workspace = { ...SSH_MAIN_WS, id: workspaceId, projectId: 'github:izevg/hookah',
    hostId: 'runtime:env-1', path: REMOTE_FIX }
  const { worker, calls, command, metadata } = await pairedBranchWorker(workspaceId, workspace, false)

  const result = await worker.request('hookah.slop.branch', { workspaceId, includeUncommitted: false })

  assert.deepEqual([result.detectedBase, result.report?.requestedBase, result.error], ['stack', 'stack', null])
  assert.deepEqual(calls.filter((call) => call === metadata || call.includes('--base')), [metadata, command])
  await worker.deactivate()
})

test('direct SSH gets its base from Desktop metadata and keeps navigation disabled', async () => {
  const { id, path, projectId } = SSH_MAIN_WS
  const metadata = `orca worktree list --environment local --repo id:${projectId} --json`
  const command = sshKey('strana-immers', path, 'hookah', ...branchFlags(path, 'stack'))
  const table = remoteTable('strana-immers', [{ path }], [
    [metadata, okResult(JSON.stringify({ result: { worktrees: [
      { ...SSH_MAIN_WS, hostId: 'local', baseRef: 'wrong-host' },
      { ...SSH_MAIN_WS, baseRef: 'stack' }
    ] } }))],
    [command, okResult(JSON.stringify(branchDocument(path, 'stack')))]
  ])
  const { worker, calls } = await mountRemoteWorker({ table, readContext: workspaceCtx(id) })

  const result = await worker.request('hookah.slop.branch', { workspaceId: id, includeUncommitted: false })

  assert.deepEqual([result.detectedBase, result.report?.requestedBase, result.canOpen, result.error],
    ['stack', 'stack', false, null])
  assert.deepEqual(calls.filter((call) => call === metadata || call.includes('--base')), [metadata, command])
  await worker.deactivate()
})

test('the refs handler lists local, remote, Unicode, and punctuation refs while omitting symrefs', async () => {
  const calls: string[] = []
  const refsCommand = 'git for-each-ref --sort=-committerdate --format=%(refname:short)%09%(symref) refs/heads refs/remotes'
  const stdout = [
    'main\t',
    'release/a+b&c#d\t',
    'feature/caf\u00e9\t',
    'origin/main\t',
    'origin/HEAD\trefs/remotes/origin/main'
  ].join('\n')
  const table = new Map([
    ['hookah --version', okResult('hookah 0.9.0')],
    [refsCommand, okResult(stdout)]
  ])
  const { worker } = await mountHookahWorker({
    exec: keyedExec(table, calls), listing: { truncated: false, workspaces: [desktop] },
    readContext: workspaceCtx(desktop.id)
  })

  const result = await worker.request('hookah.slop.refs', { workspaceId: desktop.id })

  assert.deepEqual(result, { refs: ['main', 'release/a+b&c#d', 'feature/caf\u00e9', 'origin/main'], error: null })
  assert.ok(calls.includes(refsCommand))
  await worker.deactivate()
})

for (const [environment, mount] of [
  ['WSL', wslBranchWorker],
  ['SSH', () => pairedBranchWorker(serverId, SSH_MAIN_WS, false)]
] as const) {
  test(`openFile refuses a ${environment} workspace without starting a process`, async () => {
    const { worker, calls, workspaceId } = await mount()
    const started = calls.length

    const result = await worker.request('hookah.openFile', { workspaceId, path: 'source.rs', line: 7, column: null })

    assert.match(result.error ?? '', /in the remote workspace/)
    assert.deepEqual(calls.slice(started), [])
    await worker.deactivate()
  })
}
