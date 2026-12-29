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

test('returning from Settings to Slop after a failed Apply keeps the error and Retry without comparing main', async () => {
  const applyStack = { ...request, baseOverride: 'stack' }
  const { view, requests } = await mountBranch([
    [request, response('main')],
    [applyStack, { ...empty, baseOverride: 'main', error: 'Comparison timed out' }],
    [{ ...request, refresh: true }, response('main')]
  ])
  await view.press(branchLink)
  await view.type(field, 'stack', { replace: true })
  await view.press({ type: 'Button', text: 'Apply' })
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
