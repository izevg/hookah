import { assert, mockHost, mount, test } from 'orca/testing'
import type { ExecResult } from '../../../src/hookah'
import * as panel from '../../../src/panel'
import type { BranchRequest } from '../../../src/protocol'
import { keyedExec, mountHookahWorker, okResult, tick, workspaceCtx } from '../../fixtures/hookah'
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
