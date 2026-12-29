// Mounts src/panel.tsx over a mock worker.
import { assert, mockHost, mount, test } from 'orca/testing'
import * as panel from '../src/panel'
import { parseSlop } from '../src/hookah'
import type { PluginSettings, WorktreeList, WorktreeRow } from '../src/protocol'
import { slopFile, slopJson } from './fixtures/hookah'

const projectEvidence = parseSlop(slopJson('/repo/feat', 42, {
  files: [slopFile('src/hot.rs', 42, { duplicated_lines: 24, review_sites: 2, findings: 1, sloc: 200, max_cc: 13 })],
  findings: ['src/hot.rs:10: repeated block'],
  partial: true
}))
const changedEvidence = parseSlop(slopJson('/repo/feat', 12, { changedOnly: true }))

const row = (over: Partial<WorktreeRow> = {}): WorktreeRow => ({
  workspaceId: 'w1', name: 'feat', branch: 'feature/feat', path: '/repo/feat',
  overall: 'fail', problems: 2, atMs: 1000, running: false, statusError: null, checkError: null,
  projects: [{
    root: '/repo/feat/src',
    status: { phase: 'stop', standing: 'fail', problems: 2, detail: null, atMs: 1000, lines: ['a.rs:1: x'] },
    toolchain: {
      project: '/repo/feat/src', ecosystem: 'rust', cache: 'hit',
      tools: [{ kind: 'lint', name: 'clippy' }],
      missing: [{ kind: 'mutation', name: 'cargo-mutants', hint: 'cargo install cargo-mutants' }]
    },
    health: [
      { kind: 'lint', name: 'clippy', state: 'fail', count: 2, hint: null },
      { kind: 'mutation', name: 'cargo-mutants', state: 'missing', count: 0, hint: 'cargo install cargo-mutants' }
    ]
  }],
  agentHooks: [{ harness: 'claude', scope: null }, { harness: 'codex', scope: 'project' }],
  slop: { overall: projectEvidence, changed: changedEvidence },
  ...over
})

const unchecked = (workspaceId: string, name: string): WorktreeRow => row({
  workspaceId, name, branch: name, path: `/repo/${name}`,
  overall: null, problems: 0, atMs: null, projects: [],
  agentHooks: [], slop: { overall: null, changed: null }
})

function listing(worktrees: WorktreeRow[], focusedWorkspaceId = 'w1'): WorktreeList {
  return { worktrees, focusedWorkspaceId, projectId: 'p', error: null, unsupportedWorkspace: null }
}

type View = Awaited<ReturnType<typeof mount>>

async function verifyRender(view: View) {
  assert.deepEqual(view.errors, [])
  assert.deepEqual(view.warnings, [])
  assert.deepEqual(view.refusals, [])
  await view.unmount()
}

const tabs = { type: 'Tabs', label: 'Sections' }

test('Overview shows four KPIs, tool health and bounded check findings', async () => {
  const view = await mount(panel, { host: mockHost({ requests: { 'hookah.list': () => listing([row()]) } }) })
  assert.equal(view.valueOf(tabs), 'overview')
  assert.ok(view.find({ type: 'Grid', text: /Checks.*Sloppiness.*Tools.*Hooks/ }))
  assert.ok(view.find({ type: 'Badge', text: '2 problems' }))
  assert.ok(view.find({ type: 'Badge', text: 'rust' }))
  assert.ok(view.find({ text: 'feature/feat' }))
  assert.ok(view.find({ type: 'RelativeTime' }))
  assert.ok(view.find({ text: '1 active' }))
  assert.ok(view.find({ text: '1 missing' }))
  assert.ok(view.find({ text: '1/2 ready' }))
  assert.ok(view.find({ text: '42 excess, 24 dup, 2 review (partial)' }))
  assert.ok(view.find({ text: 'Changed: 12 excess' }))
  assert.equal(view.find({ text: /\/100/ }), null)
  assert.equal(view.find({ text: /debt/ }), null)
  assert.match(view.find({ type: 'Table', label: 'Tool health' })?.text ?? '', /clippy.*2 issues.*cargo-mutants/)
  assert.equal(view.find({ type: 'Box', text: /a\.rs:1: x/ })?.props.maxHeight, 160)
  assert.equal(view.find({ text: 'cargo install cargo-mutants' }), null)
  await verifyRender(view)
})

const DEFAULT_SETTINGS: PluginSettings = { setup: 'suggest', hookahPath: 'hookah', checkTimeoutSeconds: 300, wslDistro: '', remoteHosts: '' }
const SETTINGS_PERSISTED = { workspace: { 'hookah.activeTab': 'settings' } }

function settingsHost(
  getWorktree: () => WorktreeRow = () => row(),
  onSetup: (workspaceId: string) => { ok: boolean; message: string } = () => ({ ok: true, message: '' })
) {
  let settings: PluginSettings = { ...DEFAULT_SETTINGS }
  const writes: Partial<PluginSettings>[] = []
  const host = mockHost({
    requests: {
      'hookah.list': () => listing([getWorktree()]),
      'hookah.setup': ({ workspaceId }) => onSetup(workspaceId),
      'hookah.settings.get': () => settings,
      'hookah.settings.set': (patch) => {
        writes.push(patch)
        settings = { ...settings, ...patch }
        return { settings, error: null }
      }
    }
  })
  return { host, writes, getSettings: () => settings, setSettings: (next: PluginSettings) => { settings = next } }
}

async function mountSettings() {
  const ctx = settingsHost()
  const view = await mount(panel, { host: ctx.host, persisted: SETTINGS_PERSISTED })
  return { ...ctx, view }
}

async function saveTextSetting(label: string, value: string) {
  const ctx = await mountSettings()
  await ctx.view.type({ label }, value, { replace: true, submit: true })
  const savedCallout = ctx.view.find({ type: 'Callout', text: 'Settings saved.' })
  return { ...ctx, savedCallout }
}

test('Configure opens Settings with missing tool hints and hook status', async () => {
  const { host } = settingsHost()
  const view = await mount(panel, { host })

  await view.press({ text: 'Configure' })
  const activeTab = view.valueOf(tabs)
  const installHint = view.find({ type: 'Code', text: /cargo install cargo-mutants/ })
  const missingBadge = view.find({ type: 'Badge', text: 'Project hooks missing' })

  assert.equal(activeTab, 'settings')
  assert.equal(installHint !== null, true)
  assert.equal(missingBadge !== null, true)
  await verifyRender(view)
})

test('Settings sets up project hooks and displays user hook instructions', async () => {
  let worktree = row()
  const setups: string[] = []
  const { host } = settingsHost(
    () => worktree,
    (workspaceId) => {
      setups.push(workspaceId)
      worktree = row({
        agentHooks: [{ harness: 'claude', scope: null }, { harness: 'codex', scope: null }, { harness: 'kimi', scope: 'user' }]
      })
      return { ok: true, message: 'Restart the agent so it reads the new hooks.' }
    }
  )
  const view = await mount(panel, { host, persisted: SETTINGS_PERSISTED })

  await view.press({ text: 'Setup project hooks' })
  const configuredCount = view.findAll({ type: 'Badge', text: 'Configured' }).length
  const userRequired = view.find({ type: 'Badge', text: 'User hooks required' })
  const userCommand = view.find({ type: 'Code', text: 'hookah setup kimi --scope user' })
  const restartCallout = view.find({ type: 'Callout', text: /Restart the agent/ })
  const setupButton = view.find({ text: 'Setup project hooks' })

  assert.deepEqual(setups, ['w1'])
  assert.equal(configuredCount, 2)
  assert.equal(userRequired !== null, true)
  assert.equal(userCommand !== null, true)
  assert.equal(restartCallout !== null, true)
  assert.equal(setupButton, null)
  await verifyRender(view)
})

test('Settings saves updated hook mode and shows feedback', async () => {
  const { view, writes, getSettings } = await mountSettings()

  await view.select({ label: 'Hooks for hosted agents' }, 'auto')
  const savedCallout = view.find({ type: 'Callout', text: 'Settings saved.' })

  assert.deepEqual(writes, [{ setup: 'auto' }])
  assert.equal(getSettings().setup, 'auto')
  assert.equal(savedCallout !== null, true)
  await verifyRender(view)
})

test('Settings saves updated hookah command and shows feedback', async () => {
  const { view, writes, getSettings, savedCallout } = await saveTextSetting('hookah command', '/opt/hookah')

  assert.deepEqual(writes, [{ hookahPath: '/opt/hookah' }])
  assert.equal(getSettings().hookahPath, '/opt/hookah')
  assert.equal(savedCallout !== null, true)
  await verifyRender(view)
})

test('Settings saves updated check timeout and shows feedback', async () => {
  const { view, writes, getSettings, savedCallout } = await saveTextSetting('Check timeout (seconds)', '60')

  assert.deepEqual(writes, [{ checkTimeoutSeconds: 60 }])
  assert.equal(getSettings().checkTimeoutSeconds, 60)
  assert.equal(savedCallout !== null, true)
  await verifyRender(view)
})

test('Settings rejects an out-of-range check timeout without saving', async () => {
  const { view, writes, getSettings } = await mountSettings()

  await view.type({ label: 'Check timeout (seconds)' }, '2', { replace: true, submit: true })
  const rangeWarning = view.find({ type: 'Callout', text: /10.*1800/ })

  assert.equal(getSettings().checkTimeoutSeconds, 300)
  assert.deepEqual(writes, [])
  assert.equal(rangeWarning !== null, true)
  await verifyRender(view)
})

test('Settings refreshes displayed values on hookah.changed', async () => {
  const { view, setSettings } = await mountSettings()
  setSettings({ ...DEFAULT_SETTINGS, setup: 'off' })

  await view.post('hookah.changed', { workspaceId: null })
  const selectedMode = view.valueOf({ label: 'Hooks for hosted agents' })

  assert.equal(selectedMode, 'off')
  await verifyRender(view)
})

test('Slop switches between project and changed reports and expands findings', async () => {
  const host = mockHost({ requests: { 'hookah.list': () => listing([row()]) } })
  const view = await mount(panel, { host })
  await view.press({ text: 'Details' })
  assert.equal(view.valueOf(tabs), 'slop')
  assert.ok(view.find({ type: 'Text', text: '42 excess, 24 dup, 2 review (partial)' }))
  assert.ok(view.find({ type: 'Text', text: 'Scope: project, peers: project, 1 file' }))
  assert.ok(view.find({ text: 'Structural' }))
  assert.ok(view.find({ text: 'Duplication' }))
  assert.ok(view.find({ text: 'Review' }))
  assert.ok(view.find({ text: '24 duplicated lines' }))
  assert.ok(view.find({ text: '2 review sites' }))
  assert.ok(view.find({ text: 'Clone search budget exhausted' }))
  assert.ok(view.find({ type: 'Badge', text: 'incomplete' }))
  assert.equal(view.find({ type: 'Progress' }), null)
  assert.equal(view.find({ text: /\/100/ }), null)
  assert.equal(view.find({ text: /debt/ }), null)
  const hotspots = { type: 'Table', label: 'Hotspot files' }
  assert.deepEqual(view.rowsOf(hotspots), ['src/hot.rs'])
  assert.deepEqual(view.columnsOf(hotspots, { width: 300 }), ['file', 'evidence', 'findings'])
  const findings = { type: 'Collapsible', label: 'Findings (1)' }
  assert.equal(view.find(findings)?.props.defaultOpen, false)
  await view.toggle(findings)
  assert.ok(view.find({ type: 'Code', text: 'src/hot.rs:10: repeated block' }))
  await view.press({ text: 'Changed (12 excess)' })
  assert.ok(view.find({ type: 'Text', text: '12 excess' }))
  assert.equal(view.find({ text: 'Clone search budget exhausted' }), null)
  assert.equal(view.find({ type: 'Progress' }), null)
  await verifyRender(view)
})

test('Slop renders test-only findings, truncated test buckets, and N/A max CC without labeling clean', async () => {
  const testOnly = parseSlop(slopJson('/repo/feat', 0, {
    scope: 'path',
    peerUniverse: 'local',
    partial: true,
    buckets: [{
      role: 'test', language: 'node', status: 'truncated', clone_search_truncated: true,
      truncation_reason: 'Clone token budget exhausted', peers: ['a.test.ts'], unavailable_peers: [],
      eligible_tokens: 10, eligible_lines: 1, exact_tokens: 0, exact_lines: 0,
      parameterized_tokens: 0, parameterized_lines: 0, union_tokens: 0, union_lines: 0
    }],
    files: [slopFile('a.test.ts', 3, { is_test: true, language: 'node', max_cc: null, findings: 1 })],
    findings: ['a.test.ts:1: [slop] warning: high complexity']
  }))
  const worktree = row({ slop: { overall: testOnly, changed: null } })
  const host = mockHost({ requests: { 'hookah.list': () => listing([worktree]) } })
  const view = await mount(panel, { host, persisted: { workspace: { 'hookah.activeTab': 'slop' } } })

  assert.ok(view.find({ type: 'Text', text: 'test: 3 excess (partial)' }))
  assert.ok(view.find({ type: 'Text', text: 'Scope: path, peers: local, 1 file' }))
  assert.ok(view.find({ type: 'Text', text: 'test (node): truncated - Clone token budget exhausted' }))
  assert.ok(view.find({ type: 'Collapsible', label: 'Findings (1)' }))
  assert.equal(view.find({ type: 'Collapsible', label: 'Findings (0)' }), null)
  assert.equal(view.find({ type: 'Text', text: 'clean' }), null)
  assert.match(view.find({ type: 'Table', label: 'Hotspot files' })?.text ?? '', /a\.test\.ts.*3 excess.*N\/A/)
  await verifyRender(view)
})

test('a clean changed-files report remains visible when project evidence is unavailable', async () => {
  const changed = parseSlop(slopJson('/repo/feat', 0, { changedOnly: true, files: [] }))
  const worktree = row({ slop: { overall: null, changed } })
  const host = mockHost({ requests: { 'hookah.list': () => listing([worktree]) } })
  const view = await mount(panel, { host })
  assert.ok(view.find({ type: 'Text', text: 'Changed: no changes' }))
  await view.select(tabs, 'slop')
  assert.ok(view.find({ type: 'Badge', text: 'Working tree clean' }))
  assert.ok(view.find({ type: 'Text', text: 'No changed files' }))
  assert.equal(view.find({ text: /\/100/ }), null)
  assert.equal(view.find({ type: 'Progress' }), null)
  await verifyRender(view)
})

test('restores the active tab from the workspace', async () => {
  const host = mockHost({ requests: { 'hookah.list': () => listing([row()]) } })
  const view = await mount(panel, {
    host, persisted: { workspace: { 'hookah.activeTab': 'slop' } }
  })
  assert.equal(view.valueOf(tabs), 'slop')
  assert.ok(view.find({ type: 'Text', text: '42 excess, 24 dup, 2 review (partial)' }))
  await verifyRender(view)
})

test('an unchecked worktree can be checked when sloppiness data is unavailable', async () => {
  const started: string[] = []
  const host = mockHost({
    requests: {
      'hookah.list': () => listing([unchecked('w1', 'feat')]),
      'hookah.check': ({ workspaceId }) => {
        started.push(workspaceId)
        return { started: true, error: null }
      }
    }
  })
  const view = await mount(panel, { host })
  assert.ok(view.find({ type: 'Badge', text: 'Unchecked' }))
  assert.ok(view.find({ type: 'Grid', text: /Sloppiness.*Unavailable/ }))
  assert.equal(view.find({ type: 'Card', label: 'Sloppiness' }), null)
  assert.equal(view.find({ type: 'Card', label: 'Active findings' }), null)
  assert.equal(view.find({ type: 'Table', label: 'Project worktrees' }), null)
  await view.press({ type: 'Button', text: 'Check' })
  assert.deepEqual(started, ['w1'])
  await view.select(tabs, 'slop')
  assert.ok(view.find({ type: 'EmptyState', text: /Sloppiness data unavailable/ }))
  await view.select(tabs, 'worktrees')
  assert.ok(view.find({ type: 'ListItem', label: 'feat' }))
  assert.ok(view.find({ text: /Sibling worktrees/ }))
  await verifyRender(view)
})

test('inspects a same-project sibling and returns to the focused worktree', async () => {
  const changed = parseSlop(slopJson('/repo/fix', 18, {
    changedOnly: true, files: ['a.rs', 'b.rs', 'c.rs'].map((path) => slopFile(path, 6))
  }))
  const sibling = { ...unchecked('w2', 'fix'), slop: { overall: null, changed } }
  let data = listing([row(), sibling])
  const inspected: string[] = []
  const host = mockHost({
    requests: {
      'hookah.list': () => data,
      'hookah.inspect': ({ workspaceId }) => {
        inspected.push(workspaceId)
        return { worktree: sibling, error: null }
      }
    }
  })
  const view = await mount(panel, { host })
  const siblings = { type: 'List', label: 'Project worktrees' }
  await view.select(tabs, 'worktrees')
  assert.ok(view.find({ type: 'Grid', text: /Total.*2.*Passing.*0.*Issues.*1/ }))
  assert.deepEqual(view.findAll({ type: 'ListItem' }).map((item) => item.props.title), ['feat', 'fix'])
  assert.equal(view.find({ type: 'ListItem', label: 'feat' })?.props.current, true)
  const description = String(view.find({ type: 'ListItem', label: 'fix' })?.props.description)
  assert.match(description, /Unchecked.*diff 3f.*18 excess/)
  assert.equal(description.includes('/100'), false)
  assert.equal(description.includes('debt'), false)
  await view.press({ type: 'ListItem', label: 'fix' })
  assert.deepEqual(inspected, ['w2'])
  assert.equal(view.valueOf(tabs), 'overview')
  assert.ok(view.find({ type: 'Heading', text: 'fix' }))
  assert.equal(view.find({ text: /a\.rs:1: x/ }), null)
  await view.press({ text: 'Back to focused' })
  assert.ok(view.find({ type: 'Heading', text: 'feat' }))

  await view.select(tabs, 'worktrees')
  await view.press({ type: 'ListItem', label: 'fix' })
  data = { ...listing([unchecked('w3', 'main')], 'w3'), projectId: 'new-project' }
  await view.post('hookah.changed', { workspaceId: null, focusChanged: true })
  assert.ok(view.find({ type: 'Heading', text: 'main' }))
  assert.equal(view.find(siblings), null)
  assert.equal(view.find({ text: 'Back to focused' }), null)
  await verifyRender(view)
})

test('manual refresh and worker events replace the visible results', async () => {
  let worktree = row()
  const host = mockHost({ requests: { 'hookah.list': () => listing([worktree]) } })
  const view = await mount(panel, { host })
  assert.ok(view.find({ text: /a\.rs:1: x/ }))
  worktree = row({ overall: 'degraded', problems: 0, projects: [{
    root: '/repo/feat', toolchain: null, health: [],
    status: { phase: 'edit', standing: 'degraded', problems: 0, atMs: 2000, detail: 'tool timed out', lines: [] }
  }] })
  await view.press({ label: 'Refresh' })
  assert.ok(view.find({ text: 'tool timed out' }))
  assert.equal(view.find({ text: /a\.rs:1: x/ }), null)

  worktree = row({ overall: 'pass', problems: 0, projects: [] })
  await view.post('hookah.changed', { workspaceId: 'w1' })
  assert.ok(view.find({ type: 'Badge', text: 'Passed' }))
  assert.equal(view.find({ type: 'Card', label: 'Active findings' }), null)
  await verifyRender(view)
})

test('distinguishes an unavailable executable, a failed status read and a failed check', async () => {
  let data: WorktreeList = { ...listing([unchecked('w1', 'feat')]), error: 'cannot run hookah' }
  const host = mockHost({ requests: { 'hookah.list': () => data } })
  const view = await mount(panel, { host })
  assert.ok(view.find({ type: 'Callout', text: /cannot run hookah/ }))

  data = listing([row({ overall: null, projects: [], statusError: 'could not read status' })])
  await view.post('hookah.changed', { workspaceId: 'w1' })
  assert.ok(view.find({ type: 'Callout', text: /could not read status/ }))
  assert.equal(view.find({ text: /cannot run hookah/ }), null)

  data = listing([row({ checkError: 'check timed out' })])
  await view.post('hookah.changed', { workspaceId: 'w1' })
  assert.ok(view.find({ type: 'Callout', text: /check timed out/ }))
  assert.ok(view.find({ type: 'Code', text: /a\.rs:1: x/ }))
  await verifyRender(view)
})

const UNBRIDGED_LIST: WorktreeList = {
  worktrees: [], focusedWorkspaceId: null, projectId: null, error: null,
  unsupportedWorkspace: {
    workspaceId: 'repo::/home/dev/srv', name: 'srv-feat', branch: 'feat', hostId: 'runtime:abc',
    reason: 'This workspace is on a paired or remote Orca Server. On Windows with WSL, set WSL distribution in Settings.'
  }
}

test('shows paired workspace guidance and hides local empty state for an unbridged workspace', async () => {
  const host = mockHost({ requests: { 'hookah.list': () => UNBRIDGED_LIST } })

  const view = await mount(panel, { host })
  const callout = view.find({ type: 'Callout', text: /paired or remote Orca Server/ })
  const empty = view.find({ type: 'EmptyState', text: /No local worktree focused/ })

  assert.equal(callout?.props.title, 'Paired workspace (srv-feat)')
  assert.equal(empty, null)
  await verifyRender(view)
})

test('pressing Open Settings on an unbridged workspace switches to Settings tab', async () => {
  const settings: PluginSettings = { setup: 'suggest', hookahPath: 'hookah', checkTimeoutSeconds: 300, wslDistro: '', remoteHosts: '' }
  const host = mockHost({
    requests: {
      'hookah.list': () => UNBRIDGED_LIST,
      'hookah.settings.get': () => settings
    }
  })
  const view = await mount(panel, { host })

  await view.press({ type: 'Button', text: 'Open Settings' })
  const activeTab = view.valueOf(tabs)

  assert.equal(activeTab, 'settings')
  await verifyRender(view)
})

test('renders hostLabel badge on a bridged WSL worktree in DashboardBar', async () => {
  const wslRow = row({ hostLabel: 'WSL: Ubuntu' })
  const host = mockHost({ requests: { 'hookah.list': () => listing([wslRow]) } })

  const view = await mount(panel, { host })
  const badge = view.find({ type: 'Badge', text: 'WSL: Ubuntu' })

  assert.equal(badge?.text, 'WSL: Ubuntu')
  await verifyRender(view)
})

test('persisted Slop tab shows paired workspace guidance instead of sloppiness unavailable', async () => {
  const host = mockHost({ requests: { 'hookah.list': () => UNBRIDGED_LIST } })

  const view = await mount(panel, { host, persisted: { workspace: { 'hookah.activeTab': 'slop' } } })
  const activeTab = view.valueOf(tabs)
  const callout = view.find({ type: 'Callout', text: /paired or remote Orca Server/ })
  const openSettings = view.find({ type: 'Button', text: 'Open Settings' })
  const unavailable = view.find({ type: 'EmptyState', text: /Sloppiness data unavailable/ })

  assert.equal(activeTab, 'slop')
  assert.equal(callout?.props.title, 'Paired workspace (srv-feat)')
  assert.equal(openSettings !== null, true)
  assert.equal(unavailable, null)
  await verifyRender(view)
})

test('Settings rejects an invalid WSL distribution without saving', async () => {
  const { view, writes } = await mountSettings()

  await view.type({ label: 'WSL distribution (paired server)' }, '-invalid distro', { replace: true, submit: true })
  const warning = view.find({ type: 'Callout', text: /Invalid WSL distribution name/ })

  assert.equal(warning !== null, true)
  assert.deepEqual(writes, [])
  await verifyRender(view)
})

test('Settings saves a valid WSL distribution and shows feedback', async () => {
  const { view, writes, getSettings, savedCallout } = await saveTextSetting('WSL distribution (paired server)', 'Ubuntu')

  assert.deepEqual(writes, [{ wslDistro: 'Ubuntu' }])
  assert.equal(getSettings().wslDistro, 'Ubuntu')
  assert.equal(savedCallout !== null, true)
  await verifyRender(view)
})
