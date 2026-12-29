// Panel tests for remote SSH host badges, disconnected callouts, Refresh, and Remote hosts settings.
import { assert, mockHost, mount, test } from 'orca/testing'
import { parseSlop } from '../../src/hookah'
import * as panel from '../../src/panel'
import type { PluginSettings, WorktreeList, WorktreeRow } from '../../src/protocol'

const BASE_SETTINGS: PluginSettings = {
  setup: 'suggest', hookahPath: 'hookah', checkTimeoutSeconds: 300, wslDistro: '', remoteHosts: ''
}

const remoteRow = (hostLabel: string): WorktreeRow => ({
  workspaceId: 'rem-1', name: 'main', branch: 'main', path: '/srv/repo/main', hostLabel,
  overall: 'pass', problems: 0, atMs: 1000, running: false, statusError: null, checkError: null,
  projects: [], agentHooks: [], slop: { overall: null, changed: null }
})

const remoteList = (hostLabel: string): WorktreeList => ({
  worktrees: [remoteRow(hostLabel)], focusedWorkspaceId: 'rem-1', projectId: 'p', error: null, unsupportedWorkspace: null
})

const DISCONNECTED_SSH_LIST: WorktreeList = {
  worktrees: [], focusedWorkspaceId: null, projectId: null, error: null,
  unsupportedWorkspace: {
    workspaceId: 'off-1', name: 'offline-wt', branch: 'main', hostId: 'ssh:ssh-offline-1',
    reason: 'SSH host offline-box is disconnected. Reconnect it in Orca or map ssh:ssh-offline-1=user@host in Remote hosts settings.'
  }
}

async function verifyClean(view: Awaited<ReturnType<typeof mount>>) {
  assert.deepEqual(view.errors, [])
  assert.deepEqual(view.warnings, [])
  assert.deepEqual(view.refusals, [])
  await view.unmount()
}

function settingsPanelHost() {
  let current: PluginSettings = { ...BASE_SETTINGS }
  const writes: Partial<PluginSettings>[] = []
  const host = mockHost({
    requests: {
      'hookah.list': () => remoteList('SSH: strana-immers'),
      'hookah.settings.get': () => current,
      'hookah.settings.set': (patch) => {
        writes.push(patch)
        current = { ...current, ...patch }
        return { settings: current, error: null }
      }
    }
  })
  return { host, writes, getSettings: () => current }
}

test('DashboardBar renders SSH host badge for a remote SSH worktree', async () => {
  const host = mockHost({ requests: { 'hookah.list': () => remoteList('SSH: strana-immers') } })

  const view = await mount(panel, { host })
  const badge = view.find({ type: 'Badge', text: 'SSH: strana-immers' })

  assert.equal(badge?.text, 'SSH: strana-immers')
  await verifyClean(view)
})

test('Overview, Slop and Worktrees label an older SSH report as v1', async () => {
  const listing = remoteList('SSH: strana-immers')
  const legacy = parseSlop('{"v":1,"root":"/srv/repo/main","index":37,"files":[]}')
  listing.worktrees[0].slop = { overall: legacy, changed: legacy }
  const host = mockHost({ requests: { 'hookah.list': () => listing } })
  const view = await mount(panel, { host })
  const tabs = { type: 'Tabs', label: 'Sections' }

  assert.ok(view.find({ type: 'Text', text: '37/100 (v1)' }))
  assert.ok(view.find({ type: 'Text', text: 'Changed: 37/100 (v1)' }))
  await view.select(tabs, 'slop')
  assert.ok(view.find({ type: 'Text', text: 'Legacy index: 37/100 (v1)' }))
  assert.equal(view.find({ type: 'Progress' }), null)
  assert.equal(view.find({ text: 'Working tree clean' }), null)
  await view.select(tabs, 'worktrees')
  assert.match(String(view.find({ type: 'ListItem', label: 'main' })?.props.description), /37\/100 \(v1\)/)
  await verifyClean(view)
})

test('DashboardBar renders Remote host badge for a paired environment worktree', async () => {
  const host = mockHost({ requests: { 'hookah.list': () => remoteList('Remote: strana-immers') } })

  const view = await mount(panel, { host })
  const badge = view.find({ type: 'Badge', text: 'Remote: strana-immers' })

  assert.equal(badge?.text, 'Remote: strana-immers')
  await verifyClean(view)
})

test('disconnected SSH workspace renders Remote workspace callout with Open Settings and hides empty state', async () => {
  const host = mockHost({ requests: { 'hookah.list': () => DISCONNECTED_SSH_LIST } })

  const view = await mount(panel, { host })
  const callout = view.find({ type: 'Callout', text: /offline-box is disconnected/ })
  const openSettings = view.find({ type: 'Button', text: 'Open Settings' })
  const empty = view.find({ type: 'EmptyState', text: /No local worktree focused/ })

  assert.equal(callout?.props.title, 'Remote workspace (offline-wt)')
  assert.equal(openSettings !== null, true)
  assert.equal(empty, null)
  await verifyClean(view)
})

test('disconnected SSH workspace shows Remote workspace callout on Slop and Worktrees tabs', async () => {
  const host = mockHost({ requests: { 'hookah.list': () => DISCONNECTED_SSH_LIST } })

  const view = await mount(panel, { host, persisted: { workspace: { 'hookah.activeTab': 'slop' } } })
  const slopCallout = view.find({ type: 'Callout', text: /offline-box is disconnected/ })
  const slopSettings = view.find({ type: 'Button', text: 'Open Settings' })
  await view.select({ type: 'Tabs', label: 'Sections' }, 'worktrees')
  const wtCallout = view.find({ type: 'Callout', text: /offline-box is disconnected/ })
  const wtEmpty = view.find({ type: 'EmptyState', text: /No local worktree focused/ })

  assert.equal(slopCallout?.props.title, 'Remote workspace (offline-wt)')
  assert.equal(slopSettings !== null, true)
  assert.equal(wtCallout?.props.title, 'Remote workspace (offline-wt)')
  assert.equal(wtEmpty, null)
  await verifyClean(view)
})

test('Slop tab with no worktree focused renders No local worktree focused instead of sloppiness unavailable', async () => {
  const emptyList: WorktreeList = {
    worktrees: [], focusedWorkspaceId: null, projectId: null, error: null, unsupportedWorkspace: null
  }
  const host = mockHost({ requests: { 'hookah.list': () => emptyList } })

  const view = await mount(panel, { host, persisted: { workspace: { 'hookah.activeTab': 'slop' } } })
  const empty = view.find({ type: 'EmptyState', text: /No local worktree focused/ })
  const unavailable = view.find({ type: 'EmptyState', text: /Sloppiness data unavailable/ })

  assert.equal(empty !== null, true)
  assert.equal(unavailable, null)
  await verifyClean(view)
})

test('pressing Refresh sends refresh true to hookah.list', async () => {
  const inputs: unknown[] = []
  const host = mockHost({
    requests: {
      'hookah.list': (input) => {
        inputs.push(input)
        return DISCONNECTED_SSH_LIST
      }
    }
  })
  const view = await mount(panel, { host })

  await view.press({ label: 'Refresh' })

  assert.deepEqual(inputs, [undefined, { refresh: true }])
  await verifyClean(view)
})

test('Settings rejects an invalid Remote hosts mapping without saving', async () => {
  const { host, writes } = settingsPanelHost()
  const view = await mount(panel, { host, persisted: { workspace: { 'hookah.activeTab': 'settings' } } })

  await view.type({ label: 'Remote hosts (SSH mapping)' }, 'ssh:box=-invalid', { replace: true, submit: true })
  const warning = view.find({ type: 'Callout', text: /Invalid SSH target/ })

  assert.equal(warning !== null, true)
  assert.deepEqual(writes, [])
  await verifyClean(view)
})

test('Settings saves a valid Remote hosts mapping and shows feedback', async () => {
  const { host, writes, getSettings } = settingsPanelHost()
  const view = await mount(panel, { host, persisted: { workspace: { 'hookah.activeTab': 'settings' } } })

  await view.type({ label: 'Remote hosts (SSH mapping)' }, 'ssh:box=dev@box.internal', { replace: true, submit: true })
  const saved = view.find({ type: 'Callout', text: 'Settings saved.' })

  assert.deepEqual(writes, [{ remoteHosts: 'ssh:box=dev@box.internal' }])
  assert.equal(getSettings().remoteHosts, 'ssh:box=dev@box.internal')
  assert.equal(saved !== null, true)
  await verifyClean(view)
})
