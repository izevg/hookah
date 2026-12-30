import { assert, mockHost, mount, test } from 'orca/testing'
import type { ExecResult } from '../../../src/hookah'
import * as panel from '../../../src/panel'
import type { BranchRequest, BranchResponse } from '../../../src/protocol'
import { OUTSIDE_PROJECT } from '../../../src/worker/branch'
import { keyedExec, localHookahEntries, mountHookahWorker, okResult, tick, workspaceCtx } from '../../fixtures/hookah'
import { REMOTE_MAIN, remoteTable, SSH_MAIN_WS } from '../../fixtures/remote'
import {
  branchDocument, branchFlags, branchHookKey, branchLink, deferred, listing, localDraftCmd, mountCrossHostCollision,
  request, root, sibling, sshBranchRequest, sshRefsCmd, tabs, verifyRender, within, workspaceId, type HostHook
} from '../fixture'

const field = { type: 'Input', label: 'Base ref override' }
const refreshButton = { type: 'IconButton', label: 'Refresh' }

async function mountPanelWithWorker(
  pendingSlow: ReturnType<typeof deferred<ExecResult>>,
  signals: (() => void)[]
) {
  const focusedWs = {
    id: workspaceId, projectId: 'p', kind: 'worktree', name: 'feature', branch: 'feature',
    path: root, hostId: 'local'
  }
  const siblingWs = { ...focusedWs, id: sibling.workspaceId, name: sibling.name, path: sibling.path }
  const calls: string[] = []
  const cmd = (path: string, base: string) => ['hookah', ...branchFlags(path, base)].join(' ')
  const metadata = 'orca worktree list --environment local --repo id:p --json'
  const table = new Map<string, ExecResult | Promise<ExecResult>>([
    ['hookah --version', okResult('hookah 0.9.0')],
    [metadata, okResult(JSON.stringify({ result: { worktrees: [
      { ...focusedWs, baseRef: 'main' },
      { ...siblingWs, baseRef: 'main' }
    ] } }))],
    [cmd(root, 'main'), okResult(JSON.stringify(branchDocument(root, 'main')))],
    [cmd(root, 'slow'), pendingSlow.promise],
    [cmd(root, 'b'), okResult(JSON.stringify(branchDocument(root, 'b')))],
    [cmd(sibling.path, 'main'), okResult(JSON.stringify(branchDocument(sibling.path, 'main')))]
  ])
  const { worker } = await mountHookahWorker({
    exec: keyedExec(table, calls),
    listing: { truncated: false, workspaces: [focusedWs, siblingWs] },
    readContext: workspaceCtx(workspaceId, 'feature', 'feature')
  })
  const view = await mount(panel, { host: mockHost({ requests: {
    'hookah.list': () => listing,
    'hookah.inspect': () => ({ worktree: sibling, error: null }),
    'hookah.slop.branch': async (input: BranchRequest) => {
      const done = signals.shift()
      const reply = await worker.request('hookah.slop.branch', input)
      done?.()
      return reply
    },
    'hookah.slop.refs': () => ({ refs: ['main', 'b', 'slow'], error: null }),
    'hookah.settings.get': () => ({
      hookahPath: 'hookah', setup: 'suggest', checkTimeoutSeconds: 300, wslDistro: '', remoteHosts: ''
    })
  } }) })
  return { view, worker }
}

test('late Apply from before a sibling round trip cannot overwrite a newer saved base on Refresh', async () => {
  const pendingSlow = deferred<ExecResult>()
  const siblingLoaded = deferred<void>()
  const backLoaded = deferred<void>()
  const applyBLoaded = deferred<void>()
  const { view, worker } = await mountPanelWithWorker(pendingSlow, [
    () => {},
    () => {},
    () => siblingLoaded.resolve(),
    () => backLoaded.resolve(),
    () => applyBLoaded.resolve()
  ])

  await view.press(branchLink)
  await view.type(field, 'slow')
  const slowApply = view.press({ type: 'Button', text: 'Apply' })
  await tick()
  const toWorktrees = view.select(tabs, 'worktrees')
  await tick()
  const pickSibling = view.press({ type: 'ListItem', label: sibling.name })
  await tick()
  const toSlop = view.select(tabs, 'slop')
  await within(siblingLoaded.promise, 'sibling branch load')
  await tick()
  const backToFocused = view.press({ type: 'Button', text: 'Back to focused' })
  await within(backLoaded.promise, 'focused branch reload')
  await tick()
  const typeB = view.type(field, 'b')
  await tick()
  const applyB = view.press({ type: 'Button', text: 'Apply' })
  await within(applyBLoaded.promise, 'Apply b completion')
  await tick()
  const visibleBeforeRelease = view.find({ text: 'Resolved base b (abcdef123456)' })
  const savedBeforeRelease = await worker.request('hookah.slop.branch', request)

  pendingSlow.resolve(okResult(JSON.stringify(branchDocument(root, 'slow'))))
  await Promise.all([slowApply, toWorktrees, pickSibling, toSlop, backToFocused, typeB, applyB])
  await tick()
  await view.press(refreshButton)
  const savedAfterRelease = await worker.request('hookah.slop.branch', request)

  assert.ok(visibleBeforeRelease)
  assert.equal(savedBeforeRelease.baseOverride, 'b')
  assert.equal(savedAfterRelease.baseOverride, 'b')
  assert.equal(view.valueOf(field), 'b')
  assert.ok(view.find({ text: 'Resolved base b (abcdef123456)' }))
  await verifyRender(view)
  await worker.deactivate()
})

async function applyLocalDraft(view: Awaited<ReturnType<typeof mount>>) {
  await view.press(branchLink)
  await view.type(field, 'local-draft', { replace: true })
  await view.press({ type: 'Button', text: 'Apply' })
  return {
    localError: view.find({ text: /local comparison rejected/ }),
    localRetry: view.find({ type: 'Button', text: 'Retry' })
  }
}

async function readSshState(
  view: Awaited<ReturnType<typeof mount>>,
  worker: Awaited<ReturnType<typeof mountHookahWorker>>['worker'],
  calls: string[],
  sshLocalDraftCmd: string
) {
  const sshSaved = await worker.request('hookah.slop.branch', sshBranchRequest)
  return {
    sshHeading: view.find({ text: 'Resolved base remote-main (abcdef123456)' }),
    draft: view.valueOf(field),
    leakedError: view.find({ text: /local comparison rejected/ }),
    leakedRetry: view.find({ type: 'Button', text: 'Retry' }),
    sshSaved,
    sshRanLocalDraft: calls.includes(sshLocalDraftCmd)
  }
}

for (const [label, contextWorkspaceId] of [
  ['plain workspaceId', SSH_MAIN_WS.id],
  ['composite projectId::path workspaceId', `repo-a::${REMOTE_MAIN}`]
] as const) {
  test(`focus switch from local to SSH with ${label} clears failed Apply and loads SSH saved base`, async () => {
    const { view, worker, calls, sshLocalDraftCmd, switchToSsh } = await mountCrossHostCollision(
      { code: 1, stdout: '', stderr: 'local comparison rejected', failed: null },
      { contextWorkspaceId }
    )
    const before = await applyLocalDraft(view)

    const { payload: forwardedPayload } = await switchToSsh()
    const after = await readSshState(view, worker, calls, sshLocalDraftCmd)

    assert.ok(before.localError)
    assert.ok(before.localRetry)
    assert.deepEqual(forwardedPayload, { workspaceId: null, focusChanged: true })
    assert.ok(after.sshHeading)
    assert.equal(after.draft, 'remote-main')
    assert.equal(after.leakedError, null)
    assert.equal(after.leakedRetry, null)
    assert.equal(after.sshSaved.baseOverride, 'remote-main')
    assert.equal(after.sshSaved.report?.requestedBase, 'remote-main')
    assert.equal(after.sshRanLocalDraft, false)
    await verifyRender(view)
    await worker.deactivate()
  })
}

test('terminal-only workspace.changed on unchanged host, id, branch, and displayName is suppressed', async () => {
  const { view, worker, switchToSsh, emitTerminalOnly } = await mountCrossHostCollision(
    okResult(JSON.stringify(branchDocument(REMOTE_MAIN, 'local-draft')))
  )

  const localTerminalPosts = await emitTerminalOnly()
  const { payload: switchPayload } = await switchToSsh()
  const sshTerminalPosts = await emitTerminalOnly()

  assert.deepEqual(localTerminalPosts, [])
  assert.deepEqual(switchPayload, { workspaceId: null, focusChanged: true })
  assert.deepEqual(sshTerminalPosts, [])
  await verifyRender(view)
  await worker.deactivate()
})

test('stale in-flight local Apply resolving after focus switch to same-ID SSH worktree does not leak local error or Retry', async () => {
  const pendingLocal = deferred<ExecResult>()
  const localEntered = deferred<void>()
  const sshLoaded = deferred<string | null>()
  const { view, worker, switchToSsh } = await mountCrossHostCollision(pendingLocal.promise, {
    execHooks: new Map([[localDraftCmd, () => localEntered.resolve()]]),
    branchHooks: new Map([[
      branchHookKey({ hostId: SSH_MAIN_WS.hostId, refresh: true }),
      (reply) => sshLoaded.resolve(reply.baseOverride)
    ]])
  })
  await view.press(branchLink)
  await view.type(field, 'local-draft', { replace: true })
  const applying = view.press({ type: 'Button', text: 'Apply' })
  await within(localEntered.promise, 'local Apply command entry')

  const { posted } = await switchToSsh(false)
  const sshBaseBeforeLocalResolve = await within(sshLoaded.promise, 'SSH reload after focus switch')
  pendingLocal.resolve({ code: 1, stdout: '', stderr: 'local comparison rejected', failed: null })
  await Promise.all([applying, posted])
  await tick()
  const sshHeading = view.find({ text: 'Resolved base remote-main (abcdef123456)' })
  const draftAfterSettle = view.valueOf(field)
  const leakedError = view.find({ text: /local comparison rejected/ })
  const leakedRetry = view.find({ type: 'Button', text: 'Retry' })
  const sshSaved = await worker.request('hookah.slop.branch', sshBranchRequest)

  assert.equal(sshBaseBeforeLocalResolve, 'remote-main')
  assert.ok(sshHeading)
  assert.equal(draftAfterSettle, 'remote-main')
  assert.equal(leakedError, null)
  assert.equal(leakedRetry, null)
  assert.equal(sshSaved.baseOverride, 'remote-main')
  await verifyRender(view)
  await worker.deactivate()
})

test('in-flight local Apply paused during host lookup is rejected as stale and cannot write into SSH storage', async () => {
  const lookupEntered = deferred<void>()
  const releaseLookup = deferred<void>()
  const localApplyReply = deferred<BranchResponse>()
  const sshLoaded = deferred<BranchResponse>()
  const readContextHooks: HostHook[] = []
  const { view, worker, calls, sshLocalDraftCmd, seedSsh, switchToSsh } = await mountCrossHostCollision(
    okResult(JSON.stringify(branchDocument(REMOTE_MAIN, 'local-draft'))),
    {
      hostHooks: new Map([['workspace.readContext', readContextHooks]]),
      branchHooks: new Map([
        [branchHookKey({ hostId: 'local', baseOverride: 'local-draft', refresh: false }), (reply) => localApplyReply.resolve(reply)],
        [branchHookKey({ hostId: SSH_MAIN_WS.hostId, refresh: true }), (reply) => sshLoaded.resolve(reply)]
      ])
    }
  )
  await seedSsh('remote-main')
  await view.press(branchLink)
  await view.type(field, 'local-draft', { replace: true })
  readContextHooks.push(async (call) => {
    const captured = await call('workspace.readContext')
    lookupEntered.resolve()
    await releaseLookup.promise
    return captured
  })

  const applying = view.press({ type: 'Button', text: 'Apply' })
  await within(lookupEntered.promise, 'local Apply readContext lookup')
  const { posted } = await switchToSsh(false, false)
  const sshReload = await within(sshLoaded.promise, 'SSH reload after focus switch')
  releaseLookup.resolve()
  const staleReply = await within(localApplyReply.promise, 'stale local Apply rejection')
  await Promise.all([applying, posted])
  await tick()
  const callsBeforeStaleAux = calls.length
  const staleRefs = await worker.request('hookah.slop.refs', { workspaceId: SSH_MAIN_WS.id, hostId: 'local' })
  const staleOpen = await worker.request('hookah.openFile', {
    workspaceId: SSH_MAIN_WS.id, hostId: 'local', path: 'src/app.rs', line: 5, column: 7
  })
  const callsAfterStaleAux = calls.slice(callsBeforeStaleAux)
  const sshHeading = view.find({ text: 'Resolved base remote-main (abcdef123456)' })
  const draftAfterSettle = view.valueOf(field)
  const sshSaved = await worker.request('hookah.slop.branch', sshBranchRequest)

  assert.equal(sshReload.baseOverride, 'remote-main')
  assert.equal(staleReply.error, OUTSIDE_PROJECT)
  assert.equal(calls.includes(sshLocalDraftCmd), false)
  assert.equal(staleRefs.error, OUTSIDE_PROJECT)
  assert.equal(staleOpen.error, OUTSIDE_PROJECT)
  assert.deepEqual(callsAfterStaleAux, [])
  assert.ok(sshHeading)
  assert.equal(draftAfterSettle, 'remote-main')
  assert.equal(sshSaved.baseOverride, 'remote-main')
  assert.equal(sshSaved.report?.requestedBase, 'remote-main')
  await verifyRender(view)
  await worker.deactivate()
})

test('passive invalidation after same-ID local to SSH transition reloads SSH base and drops local draft, error, and Retry', async () => {
  const { view, worker, calls, sshLocalDraftCmd, seedSsh, switchListingToSsh } = await mountCrossHostCollision({
    code: 1, stdout: '', stderr: 'local comparison rejected', failed: null
  })
  const before = await applyLocalDraft(view)

  await seedSsh('remote-main')
  switchListingToSsh()
  await view.post('hookah.changed', { workspaceId: SSH_MAIN_WS.id })
  const after = await readSshState(view, worker, calls, sshLocalDraftCmd)

  assert.ok(before.localError)
  assert.ok(before.localRetry)
  assert.ok(after.sshHeading)
  assert.equal(after.draft, 'remote-main')
  assert.equal(after.leakedError, null)
  assert.equal(after.leakedRetry, null)
  assert.equal(after.sshSaved.baseOverride, 'remote-main')
  assert.equal(after.sshSaved.report?.requestedBase, 'remote-main')
  assert.equal(after.sshRanLocalDraft, false)
  await verifyRender(view)
  await worker.deactivate()
})

test('cold-cache stale local branch and refs requests on an SSH worktree reject without remote discovery', async () => {
  const calls: string[] = []
  const workspaces: unknown[] = []
  let currentContext: ReturnType<typeof workspaceCtx> | null = null
  const { worker } = await mountHookahWorker({
    exec: keyedExec(remoteTable('strana-immers', [{ path: REMOTE_MAIN }]), calls),
    listing: { truncated: false, workspaces },
    readContext: () => currentContext
  })
  workspaces.push({ ...SSH_MAIN_WS, baseRef: 'main' })
  currentContext = workspaceCtx(SSH_MAIN_WS.id, 'main', 'main')

  const staleBranch = await worker.request('hookah.slop.branch', {
    workspaceId: SSH_MAIN_WS.id, hostId: 'local', includeUncommitted: false, baseOverride: 'local-draft'
  })
  const staleRefs = await worker.request('hookah.slop.refs', {
    workspaceId: SSH_MAIN_WS.id, hostId: 'local'
  })

  assert.equal(staleBranch.error, OUTSIDE_PROJECT)
  assert.equal(staleRefs.error, OUTSIDE_PROJECT)
  assert.deepEqual(calls, [])
  await worker.deactivate()
})

test('out-of-order workspace.changed lookup completing late does not overwrite newer SSH focus', async () => {
  const listEntered = deferred<void>()
  const releaseOldList = deferred<void>()
  const listHooks: HostHook[] = []
  const { view, worker, switchListingToSsh, emitTerminalOnly } = await mountCrossHostCollision(
    okResult(JSON.stringify(branchDocument(REMOTE_MAIN, 'local-draft'))),
    { hostHooks: new Map([['workspace.list', listHooks]]) }
  )
  listHooks.push(async (call) => {
    const snapshot = await call('workspace.list') as { truncated: boolean; workspaces: unknown[] }
    const frozen = { ...snapshot, workspaces: [...snapshot.workspaces] }
    listEntered.resolve()
    await releaseOldList.promise
    return frozen
  })
  const postsBefore = worker.posts.length

  const olderEvent = worker.emit('workspace.changed', { context: workspaceCtx(SSH_MAIN_WS.id, 'main', 'main') })
  await within(listEntered.promise, 'older workspace.list lookup')
  switchListingToSsh()
  await worker.emit('workspace.changed', { context: workspaceCtx(SSH_MAIN_WS.id, 'main', 'main') })
  releaseOldList.resolve()
  await within(olderEvent, 'older workspace.changed completion')
  await emitTerminalOnly()
  const changedPosts = worker.posts
    .slice(postsBefore)
    .filter(({ event }) => event === 'hookah.changed')
    .map(({ payload }) => payload)

  assert.deepEqual(changedPosts, [{ workspaceId: null, focusChanged: true }])
  await verifyRender(view)
  await worker.deactivate()
})

async function focusPostsAfterFieldChange(patch: Partial<typeof SSH_MAIN_WS>) {
  const row = { ...SSH_MAIN_WS, hostId: 'local' }
  const workspaces = [row]
  const ctx = workspaceCtx(row.id, row.branch, row.name)
  const { worker } = await mountHookahWorker({
    exec: keyedExec(new Map(localHookahEntries(row.path)), []),
    listing: { truncated: false, workspaces },
    readContext: ctx
  })
  await worker.emit('workspace.changed', { context: ctx })
  const postsBefore = worker.posts.length
  workspaces.splice(0, workspaces.length, { ...row, ...patch })
  await worker.emit('workspace.changed', { context: ctx })
  const changedPosts = worker.posts
    .slice(postsBefore)
    .filter(({ event }) => event === 'hookah.changed')
    .map(({ payload }) => payload)
  await worker.deactivate()
  return changedPosts
}

test('workspace.changed emits focusChanged when only projectId changes under unchanged host, id, branch, and displayName', async () => {
  const changedPosts = await focusPostsAfterFieldChange({ projectId: 'repo-b' })

  assert.deepEqual(changedPosts, [{ workspaceId: null, focusChanged: true }])
})

test('workspace.changed emits focusChanged when only path changes under unchanged host, id, branch, and displayName', async () => {
  const changedPosts = await focusPostsAfterFieldChange({ path: '/srv/repo-b/main' })

  assert.deepEqual(changedPosts, [{ workspaceId: null, focusChanged: true }])
})

test('Browse branches after switching to SSH requests remote refs with SSH hostId and renders remote-only option', async () => {
  const { view, worker, calls, refRequests, switchToSsh } = await mountCrossHostCollision(
    okResult(JSON.stringify(branchDocument(REMOTE_MAIN, 'local-draft')))
  )
  await view.press(branchLink)
  await switchToSsh()

  await view.press({ type: 'Button', text: 'Browse branches' })
  const remoteOption = view.find({ type: 'ListItem', label: 'remote-only' })

  assert.deepEqual(refRequests, [{ workspaceId: SSH_MAIN_WS.id, hostId: SSH_MAIN_WS.hostId }])
  assert.equal(calls.filter((entry) => entry === sshRefsCmd).length, 1)
  assert.ok(remoteOption)
  await verifyRender(view)
  await worker.deactivate()
})
