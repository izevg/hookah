import { assert, mockHost, mountWorker, test } from 'orca/testing'
import type { OrcaWorkerApi } from 'orca/worker'
import type { ExecResult } from '../../src/hookah'
import { hookahClient } from '../../src/hookah'
import { baseStorageKey } from '../../src/branch/worktree'
import { OUTSIDE_PROJECT, registerBranchRequests } from '../../src/worker/branch'
import { keyedExec, mountHookahWorker, okResult, sshKey, tick, workspaceCtx } from '../fixtures/hookah'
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
const failResult = (stderr: string): ExecResult => ({ code: 1, stdout: '', stderr, failed: null })

async function within<T>(promise: Promise<T>, label: string, ms = 500): Promise<T> {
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

async function mountHeldLookupScenario(bReply?: ExecResult) {
  const pendingSlow = deferred<ExecResult>()
  const slowEntered = deferred<void>()
  const pendingLookup = deferred<typeof directWorktree | undefined>()
  const lookupEntered = deferred<void>()
  const events: string[] = []
  const lookups: Array<() => Promise<typeof directWorktree | undefined>> = [
    () => Promise.resolve(directWorktree),
    () => Promise.resolve(directWorktree),
    () => {
      events.push('lookup:b')
      lookupEntered.resolve()
      return pendingLookup.promise
    }
  ]
  const slowCmd = branchCmd('slow')
  const entries: [string, ExecResult | Promise<ExecResult>][] = [
    [branchCmd('saved'), branchReply('saved')],
    [slowCmd, pendingSlow.promise],
    ...(bReply === undefined ? [] : [[branchCmd('b'), bReply] as [string, ExecResult]])
  ]
  const { worker } = await mountDirectBranchWorker({
    entries,
    hooks: new Map([[slowCmd, () => slowEntered.resolve()]]),
    lookup: () => (lookups.shift() ?? (() => Promise.resolve(directWorktree)))(),
    wrapStorage: (storage) => ({
      ...storage,
      async set(key, value) {
        events.push(`set:${String(value)}`)
        await storage.set(key, value)
      }
    })
  })
  const request = { workspaceId: desktop.id, includeUncommitted: false }
  await worker.request('hookah.slop.branch', { ...request, baseOverride: 'saved' })
  events.length = 0
  return { worker, request, events, pendingSlow, slowEntered, pendingLookup, lookupEntered }
}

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
  const { worker, request, pendingSlow, slowEntered, pendingLookup, lookupEntered } =
    await mountHeldLookupScenario(branchReply('b'))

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

test('a slower Apply does not persist when a newer same-host Apply enters lookup before commit and Git rejects it', async () => {
  const { worker, request, events, pendingSlow, slowEntered, pendingLookup, lookupEntered } =
    await mountHeldLookupScenario(failResult('Git rejected b'))

  const slowApply = worker.request('hookah.slop.branch', { ...request, baseOverride: 'slow' })
  await slowEntered.promise
  pendingSlow.resolve(branchReply('slow'))
  await Promise.resolve()
  await Promise.resolve()
  await Promise.resolve()
  await Promise.resolve()
  const freshApply = worker.request('hookah.slop.branch', { ...request, baseOverride: 'b' })
  await lookupEntered.promise
  await tick()
  const whileHeld = await worker.request('hookah.slop.branch', request)
  events.push('release:b')
  pendingLookup.resolve(directWorktree)
  const [slowResult, freshResult] = await Promise.all([slowApply, freshApply])
  const afterReject = await worker.request('hookah.slop.branch', request)

  assert.deepEqual(events, ['lookup:b', 'release:b'])
  assert.equal(whileHeld.baseOverride, 'saved')
  assert.equal(slowResult.baseOverride, 'saved')
  assert.match(freshResult.error ?? '', /Git rejected b/)
  assert.equal(afterReject.baseOverride, 'saved')
  assert.equal(afterReject.report?.requestedBase, 'saved')
  await worker.deactivate()
})

test('a slower Apply never starts storage.set after a newer same-host lookup enters on the fifth microtask', async () => {
  const { worker, request, events, pendingSlow, slowEntered, pendingLookup, lookupEntered } =
    await mountHeldLookupScenario(failResult('Git rejected b'))

  const slowApply = worker.request('hookah.slop.branch', { ...request, baseOverride: 'slow' })
  await slowEntered.promise
  pendingSlow.resolve(branchReply('slow'))
  await Promise.resolve()
  await Promise.resolve()
  await Promise.resolve()
  await Promise.resolve()
  await Promise.resolve()
  const freshApply = worker.request('hookah.slop.branch', { ...request, baseOverride: 'b' })
  await lookupEntered.promise
  await tick()
  events.push('release:b')
  pendingLookup.resolve(directWorktree)
  await Promise.all([slowApply, freshApply])

  const lookupIndex = events.indexOf('lookup:b')
  const setIndex = events.indexOf('set:slow')
  assert.equal(lookupIndex !== -1 && setIndex > lookupIndex, false)
  await worker.deactivate()
})

test('a newer Apply whose worktree lookup returns undefined releases the older valid Apply promptly', async () => {
  const { worker, request, pendingSlow, slowEntered, pendingLookup, lookupEntered } =
    await mountHeldLookupScenario()

  const slowApply = worker.request('hookah.slop.branch', { ...request, baseOverride: 'slow' })
  await slowEntered.promise
  const freshApply = worker.request('hookah.slop.branch', { ...request, baseOverride: 'b' })
  await lookupEntered.promise
  pendingSlow.resolve(branchReply('slow'))
  await tick()
  pendingLookup.resolve(undefined)
  const [slowResult, freshResult] = await within(Promise.all([slowApply, freshApply]), 'absent-worktree Apply completion')
  const afterRelease = await within(worker.request('hookah.slop.branch', request), 'fresh read after absent worktree')

  assert.equal(freshResult.error, OUTSIDE_PROJECT)
  assert.equal(slowResult.error, null)
  assert.equal(slowResult.baseOverride, 'slow')
  assert.equal(afterRelease.baseOverride, 'slow')
  assert.equal(afterRelease.report?.requestedBase, 'slow')
  await worker.deactivate()
})

test('a newer Apply whose worktree lookup throws releases the older valid Apply promptly', async () => {
  const { worker, request, pendingSlow, slowEntered, pendingLookup, lookupEntered } =
    await mountHeldLookupScenario()

  const slowApply = worker.request('hookah.slop.branch', { ...request, baseOverride: 'slow' })
  await slowEntered.promise
  const freshApply = worker.request('hookah.slop.branch', { ...request, baseOverride: 'b' })
  await lookupEntered.promise
  pendingSlow.resolve(branchReply('slow'))
  await tick()
  pendingLookup.reject(new Error('lookup unavailable'))
  const [slowResult, freshResult] = await within(Promise.all([slowApply, freshApply]), 'thrown-lookup Apply completion')
  const afterRelease = await within(worker.request('hookah.slop.branch', request), 'fresh read after thrown lookup')

  assert.equal(freshResult.error, 'lookup unavailable')
  assert.equal(slowResult.error, null)
  assert.equal(slowResult.baseOverride, 'slow')
  assert.equal(afterRelease.baseOverride, 'slow')
  assert.equal(afterRelease.report?.requestedBase, 'slow')
  await worker.deactivate()
})
