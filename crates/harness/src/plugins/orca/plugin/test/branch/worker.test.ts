import { assert, mockHost, mountWorker, test } from 'orca/testing'
import type { OrcaWorkerApi } from 'orca/worker'
import type { ExecResult } from '../../src/hookah'
import { hookahClient } from '../../src/hookah'
import { baseStorageKey } from '../../src/branch/worktree'
import { registerBranchRequests } from '../../src/worker/branch'
import { hookahStubEntries, keyedExec, mountHookahWorker, okResult, sshKey, tick, workspaceCtx } from '../fixtures/hookah'
import { REMOTE_MAIN, remoteTable, SSH_MAIN_WS } from '../fixtures/remote'
import { branchDocument, branchFlags, deferred } from './fixture'

const desktop = {
  id: 'w1', projectId: 'repo', kind: 'worktree', name: 'feature', branch: 'feature',
  path: '/worktree/one', hostId: 'local'
}
const directWorktree = {
  ...desktop, baseRef: 'main', wslDistro: null, remoteTarget: null, hostKey: null, pairedSelector: null
}
const branchCmd = (base: string, path = desktop.path) => ['hookah', ...branchFlags(path, base)].join(' ')
const branchReply = (base: string, path = desktop.path) => okResult(JSON.stringify(branchDocument(path, base)))

async function mountDirectBranchWorker({
  entries,
  hooks = new Map<string, () => void>(),
  lookup = async () => directWorktree,
  wrapStorage = (storage: OrcaWorkerApi['storage']) => storage
}: {
  entries: [string, ExecResult | Promise<ExecResult>][]
  hooks?: Map<string, () => void>
  lookup?: () => Promise<typeof directWorktree | undefined>
  wrapStorage?: (storage: OrcaWorkerApi['storage']) => OrcaWorkerApi['storage']
}) {
  const calls: string[] = []
  const exec = keyedExec(new Map(entries), calls, (key) => {
    hooks.get(key)?.()
    return key
  })
  const worker = await mountWorker({
    default(orca) {
      const storage = wrapStorage(orca.storage)
      registerBranchRequests({ ...orca, storage }, exec, lookup, async () => hookahClient(exec, 'hookah'))
    }
  }, { host: mockHost() })
  return { worker, calls }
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
    [branchCmd('orca-base'), branchReply('orca-base')],
    [branchCmd('stack'), branchReply('stack')],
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
  const branch = branchCmd('saved')
  const table = new Map([['hookah --version', okResult('hookah 0.9.0')], [branch, branchReply('saved')]])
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
  const table = new Map<string, ExecResult | Promise<ExecResult>>([
    ['hookah --version', okResult('hookah 0.9.0')],
    [branchCmd('slow'), pendingSlow.promise],
    [branchCmd('b'), branchReply('b')]
  ])
  const { worker } = await mountHookahWorker({
    exec: keyedExec(table, []), listing: { truncated: false, workspaces: [{ ...desktop, baseRef: 'main' }] },
    readContext: workspaceCtx(desktop.id)
  })
  const request = { workspaceId: desktop.id, includeUncommitted: false }

  const slowApply = worker.request('hookah.slop.branch', { ...request, baseOverride: 'slow' })
  await tick()
  const freshApply = await worker.request('hookah.slop.branch', { ...request, baseOverride: 'b' })
  const beforeRelease = await worker.request('hookah.slop.branch', request)
  pendingSlow.resolve(branchReply('slow'))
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
  const metadata = 'orca worktree list --environment local --repo id:repo --json'
  const table = new Map<string, ExecResult | Promise<ExecResult>>([
    ['hookah --version', okResult('hookah 0.9.0')],
    [metadata, okResult(JSON.stringify({ result: { worktrees: [{ ...desktop, baseRef: 'main' }] } }))],
    [branchCmd('slow'), pendingSlow.promise],
    [branchCmd('main'), branchReply('main')]
  ])
  const { worker } = await mountHookahWorker({
    exec: keyedExec(table, []), listing: { truncated: false, workspaces: [desktop] },
    readContext: workspaceCtx(desktop.id)
  })
  const request = { workspaceId: desktop.id, includeUncommitted: false }

  const slowApply = worker.request('hookah.slop.branch', { ...request, baseOverride: 'slow' })
  await tick()
  const resetResult = await worker.request('hookah.slop.branch', { ...request, baseOverride: null })
  pendingSlow.resolve(branchReply('slow'))
  const lateResult = await slowApply
  const afterRelease = await worker.request('hookah.slop.branch', request)

  assert.equal(resetResult.baseOverride, null)
  assert.equal(lateResult.baseOverride, null)
  assert.equal(afterRelease.baseOverride, null)
  assert.equal(afterRelease.report?.requestedBase, 'main')
  await worker.deactivate()
})

test('a slower Reset completing after a newer Apply does not delete the newer saved base', async () => {
  const pendingReset = deferred<typeof directWorktree | undefined>()
  const lookups = [
    Promise.resolve(directWorktree), pendingReset.promise,
    Promise.resolve(directWorktree), Promise.resolve(directWorktree)
  ]
  const { worker } = await mountDirectBranchWorker({
    entries: [[branchCmd('saved'), branchReply('saved')], [branchCmd('b'), branchReply('b')], [branchCmd('main'), branchReply('main')]],
    lookup: () => lookups.shift() ?? Promise.resolve(directWorktree)
  })
  const request = { workspaceId: desktop.id, includeUncommitted: false }
  await worker.request('hookah.slop.branch', { ...request, baseOverride: 'saved' })

  const slowReset = worker.request('hookah.slop.branch', { ...request, baseOverride: null })
  await tick()
  const freshApply = await worker.request('hookah.slop.branch', { ...request, baseOverride: 'b' })
  pendingReset.resolve(directWorktree)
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

test('a concurrent Apply on another host with the same workspace ID does not cancel the local save', async () => {
  const localRow = { ...SSH_MAIN_WS, hostId: 'local', baseRef: 'main' }
  const sshRow = { ...SSH_MAIN_WS, baseRef: 'main' }
  const workspaces: unknown[] = [localRow]
  const pendingSlow = deferred<ExecResult>()
  const slowEntered = deferred<void>()
  const slowLocalCmd = branchCmd('slow', REMOTE_MAIN)
  const sshApplyCmd = sshKey('strana-immers', REMOTE_MAIN, 'hookah', ...branchFlags(REMOTE_MAIN, 'b'))
  const calls: string[] = []
  const hooks = new Map<string, () => void>([[slowLocalCmd, () => slowEntered.resolve()]])
  const table = remoteTable('strana-immers', [{ path: REMOTE_MAIN }], [
    ['hookah --version', okResult('hookah 0.9.0')],
    [branchCmd('saved', REMOTE_MAIN), branchReply('saved', REMOTE_MAIN)],
    [slowLocalCmd, pendingSlow.promise],
    [sshApplyCmd, branchReply('b', REMOTE_MAIN)]
  ])
  const { worker } = await mountHookahWorker({
    exec: keyedExec(table, calls, (key) => {
      hooks.get(key)?.()
      return key
    }),
    listing: { truncated: false, workspaces },
    readContext: workspaceCtx(SSH_MAIN_WS.id)
  })
  const request = { workspaceId: SSH_MAIN_WS.id, includeUncommitted: false }
  await worker.request('hookah.slop.branch', { ...request, baseOverride: 'saved' })

  const slowLocal = worker.request('hookah.slop.branch', { ...request, baseOverride: 'slow' })
  await slowEntered.promise
  workspaces.splice(0, workspaces.length, sshRow)
  const sshApply = await worker.request('hookah.slop.branch', { ...request, baseOverride: 'b' })
  const sshRead = await worker.request('hookah.slop.branch', request)
  pendingSlow.resolve(branchReply('slow', REMOTE_MAIN))
  const localApply = await slowLocal
  workspaces.splice(0, workspaces.length, localRow)
  const localRead = await worker.request('hookah.slop.branch', request)

  assert.equal(sshApply.error, null)
  assert.equal(sshApply.baseOverride, 'b')
  assert.equal(sshRead.baseOverride, 'b')
  assert.equal(sshRead.report?.requestedBase, 'b')
  assert.equal(localApply.error, null)
  assert.equal(localApply.baseOverride, 'slow')
  assert.equal(localRead.baseOverride, 'slow')
  assert.equal(localRead.report?.requestedBase, 'slow')
  assert.ok(calls.includes(sshApplyCmd))
  await worker.deactivate()
})

test('a slower Apply awaits an in-flight same-host lookup before writing its override', async () => {
  const pendingSlow = deferred<ExecResult>()
  const slowEntered = deferred<void>()
  const pendingLookup = deferred<typeof directWorktree | undefined>()
  const lookupEntered = deferred<void>()
  const lookups: Array<() => Promise<typeof directWorktree | undefined>> = [
    () => Promise.resolve(directWorktree),
    () => Promise.resolve(directWorktree),
    () => {
      lookupEntered.resolve()
      return pendingLookup.promise
    },
    () => Promise.resolve(directWorktree)
  ]
  const slowCmd = branchCmd('slow')
  const { worker } = await mountDirectBranchWorker({
    entries: [[branchCmd('saved'), branchReply('saved')], [slowCmd, pendingSlow.promise], [branchCmd('b'), branchReply('b')]],
    hooks: new Map([[slowCmd, () => slowEntered.resolve()]]),
    lookup: () => (lookups.shift() ?? (() => Promise.resolve(directWorktree)))()
  })
  const request = { workspaceId: desktop.id, includeUncommitted: false }
  await worker.request('hookah.slop.branch', { ...request, baseOverride: 'saved' })

  const slowApply = worker.request('hookah.slop.branch', { ...request, baseOverride: 'slow' })
  await slowEntered.promise
  const freshApply = worker.request('hookah.slop.branch', { ...request, baseOverride: 'b' })
  await lookupEntered.promise
  pendingSlow.resolve(branchReply('slow'))
  await tick()
  pendingLookup.resolve(directWorktree)
  const [slowResult, freshResult] = await Promise.all([slowApply, freshApply])
  const afterRelease = await worker.request('hookah.slop.branch', request)

  assert.equal(slowResult.baseOverride, 'saved')
  assert.equal(freshResult.baseOverride, 'b')
  assert.equal(afterRelease.baseOverride, 'b')
  assert.equal(afterRelease.report?.requestedBase, 'b')
  await worker.deactivate()
})

test('Reset waits for an in-progress storage.set before deleting the override', async () => {
  const setEntered = deferred<void>()
  const setGate = deferred<void>()
  const ops: string[] = []
  const { worker } = await mountDirectBranchWorker({
    entries: [[branchCmd('slow'), branchReply('slow')], [branchCmd('main'), branchReply('main')]],
    wrapStorage: (storage) => ({
      ...storage,
      async set(key, value) {
        ops.push('set:start')
        setEntered.resolve()
        await setGate.promise
        await storage.set(key, value)
        ops.push('set:end')
      },
      async delete(key) {
        ops.push('delete')
        await storage.delete(key)
      }
    })
  })
  const request = { workspaceId: desktop.id, includeUncommitted: false }

  const slowApply = worker.request('hookah.slop.branch', { ...request, baseOverride: 'slow' })
  await setEntered.promise
  const reset = worker.request('hookah.slop.branch', { ...request, baseOverride: null })
  await tick()
  setGate.resolve()
  const [applyResult, resetResult] = await Promise.all([slowApply, reset])
  const afterRelease = await worker.request('hookah.slop.branch', request)

  assert.equal(applyResult.error, null)
  assert.equal(resetResult.baseOverride, null)
  assert.deepEqual(ops, ['set:start', 'set:end', 'delete'])
  assert.equal(afterRelease.baseOverride, null)
  assert.equal(afterRelease.report?.requestedBase, 'main')
  await worker.deactivate()
})

test('Apply waits for an in-progress storage.delete before saving the new override', async () => {
  const deleteEntered = deferred<void>()
  const deleteGate = deferred<void>()
  const ops: string[] = []
  const { worker } = await mountDirectBranchWorker({
    entries: [[branchCmd('saved'), branchReply('saved')], [branchCmd('b'), branchReply('b')], [branchCmd('main'), branchReply('main')]],
    wrapStorage: (storage) => ({
      ...storage,
      async set(key, value) {
        ops.push(`set:${String(value)}`)
        await storage.set(key, value)
      },
      async delete(key) {
        ops.push('delete:start')
        deleteEntered.resolve()
        await deleteGate.promise
        await storage.delete(key)
        ops.push('delete:end')
      }
    })
  })
  const request = { workspaceId: desktop.id, includeUncommitted: false }
  await worker.request('hookah.slop.branch', { ...request, baseOverride: 'saved' })
  ops.length = 0

  const reset = worker.request('hookah.slop.branch', { ...request, baseOverride: null })
  await deleteEntered.promise
  const applyB = worker.request('hookah.slop.branch', { ...request, baseOverride: 'b' })
  await tick()
  deleteGate.resolve()
  const [resetResult, applyResult] = await Promise.all([reset, applyB])
  const afterRelease = await worker.request('hookah.slop.branch', request)

  assert.equal(resetResult.error, null)
  assert.equal(applyResult.baseOverride, 'b')
  assert.deepEqual(ops, ['delete:start', 'delete:end', 'set:b'])
  assert.equal(afterRelease.baseOverride, 'b')
  assert.equal(afterRelease.report?.requestedBase, 'b')
  await worker.deactivate()
})

test('a malformed override submitted during a pending Apply does not cancel the valid save', async () => {
  const pendingSlow = deferred<ExecResult>()
  const slowEntered = deferred<void>()
  const slowCmd = branchCmd('slow')
  const hooks = new Map<string, () => void>([[slowCmd, () => slowEntered.resolve()]])
  const table = new Map<string, ExecResult | Promise<ExecResult>>([
    ['hookah --version', okResult('hookah 0.9.0')],
    [branchCmd('saved'), branchReply('saved')],
    [slowCmd, pendingSlow.promise]
  ])
  const { worker } = await mountHookahWorker({
    exec: keyedExec(table, [], (key) => {
      hooks.get(key)?.()
      return key
    }),
    listing: { truncated: false, workspaces: [{ ...desktop, baseRef: 'main' }] },
    readContext: workspaceCtx(desktop.id)
  })
  const request = { workspaceId: desktop.id, includeUncommitted: false }
  await worker.request('hookah.slop.branch', { ...request, baseOverride: 'saved' })

  const slowApply = worker.request('hookah.slop.branch', { ...request, baseOverride: 'slow' })
  await slowEntered.promise
  const invalid = await worker.request('hookah.slop.branch', { ...request, baseOverride: 'bad ref' })
  const whilePending = await worker.request('hookah.slop.branch', request)
  pendingSlow.resolve(branchReply('slow'))
  const slowResult = await slowApply
  const afterRelease = await worker.request('hookah.slop.branch', request)

  assert.match(invalid.error ?? '', /without spaces or a leading dash/)
  assert.equal(invalid.baseOverride, 'saved')
  assert.equal(whilePending.baseOverride, 'saved')
  assert.equal(slowResult.baseOverride, 'slow')
  assert.equal(afterRelease.baseOverride, 'slow')
  assert.equal(afterRelease.report?.requestedBase, 'slow')
  await worker.deactivate()
})
