import { assert, test } from 'orca/testing'
import type { Exec } from '../../src/hookah'
import { keyedExec, mountHookahWorker, okResult, sshKey, workspaceCtx } from '../fixtures/hookah'
import { mountRemoteWorker, REMOTE_FIX, remoteTable, SSH_MAIN_WS } from '../fixtures/remote'
import { branchDocument, branchFlags } from './fixture'

const desktop = {
  id: 'w1', projectId: 'repo', kind: 'worktree', name: 'feature', branch: 'feature',
  path: '/worktree/one', hostId: 'local'
}

test('the local branch request loads Orca metadata, persists an override per worktree, and resets it', async () => {
  const sibling = { ...desktop, id: 'w2', path: '/worktree/two' }
  const calls: string[][] = []
  const exec: Exec = async (file, args, { cwd }) => {
    calls.push([file, ...args, cwd])
    if (file === 'orca' && args[0] === 'worktree') {
      return okResult(JSON.stringify({ result: { worktrees: [{ ...desktop, baseRef: 'orca-base' }] } }))
    }
    if (args[0] === 'slop' && args[1] === '--base') {
      return okResult(JSON.stringify(branchDocument(cwd, args[2], args.includes('--include-uncommitted'))))
    }
    return okResult('')
  }
  const { worker } = await mountHookahWorker({
    exec, listing: { truncated: false, workspaces: [desktop, sibling] },
    readContext: workspaceCtx(desktop.id, desktop.branch, desktop.name)
  })
  const request = { workspaceId: desktop.id, includeUncommitted: false }

  await worker.request('hookah.list')
  assert.equal(calls.some((args) => args.includes('--base')), false)
  assert.equal(calls.some((args) => args[0] === 'orca' && args[1] === 'worktree'), false)
  const automatic = await worker.request('hookah.slop.branch', request)
  const manual = await worker.request('hookah.slop.branch', { ...request, baseOverride: 'stack', includeUncommitted: true })
  const saved = await worker.request('hookah.slop.branch', request)
  const other = await worker.request('hookah.slop.branch', { ...request, workspaceId: sibling.id })
  const reset = await worker.request('hookah.slop.branch', { ...request, baseOverride: null })

  assert.deepEqual([automatic.detectedBase, automatic.report?.resolvedBase, automatic.error], ['orca-base', 'orca-base', null])
  assert.deepEqual([manual.baseOverride, manual.report?.target], ['stack', 'working_tree'])
  assert.equal(saved.report?.requestedBase, 'stack')
  assert.deepEqual([other.detectedBase, other.baseOverride, other.report, other.error], [null, null, null, null])
  assert.equal(reset.report?.requestedBase, 'orca-base')
  assert.equal(calls.filter((args) => args[0] === 'orca' && args[1] === 'worktree').length, 1)
  assert.ok(calls.some((args) => args.join(' ') === ['hookah', ...branchFlags(desktop.path, 'stack', true), desktop.path].join(' ')))
  await worker.deactivate()
})

test('the WSL branch request takes the server base and runs Hookah from the Linux path', async () => {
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

  const result = await worker.request('hookah.slop.branch', { workspaceId, includeUncommitted: false })

  assert.deepEqual([result.detectedBase, result.report?.requestedBase, result.canOpen, result.error],
    ['origin/main', 'origin/main', false, null])
  assert.deepEqual(calls.filter((call) => call.includes('--base')), [key])
  await worker.deactivate()
})

test('the paired environment branch request carries baseRef through SSH and checks its root', async () => {
  const target = 'strana-immers'
  const workspaceId = `repo-a::${REMOTE_FIX}`
  const command = sshKey(target, REMOTE_FIX, 'hookah', ...branchFlags(REMOTE_FIX, 'stack', true))
  const table = remoteTable(target, [{ path: REMOTE_FIX }], [
    ['orca worktree list --environment strana-immers --json', okResult(JSON.stringify({ result: { worktrees: [
      { id: workspaceId, repoId: 'repo-a', path: REMOTE_FIX, branch: 'fix', baseRef: 'stack', hostId: 'local' }
    ] } }))],
    [command, okResult(JSON.stringify(branchDocument(REMOTE_FIX, 'stack', true)))]
  ])
  const { worker, calls } = await mountRemoteWorker({
    table, workspaces: [SSH_MAIN_WS], readContext: workspaceCtx(workspaceId, 'fix', 'fix')
  })

  const result = await worker.request('hookah.slop.branch', { workspaceId, includeUncommitted: true })

  assert.deepEqual([result.detectedBase, result.report?.target, result.canOpen, result.error],
    ['stack', 'working_tree', false, null])
  assert.deepEqual(calls.filter((call) => call.includes('--base')), [command])
  await worker.deactivate()
})

test('a paired workspace already listed by Desktop looks up its base on the paired server', async () => {
  const target = 'strana-immers'
  const workspaceId = 'desktop-paired-workspace'
  const workspace = { ...SSH_MAIN_WS, id: workspaceId, hostId: 'runtime:env-1', path: REMOTE_FIX }
  const command = sshKey(target, REMOTE_FIX, 'hookah', ...branchFlags(REMOTE_FIX, 'stack'))
  const metadata = 'orca worktree list --environment strana-immers --json'
  const table = remoteTable(target, [{ path: REMOTE_FIX }], [
    [metadata, okResult(JSON.stringify({ result: { worktrees: [
      { id: `repo-a::${REMOTE_FIX}`, repoId: 'repo-a', path: REMOTE_FIX, branch: 'fix', baseRef: 'stack', hostId: 'local' }
    ] } }))],
    [command, okResult(JSON.stringify(branchDocument(REMOTE_FIX, 'stack')))]
  ])
  const { worker, calls } = await mountRemoteWorker({
    table, workspaces: [workspace], readContext: workspaceCtx(workspaceId, 'fix', 'fix')
  })

  const result = await worker.request('hookah.slop.branch', { workspaceId, includeUncommitted: false })

  assert.deepEqual([result.detectedBase, result.report?.requestedBase, result.error], ['stack', 'stack', null])
  assert.deepEqual(calls.filter((call) => call === metadata || call.includes('--base')), [metadata, command])
  await worker.deactivate()
})
