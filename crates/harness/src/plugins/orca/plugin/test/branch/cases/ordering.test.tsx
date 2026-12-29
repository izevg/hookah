import { assert, mockHost, mount, test } from 'orca/testing'
import type { OrcaWorkerApi } from 'orca/worker'
import type { ExecResult } from '../../../src/hookah'
import * as panel from '../../../src/panel'
import type { BranchRequest, BranchResponse } from '../../../src/protocol'
import { OUTSIDE_PROJECT } from '../../../src/worker/branch'
import {
  keyedExec, localHookahEntries, mountHookahWorker, okResult, sshKey, tick, workspaceCtx
} from '../../fixtures/hookah'
import { REMOTE_MAIN, remoteTable, SSH_MAIN_WS } from '../../fixtures/remote'
import {
  branchDocument, branchFlags, branchLink, deferred, listing, request, root, sibling, tabs, verifyRender, workspaceId
} from '../fixture'

const field = { type: 'Input', label: 'Base ref override' }
const refreshButton = { type: 'IconButton', label: 'Refresh' }
const localDraftCmd = ['hookah', ...branchFlags(REMOTE_MAIN, 'local-draft')].join(' ')
const sshBranchRequest = { workspaceId: SSH_MAIN_WS.id, hostId: SSH_MAIN_WS.hostId, includeUncommitted: false }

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

function branchHookKey(input: Pick<BranchRequest, 'hostId' | 'baseOverride' | 'refresh'>): string {
  return JSON.stringify([input.hostId ?? null, input.baseOverride ?? null, input.refresh === true])
}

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

type HostCall = OrcaWorkerApi['host']['call']
type HostHook = (call: HostCall, method: string, ...args: unknown[]) => Promise<unknown>

type CrossHostOptions = {
  localDisplayName?: string
  emitInitialFocus?: boolean
  execHooks?: Map<string, () => void>
  branchHooks?: Map<string, (reply: BranchResponse) => void>
  hostHooks?: Map<string, HostHook[]>
}

async function mountCrossHostCollision(
  localDraftReply: ExecResult | Promise<ExecResult>,
  {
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
  let currentContext = workspaceCtx(SSH_MAIN_WS.id, 'main', localDisplayName)
  const calls: string[] = []
  const localCmd = (base: string) => ['hookah', ...branchFlags(REMOTE_MAIN, base)].join(' ')
  const sshCmd = (base: string) => sshKey('strana-immers', REMOTE_MAIN, 'hookah', ...branchFlags(REMOTE_MAIN, base))
  const table = remoteTable('strana-immers', [{ path: REMOTE_MAIN }], [
    ...localHookahEntries(REMOTE_MAIN),
    [localCmd('main'), okResult(JSON.stringify(branchDocument(REMOTE_MAIN, 'main')))],
    [localDraftCmd, localDraftReply],
    [sshCmd('main'), okResult(JSON.stringify(branchDocument(REMOTE_MAIN, 'main')))],
    [sshCmd('remote-main'), okResult(JSON.stringify(branchDocument(REMOTE_MAIN, 'remote-main')))],
    [sshCmd('local-draft'), okResult(JSON.stringify(branchDocument(REMOTE_MAIN, 'local-draft')))]
  ])
  const passThrough: HostHook = (call, method, ...args) =>
    (call as (m: string, ...a: unknown[]) => Promise<unknown>)(method, ...args)
  const { worker } = await mountHookahWorker({
    exec: keyedExec(table, calls, (key) => {
      execHooks.get(key)?.()
      return key
    }),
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
    'hookah.slop.refs': (input) => worker.request('hookah.slop.refs', input),
    'hookah.openFile': (input) => worker.request('hookah.openFile', input),
    'hookah.settings.get': () => worker.request('hookah.settings.get')
  } }) })
  const seedSsh = async (base: string) => {
    const previousRows = [...workspaces]
    const previousContext = currentContext
    workspaces.splice(0, workspaces.length, sshRow)
    currentContext = workspaceCtx(SSH_MAIN_WS.id, 'main', 'main')
    const seeded = await worker.request('hookah.slop.branch', { ...sshBranchRequest, baseOverride: base })
    workspaces.splice(0, workspaces.length, ...previousRows)
    currentContext = previousContext
    return seeded
  }
  const switchListingToSsh = () => {
    workspaces.splice(0, workspaces.length, sshRow)
    currentContext = workspaceCtx(SSH_MAIN_WS.id, 'main', 'main')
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
    view, worker, calls, sshLocalDraftCmd: sshCmd('local-draft'),
    seedSsh, switchListingToSsh, switchToSsh, emitTerminalOnly
  }
}

test('focus switch from local to SSH with identical id, branch, and displayName clears failed Apply and loads SSH saved base', async () => {
  const { view, worker, calls, sshLocalDraftCmd, switchToSsh } = await mountCrossHostCollision({
    code: 1, stdout: '', stderr: 'local comparison rejected', failed: null
  })
  await view.press(branchLink)
  await view.type(field, 'local-draft', { replace: true })
  await view.press({ type: 'Button', text: 'Apply' })
  const localErrorBeforeSwitch = view.find({ text: /local comparison rejected/ })
  const localRetryBeforeSwitch = view.find({ type: 'Button', text: 'Retry' })

  const { payload: forwardedPayload } = await switchToSsh()
  const sshHeadingAfterSwitch = view.find({ text: 'Resolved base remote-main (abcdef123456)' })
  const draftAfterSwitch = view.valueOf(field)
  const errorAfterSwitch = view.find({ text: /local comparison rejected/ })
  const retryAfterSwitch = view.find({ type: 'Button', text: 'Retry' })
  const sshSaved = await worker.request('hookah.slop.branch', sshBranchRequest)
  const sshRanLocalDraft = calls.includes(sshLocalDraftCmd)

  assert.ok(localErrorBeforeSwitch)
  assert.ok(localRetryBeforeSwitch)
  assert.deepEqual(forwardedPayload, { workspaceId: null, focusChanged: true })
  assert.ok(sshHeadingAfterSwitch)
  assert.equal(draftAfterSwitch, 'remote-main')
  assert.equal(errorAfterSwitch, null)
  assert.equal(retryAfterSwitch, null)
  assert.equal(sshSaved.baseOverride, 'remote-main')
  assert.equal(sshSaved.report?.requestedBase, 'remote-main')
  assert.equal(sshRanLocalDraft, false)
  await verifyRender(view)
  await worker.deactivate()
})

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
  await view.press(branchLink)
  await view.type(field, 'local-draft', { replace: true })
  await view.press({ type: 'Button', text: 'Apply' })
  const localErrorBeforePassive = view.find({ text: /local comparison rejected/ })
  const localRetryBeforePassive = view.find({ type: 'Button', text: 'Retry' })

  await seedSsh('remote-main')
  switchListingToSsh()
  await view.post('hookah.changed', { workspaceId: SSH_MAIN_WS.id })
  const sshHeadingAfterPassive = view.find({ text: 'Resolved base remote-main (abcdef123456)' })
  const draftAfterPassive = view.valueOf(field)
  const errorAfterPassive = view.find({ text: /local comparison rejected/ })
  const retryAfterPassive = view.find({ type: 'Button', text: 'Retry' })
  const sshSaved = await worker.request('hookah.slop.branch', sshBranchRequest)
  const sshRanLocalDraft = calls.includes(sshLocalDraftCmd)

  assert.ok(localErrorBeforePassive)
  assert.ok(localRetryBeforePassive)
  assert.ok(sshHeadingAfterPassive)
  assert.equal(draftAfterPassive, 'remote-main')
  assert.equal(errorAfterPassive, null)
  assert.equal(retryAfterPassive, null)
  assert.equal(sshSaved.baseOverride, 'remote-main')
  assert.equal(sshSaved.report?.requestedBase, 'remote-main')
  assert.equal(sshRanLocalDraft, false)
  await verifyRender(view)
  await worker.deactivate()
})
