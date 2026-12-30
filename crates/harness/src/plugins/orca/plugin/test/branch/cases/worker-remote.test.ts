import { assert, test } from 'orca/testing'
import { OUTSIDE_PROJECT, REMOTE_NAVIGATION } from '../../../src/worker/branch'
import { keyedExec, mountHookahWorker, okResult, sshKey, workspaceCtx } from '../../fixtures/hookah'
import { mountRemoteWorker, REMOTE_FIX, REMOTE_MAIN, remoteTable, SSH_MAIN_WS } from '../../fixtures/remote'
import { branchDocument, branchFlags } from '../fixture'

const desktop = {
  id: 'w1', projectId: 'repo', kind: 'worktree', name: 'feature', branch: 'feature',
  path: '/worktree/one', hostId: 'local'
}

async function withTempLocalWorkspace<T>(
  run: (entry: { workspace: typeof desktop; file: string; command: string }) => Promise<T>
): Promise<T> {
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
    return await run({ workspace, file, command })
  } finally {
    await rm(temp, { recursive: true, force: true })
  }
}

test('the local openFile handler passes the complete Orca worktree ID and exact location', async () => {
  await withTempLocalWorkspace(async ({ workspace, command }) => {
    const calls: string[] = []
    const { worker } = await mountHookahWorker({
      exec: keyedExec(new Map([[command, okResult('')]]), calls),
      listing: { truncated: false, workspaces: [workspace] }, readContext: workspaceCtx(workspace.id)
    })

    const result = await worker.request('hookah.openFile', {
      workspaceId: workspace.id, hostId: 'local', path: 'source.rs', line: 7, column: 3
    })

    assert.deepEqual(result, { error: null })
    assert.deepEqual(calls.filter((call) => call.startsWith('orca file')), [command])
    await worker.deactivate()
  })
})

test('the local openFile handler rejects a stale SSH hostId before running orca file open', async () => {
  await withTempLocalWorkspace(async ({ workspace, command }) => {
    const calls: string[] = []
    let currentContext: ReturnType<typeof workspaceCtx> | null = null
    const { worker } = await mountHookahWorker({
      exec: keyedExec(new Map([[command, okResult('')]]), calls),
      listing: { truncated: false, workspaces: [workspace] },
      readContext: () => currentContext
    })
    currentContext = workspaceCtx(workspace.id)

    const result = await worker.request('hookah.openFile', {
      workspaceId: workspace.id, hostId: 'ssh:prior', path: 'source.rs', line: 7, column: 3
    })

    assert.deepEqual(result, { error: OUTSIDE_PROJECT })
    assert.deepEqual(calls, [])
    await worker.deactivate()
  })
})

test('openFile distinguishes a stale SSH host mismatch from a matching SSH workspace without starting commands', async () => {
  const calls: string[] = []
  const workspaces: unknown[] = []
  let currentContext: ReturnType<typeof workspaceCtx> | null = null
  const { worker } = await mountHookahWorker({
    exec: keyedExec(remoteTable('strana-immers', [{ path: REMOTE_MAIN }]), calls),
    listing: { truncated: false, workspaces },
    readContext: () => currentContext
  })
  workspaces.push(SSH_MAIN_WS)
  currentContext = workspaceCtx(SSH_MAIN_WS.id, 'main', 'main')

  const mismatched = await worker.request('hookah.openFile', {
    workspaceId: SSH_MAIN_WS.id, hostId: 'ssh:previous', path: 'src/app.rs', line: 5, column: 7
  })
  const matching = await worker.request('hookah.openFile', {
    workspaceId: SSH_MAIN_WS.id, hostId: SSH_MAIN_WS.hostId, path: 'src/app.rs', line: 5, column: 7
  })

  assert.deepEqual(mismatched, { error: OUTSIDE_PROJECT })
  assert.deepEqual(matching, { error: REMOTE_NAVIGATION })
  assert.deepEqual(calls, [])
  await worker.deactivate()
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
