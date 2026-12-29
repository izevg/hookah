import { assert, mockHost, mount, test } from 'orca/testing'
import type { ExecResult } from '../../../src/hookah'
import * as panel from '../../../src/panel'
import type { BranchRequest } from '../../../src/protocol'
import {
  keyedExec, localHookahEntries, mountHookahWorker, okResult, sshKey, tick, workspaceCtx
} from '../../fixtures/hookah'
import { REMOTE_MAIN, remoteTable, SSH_MAIN_WS } from '../../fixtures/remote'
import {
  branchDocument, branchFlags, branchLink, deferred, listing, request, root, sibling, tabs, verifyRender, workspaceId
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
  await siblingLoaded.promise
  await tick()
  const backToFocused = view.press({ type: 'Button', text: 'Back to focused' })
  await backLoaded.promise
  await tick()
  const typeB = view.type(field, 'b')
  await tick()
  const applyB = view.press({ type: 'Button', text: 'Apply' })
  await applyBLoaded.promise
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

async function mountCrossHostCollision(
  localDraftReply: ExecResult | Promise<ExecResult>,
  hooks: { onLocalDraft?: () => void; onBranchDone?: (input: BranchRequest, reply: { baseOverride: string | null }) => void } = {}
) {
  const localRow = { ...SSH_MAIN_WS, name: 'local-main', hostId: 'local', baseRef: 'main' }
  const sshRow = { ...SSH_MAIN_WS, baseRef: 'main' }
  const workspaces: unknown[] = [localRow]
  let currentContext = workspaceCtx(SSH_MAIN_WS.id, 'main', 'local-main')
  const calls: string[] = []
  const localCmd = (base: string) => ['hookah', ...branchFlags(REMOTE_MAIN, base)].join(' ')
  const localDraftCmd = localCmd('local-draft')
  const sshCmd = (base: string) => sshKey('strana-immers', REMOTE_MAIN, 'hookah', ...branchFlags(REMOTE_MAIN, base))
  const table = remoteTable('strana-immers', [{ path: REMOTE_MAIN }], [
    ...localHookahEntries(REMOTE_MAIN),
    [localCmd('main'), okResult(JSON.stringify(branchDocument(REMOTE_MAIN, 'main')))],
    [localDraftCmd, localDraftReply],
    [sshCmd('main'), okResult(JSON.stringify(branchDocument(REMOTE_MAIN, 'main')))],
    [sshCmd('remote-main'), okResult(JSON.stringify(branchDocument(REMOTE_MAIN, 'remote-main')))],
    [sshCmd('local-draft'), okResult(JSON.stringify(branchDocument(REMOTE_MAIN, 'local-draft')))]
  ])
  const { worker } = await mountHookahWorker({
    exec: keyedExec(table, calls, (key) => {
      if (key === localDraftCmd) hooks.onLocalDraft?.()
      return key
    }),
    listing: { truncated: false, workspaces },
    readContext: () => currentContext
  })
  const view = await mount(panel, { host: mockHost({ requests: {
    'hookah.list': (input) => worker.request('hookah.list', input),
    'hookah.inspect': (input) => worker.request('hookah.inspect', input),
    'hookah.slop.branch': async (input: BranchRequest) => {
      const reply = await worker.request('hookah.slop.branch', input)
      hooks.onBranchDone?.(input, reply)
      return reply
    },
    'hookah.slop.refs': (input) => worker.request('hookah.slop.refs', input),
    'hookah.settings.get': () => worker.request('hookah.settings.get')
  } }) })
  const switchToSsh = async (awaitPost = true) => {
    workspaces.splice(0, workspaces.length, sshRow)
    currentContext = workspaceCtx(SSH_MAIN_WS.id, 'main', 'main')
    await worker.request('hookah.slop.branch', {
      workspaceId: SSH_MAIN_WS.id, includeUncommitted: false, baseOverride: 'remote-main'
    })
    const postsBefore = worker.posts.length
    await worker.emit('workspace.changed', { context: currentContext })
    const post = worker.posts.slice(postsBefore).find(({ event }) => event === 'hookah.changed')
    const posted = post === undefined
      ? Promise.resolve()
      : view.post('hookah.changed', post.payload as { workspaceId: string | null; focusChanged?: boolean })
    if (awaitPost) await posted
    return { payload: post?.payload ?? null, posted }
  }
  return { view, worker, calls, sshLocalDraftCmd: sshCmd('local-draft'), switchToSsh }
}

test('focus switch from local to SSH with the same workspace ID clears failed Apply and loads SSH saved base', async () => {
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
  const sshSaved = await worker.request('hookah.slop.branch', { workspaceId: SSH_MAIN_WS.id, includeUncommitted: false })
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

test('stale in-flight local Apply resolving after focus switch to same-ID SSH worktree does not leak local error or Retry', async () => {
  const pendingLocal = deferred<ExecResult>()
  const localEntered = deferred<void>()
  const sshLoaded = deferred<string | null>()
  const { view, worker, switchToSsh } = await mountCrossHostCollision(pendingLocal.promise, {
    onLocalDraft: () => localEntered.resolve(),
    onBranchDone: (input, reply) => { if (input.refresh === true) sshLoaded.resolve(reply.baseOverride) }
  })
  await view.press(branchLink)
  await view.type(field, 'local-draft', { replace: true })
  const applying = view.press({ type: 'Button', text: 'Apply' })
  await localEntered.promise

  const { posted } = await switchToSsh(false)
  const sshBaseBeforeLocalResolve = await sshLoaded.promise
  pendingLocal.resolve({ code: 1, stdout: '', stderr: 'local comparison rejected', failed: null })
  await Promise.all([applying, posted])
  await tick()
  const sshHeading = view.find({ text: 'Resolved base remote-main (abcdef123456)' })
  const draftAfterSettle = view.valueOf(field)
  const leakedError = view.find({ text: /local comparison rejected/ })
  const leakedRetry = view.find({ type: 'Button', text: 'Retry' })
  const sshSaved = await worker.request('hookah.slop.branch', { workspaceId: SSH_MAIN_WS.id, includeUncommitted: false })

  assert.equal(sshBaseBeforeLocalResolve, 'remote-main')
  assert.ok(sshHeading)
  assert.equal(draftAfterSettle, 'remote-main')
  assert.equal(leakedError, null)
  assert.equal(leakedRetry, null)
  assert.equal(sshSaved.baseOverride, 'remote-main')
  await verifyRender(view)
  await worker.deactivate()
})
