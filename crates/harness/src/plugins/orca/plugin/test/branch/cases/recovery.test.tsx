import { assert, test } from 'orca/testing'
import type { BranchResponse, WorktreeList } from '../../../src/protocol'
import { tick } from '../../fixtures/hookah'
import {
  branchLink, deferred, empty, listing, mountBranch, request, response, root, sibling, tabs, verifyRender, workspaceId
} from '../fixture'

const field = { type: 'Input', label: 'Base ref override' }
const refreshButton = { type: 'IconButton', label: 'Refresh' }
const uncommittedCheckbox = { type: 'Checkbox', label: 'Include uncommitted changes' }
const siblingRequest = { ...request, workspaceId: sibling.workspaceId }

test('focused hidden Refresh survives a global hookah.changed and sibling Branch visit', async () => {
  const siblingRefresh = { ...siblingRequest, refresh: true }
  const focusedRefresh = { ...request, refresh: true }
  const { view, requests } = await mountBranch([
    [request, response('old')],
    [siblingRefresh, response('sibling-fresh', sibling.path)],
    [focusedRefresh, response('focused-fresh')]
  ])
  await view.press(branchLink)
  await view.select(tabs, 'overview')

  await view.press(refreshButton)
  await view.post('hookah.changed', { workspaceId: null })
  await view.select(tabs, 'worktrees')
  await view.press({ type: 'ListItem', label: sibling.name })
  await view.select(tabs, 'slop')
  await view.press({ type: 'Button', text: 'Back to focused' })

  assert.deepEqual(requests, [request, siblingRefresh, focusedRefresh])
  assert.ok(view.find({ text: 'Resolved base focused-fresh (abcdef123456)' }))
  await verifyRender(view)
})

test('focused hidden Refresh after a global hookah.changed still refreshes focused after visiting a sibling', async () => {
  const siblingRefresh = { ...siblingRequest, refresh: true }
  const focusedRefresh = { ...request, refresh: true }
  const { view, requests } = await mountBranch([
    [request, response('old')],
    [siblingRefresh, response('sibling-fresh', sibling.path)],
    [focusedRefresh, response('focused-fresh')]
  ])
  await view.press(branchLink)
  await view.select(tabs, 'overview')

  await view.post('hookah.changed', { workspaceId: null })
  await view.press(refreshButton)
  await view.select(tabs, 'worktrees')
  await view.press({ type: 'ListItem', label: sibling.name })
  await view.select(tabs, 'slop')
  await view.press({ type: 'Button', text: 'Back to focused' })

  assert.deepEqual(requests, [request, siblingRefresh, focusedRefresh])
  assert.ok(view.find({ text: 'Resolved base focused-fresh (abcdef123456)' }))
  await verifyRender(view)
})

test('manual Refresh still forces focused after consuming a global hookah.changed and visiting a sibling', async () => {
  const focusedRefresh = { ...request, refresh: true }
  const siblingRefresh = { ...siblingRequest, refresh: true }
  const { view, requests, setBranch } = await mountBranch([
    [request, response('old')],
    [focusedRefresh, response('after-global')],
    [siblingRefresh, response('sibling-fresh', sibling.path)]
  ])
  await view.press(branchLink)
  await view.post('hookah.changed', { workspaceId: null })
  await view.select(tabs, 'worktrees')
  await view.press({ type: 'ListItem', label: sibling.name })
  await view.select(tabs, 'slop')
  await view.press({ type: 'Button', text: 'Back to focused' })

  setBranch(focusedRefresh, response('after-refresh'))
  await view.press(refreshButton)

  assert.deepEqual(requests, [request, focusedRefresh, siblingRefresh, request, focusedRefresh])
  assert.ok(view.find({ text: 'Resolved base after-refresh (abcdef123456)' }))
  await verifyRender(view)
})

test('same-workspace hookah.changed still refreshes focused after consuming a global hookah.changed', async () => {
  const focusedRefresh = { ...request, refresh: true }
  const { view, requests, setBranch } = await mountBranch([
    [request, response('old')],
    [focusedRefresh, response('after-global')]
  ])
  await view.press(branchLink)
  await view.post('hookah.changed', { workspaceId: null })

  setBranch(focusedRefresh, response('after-focused-event'))
  await view.post('hookah.changed', { workspaceId })

  assert.deepEqual(requests, [request, focusedRefresh, focusedRefresh])
  assert.ok(view.find({ text: 'Resolved base after-focused-event (abcdef123456)' }))
  await verifyRender(view)
})

test('switching to a sibling during a delayed manual Refresh list keeps refresh scoped to the focused worktree', async () => {
  const pendingList = deferred<WorktreeList>()
  const focusedRefresh = { ...request, refresh: true }
  const { view, requests, setList } = await mountBranch([
    [request, response('old')],
    [siblingRequest, response('sibling-base', sibling.path)],
    [focusedRefresh, response('focused-fresh')]
  ])
  await view.press(branchLink)

  setList(pendingList.promise)
  const refreshing = view.press(refreshButton)
  await tick()
  setList(listing)
  const toWorktrees = view.select(tabs, 'worktrees')
  await tick()
  const pickSibling = view.press({ type: 'ListItem', label: sibling.name })
  await tick()
  const toSlop = view.select(tabs, 'slop')
  await tick()
  const whileListPending = [...requests]

  pendingList.resolve(listing)
  await Promise.all([refreshing, toWorktrees, pickSibling, toSlop])
  await tick()
  const beforeReturn = [...requests]

  await view.press({ type: 'Button', text: 'Back to focused' })

  assert.deepEqual(whileListPending, [request, siblingRequest])
  assert.deepEqual(beforeReturn, [request, siblingRequest])
  assert.deepEqual(requests, [request, siblingRequest, focusedRefresh])
  assert.ok(view.find({ text: 'Resolved base focused-fresh (abcdef123456)' }))
  await verifyRender(view)
})

async function runDelayedRefresh(refreshReply: BranchResponse) {
  const pendingOpen = deferred<BranchResponse>()
  const pendingList = deferred<WorktreeList>()
  const refresh = { ...request, refresh: true }
  const { view, requests, setList } = await mountBranch([
    [request, pendingOpen.promise],
    [refresh, refreshReply]
  ])
  const opening = view.press(branchLink)
  await tick()

  setList(pendingList.promise)
  const refreshing = view.press(refreshButton)
  await tick()
  setList(listing)
  pendingOpen.resolve(response('old'))
  await tick()
  await tick()
  const beforeListSettled = [...requests]

  pendingList.resolve(listing)
  await Promise.all([opening, refreshing])
  await tick()
  return { view, requests, beforeListSettled, refresh }
}

test('delayed hookah.list completing after a failed queued Refresh leaves the error visible without a second forced call', async () => {
  const { view, requests, beforeListSettled, refresh } = await runDelayedRefresh({
    ...empty, baseOverride: 'old', error: 'Comparison timed out'
  })

  assert.deepEqual(beforeListSettled, [request, refresh])
  assert.deepEqual(requests, [request, refresh])
  assert.ok(view.find({ text: /Comparison timed out/ }))
  assert.ok(view.find({ type: 'Button', text: 'Retry' }))
  await verifyRender(view)
})

test('delayed hookah.list completing after a succeeded queued Refresh does not issue a second forced call', async () => {
  const { view, requests, beforeListSettled, refresh } = await runDelayedRefresh(response('updated'))

  assert.deepEqual(beforeListSettled, [request, refresh])
  assert.deepEqual(requests, [request, refresh])
  assert.ok(view.find({ text: 'Resolved base updated (abcdef123456)' }))
  await verifyRender(view)
})

test('Retry after a failed working-tree Apply replays includeUncommitted true and renders the working-tree report', async () => {
  const workingMain = { ...request, includeUncommitted: true }
  const applyStack = { ...workingMain, baseOverride: 'stack' }
  const retryStack = { ...applyStack, refresh: true }
  const { view, requests } = await mountBranch([
    [request, response('main')],
    [workingMain, response('main', root, true)],
    [applyStack, { ...empty, baseOverride: 'main', error: 'Comparison timed out' }],
    [retryStack, response('stack', root, true)]
  ])
  await view.press(branchLink)
  await view.toggle(uncommittedCheckbox)
  await view.type(field, 'stack', { replace: true })
  await view.press({ type: 'Button', text: 'Apply' })
  const errorCallout = view.find({ text: /Comparison timed out/ })

  await view.press({ type: 'Button', text: 'Retry' })

  assert.ok(errorCallout)
  assert.deepEqual(requests, [request, workingMain, applyStack, retryStack])
  assert.ok(view.find({ text: 'Resolved base stack (abcdef123456)' }))
  assert.ok(view.find({ text: 'Working tree' }))
  assert.equal(view.valueOf(uncommittedCheckbox), true)
  assert.equal(view.valueOf(field), 'stack')
  await verifyRender(view)
})

async function mountFailedApply() {
  const applyStack = { ...request, baseOverride: 'stack' }
  const mounted = await mountBranch([
    [request, response('main')],
    [applyStack, { ...empty, baseOverride: 'main', error: 'Comparison timed out' }],
    [{ ...request, refresh: true }, response('main')]
  ])
  await mounted.view.press(branchLink)
  await mounted.view.type(field, 'stack', { replace: true })
  await mounted.view.press({ type: 'Button', text: 'Apply' })
  return { ...mounted, applyStack }
}

test('returning from Settings to Slop after a failed Apply keeps the error and Retry without comparing main', async () => {
  const { view, requests, applyStack } = await mountFailedApply()
  await view.select(tabs, 'settings')

  await view.select(tabs, 'slop')

  assert.deepEqual(requests, [request, applyStack])
  assert.ok(view.find({ text: /Comparison timed out/ }))
  assert.ok(view.find({ type: 'Button', text: 'Retry' }))
  assert.equal(view.valueOf(field), 'stack')
  await verifyRender(view)
})

test('Retry success preserves a newer typed draft edited before Retry while Reset still clears it', async () => {
  const applyStack = { ...request, baseOverride: 'stack' }
  const retryStack = { ...applyStack, refresh: true }
  const resetBase = { ...request, baseOverride: null }
  const { view, requests } = await mountBranch([
    [request, response('main')],
    [applyStack, { ...empty, baseOverride: 'main', error: 'Comparison timed out' }],
    [retryStack, response('stack')],
    [resetBase, empty]
  ])
  await view.press(branchLink)
  await view.type(field, 'stack', { replace: true })
  await view.press({ type: 'Button', text: 'Apply' })
  await view.type(field, 'next-draft', { replace: true })

  await view.press({ type: 'Button', text: 'Retry' })
  const draftAfterRetry = view.valueOf(field)
  const headingAfterRetry = view.find({ text: 'Resolved base stack (abcdef123456)' })
  await view.press({ type: 'Button', text: 'Reset' })
  const draftAfterReset = view.valueOf(field)

  assert.deepEqual(requests, [request, applyStack, retryStack, resetBase])
  assert.ok(headingAfterRetry)
  assert.equal(draftAfterRetry, 'next-draft')
  assert.equal(draftAfterReset, '')
  await verifyRender(view)
})

test('Retry success preserves a newer picker-selected draft chosen before Retry', async () => {
  const applyStack = { ...request, baseOverride: 'stack' }
  const retryStack = { ...applyStack, refresh: true }
  const { view, requests } = await mountBranch(
    [
      [request, response('main')],
      [applyStack, { ...empty, baseOverride: 'main', error: 'Comparison timed out' }],
      [retryStack, response('stack')]
    ],
    { worktree: sibling, error: null },
    new Map([[workspaceId, { refs: ['main', 'next-draft', 'stack'], error: null }]])
  )
  await view.press(branchLink)
  await view.type(field, 'stack', { replace: true })
  await view.press({ type: 'Button', text: 'Apply' })
  await view.press({ type: 'Button', text: 'Browse branches' })
  await view.press({ type: 'ListItem', label: 'next-draft' })

  await view.press({ type: 'Button', text: 'Retry' })

  assert.deepEqual(requests, [request, applyStack, retryStack])
  assert.ok(view.find({ text: 'Resolved base stack (abcdef123456)' }))
  assert.equal(view.valueOf(field), 'next-draft')
  await verifyRender(view)
})

test('passive hookah.changed while Branch is visible preserves a failed Apply error, draft, and Retry', async () => {
  const { view, requests, applyStack } = await mountFailedApply()

  await view.post('hookah.changed', { workspaceId })

  assert.deepEqual(requests, [request, applyStack])
  assert.ok(view.find({ text: /Comparison timed out/ }))
  assert.ok(view.find({ type: 'Button', text: 'Retry' }))
  assert.equal(view.valueOf(field), 'stack')
  await verifyRender(view)
})

test('passive hookah.changed while on Settings preserves a failed Apply across returning to Slop', async () => {
  const { view, requests, applyStack } = await mountFailedApply()
  await view.select(tabs, 'settings')
  await view.post('hookah.changed', { workspaceId })

  await view.select(tabs, 'slop')

  assert.deepEqual(requests, [request, applyStack])
  assert.ok(view.find({ text: /Comparison timed out/ }))
  assert.ok(view.find({ type: 'Button', text: 'Retry' }))
  assert.equal(view.valueOf(field), 'stack')
  await verifyRender(view)
})

test('manual Refresh on sibling Slop does not reload the focused worktree branch refs', async () => {
  const siblingRefresh = { ...siblingRequest, refresh: true }
  const { view, requests, refRequests } = await mountBranch([
    [request, response('main')],
    [siblingRequest, response('sibling-base', sibling.path)],
    [siblingRefresh, response('sibling-fresh', sibling.path)]
  ])
  await view.press(branchLink)
  await view.press({ type: 'Button', text: 'Browse branches' })
  await view.select(tabs, 'worktrees')
  await view.press({ type: 'ListItem', label: sibling.name })
  await view.select(tabs, 'slop')

  await view.press(refreshButton)

  assert.deepEqual(requests, [request, siblingRequest, siblingRefresh])
  assert.deepEqual(refRequests, [{ workspaceId, hostId: 'local' }])
  await verifyRender(view)
})

test('manual Refresh on sibling Overview does not reload the focused worktree branch refs', async () => {
  const { view, refRequests } = await mountBranch([[request, response('main')]])
  await view.press(branchLink)
  await view.press({ type: 'Button', text: 'Browse branches' })
  await view.select(tabs, 'worktrees')
  await view.press({ type: 'ListItem', label: sibling.name })

  await view.press(refreshButton)

  assert.deepEqual(refRequests, [{ workspaceId, hostId: 'local' }])
  await verifyRender(view)
})

test('visiting a sibling and returning to focused clears a stale picker query so main is visible on reopen', async () => {
  const { view } = await mountBranch([
    [request, response('main')],
    [siblingRequest, response('sibling-base', sibling.path)]
  ])
  await view.press(branchLink)
  await view.press({ type: 'Button', text: 'Browse branches' })
  await view.type(field, 'absent-query', { replace: true })
  await view.select(tabs, 'worktrees')
  await view.press({ type: 'ListItem', label: sibling.name })
  await view.select(tabs, 'slop')
  await view.press({ type: 'Button', text: 'Back to focused' })
  const browseButton = view.find({ type: 'Button', text: 'Browse branches' })

  await view.press({ type: 'Button', text: 'Browse branches' })

  assert.ok(browseButton)
  assert.equal(view.valueOf(field), 'main')
  assert.ok(view.find({ type: 'ListItem', label: 'main' }))
  await verifyRender(view)
})

test('passive hookah.changed while Branch is visible recovers an ordinary load error', async () => {
  const refresh = { ...request, refresh: true }
  const { view, requests } = await mountBranch([
    [request, { ...empty, error: 'Hookah unavailable' }],
    [refresh, response('recovered')]
  ])
  await view.press(branchLink)
  const initialError = view.find({ text: /Hookah unavailable/ })
  const initialRetry = view.find({ type: 'Button', text: 'Retry' })

  await view.post('hookah.changed', { workspaceId })

  assert.ok(initialError)
  assert.ok(initialRetry)
  assert.deepEqual(requests, [request, refresh])
  assert.ok(view.find({ text: 'Resolved base recovered (abcdef123456)' }))
  assert.equal(view.find({ type: 'Button', text: 'Retry' }), null)
  await verifyRender(view)
})

test('Reset clears and closes an open branch picker with an unmatched search query', async () => {
  const applyStack = { ...request, baseOverride: 'stack' }
  const resetBase = { ...request, baseOverride: null, refresh: true }
  const { view, requests } = await mountBranch(
    [
      [request, response('main')],
      [applyStack, { ...empty, baseOverride: 'main', error: 'Comparison timed out' }],
      [resetBase, { ...response('main'), detectedBase: 'main', baseOverride: null }]
    ],
    { worktree: sibling, error: null },
    new Map([[workspaceId, { refs: ['main', 'topic/fix'], error: null }]])
  )
  await view.press(branchLink)
  await view.type(field, 'stack', { replace: true })
  await view.press({ type: 'Button', text: 'Apply' })
  await view.post('hookah.changed', { workspaceId })
  await view.press({ type: 'Button', text: 'Browse branches' })
  await view.type(field, 'absent-query', { replace: true })
  const noMatchesBeforeReset = view.find({ text: /No matching branches/ })

  await view.press({ type: 'Button', text: 'Reset' })
  const draftAfterReset = view.valueOf(field)
  const browseAfterReset = view.find({ type: 'Button', text: 'Browse branches' })
  const noMatchesAfterReset = view.find({ text: /No matching branches/ })
  const resolvedAfterReset = view.find({ text: 'Resolved base main (abcdef123456)' })
  const errorAfterReset = view.find({ text: /Branch comparison unavailable/ })
  const retryAfterReset = view.find({ type: 'Button', text: 'Retry' })

  await view.press({ type: 'Button', text: 'Browse branches' })

  assert.deepEqual(requests, [request, applyStack, resetBase])
  assert.ok(noMatchesBeforeReset)
  assert.equal(draftAfterReset, '')
  assert.ok(browseAfterReset)
  assert.equal(noMatchesAfterReset, null)
  assert.ok(resolvedAfterReset)
  assert.equal(errorAfterReset, null)
  assert.equal(retryAfterReset, null)
  assert.ok(view.find({ type: 'ListItem', label: 'main' }))
  await verifyRender(view)
})
