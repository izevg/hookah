// The dashboard follows Orca's focused project and can inspect one of its worktrees.
import {
  atom, Badge, Button, Callout, EmptyState, Heading, IconButton, plugin, read, Row, set, Spinner, Stack, Tab, Tabs, Text,
  type PanelContext
} from 'orca'
import type { UnsupportedWorkspace, WorktreeList, WorktreeRow } from './protocol'
import Overview, { standing, standingTone } from './tabs/overview'
import Settings, { refreshSettings } from './tabs/settings'
import Slop from './tabs/slop'
import Worktrees from './tabs/worktrees'
import {
  activeTab, branchVisible, compareBranch, invalidateComparison, needsBranchLoad, scope, syncBranch, type TabId
} from './branch/state'
import { invalidateRefs } from './branch/controls/picker'

type Selection = { workspaceId: string; worktree: WorktreeRow | null; error: string | null }
type ActionReport = { workspaceId: string; message: string }
const snapshot = atom<WorktreeList | null>(null)
const requestError = atom<string | null>(null)
const selected = atom<Selection | null>(null)
const startingCheck = atom<string | null>(null)
const checkRequestError = atom<ActionReport | null>(null)
let latestRefresh = 0
let latestInspection = 0

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}

function resetSelection(): void {
  latestInspection++
  set(selected, null)
}

function clearSelection(): void {
  resetSelection()
  loadBranch()
}

function tabId(value: string): TabId {
  return value === 'slop' || value === 'worktrees' || value === 'settings' ? value : 'overview'
}

function openTab(value: string): void {
  const tab = tabId(value)
  set(activeTab, tab)
  if (tab === 'settings') void refreshSettings()
  if (tab === 'slop') loadBranch()
}

function activeWorkspaceId(): string | null {
  const pick = read(selected)
  return pick === null ? read(snapshot)?.focusedWorkspaceId ?? null : pick.worktree?.workspaceId ?? pick.workspaceId
}

function visibleBranchWorkspace(): string | null {
  if (!branchVisible()) return null
  const pick = read(selected)
  return (pick === null ? read(snapshot)?.focusedWorkspaceId : pick.worktree?.workspaceId) ?? null
}

function loadBranch(): void {
  const id = visibleBranchWorkspace()
  if (id !== null) void compareBranch(id)
}

function syncLoadedBranch(): void {
  const id = visibleBranchWorkspace()
  if (id !== null && needsBranchLoad(id)) void syncBranch(id)
}

function shouldClearSelection(previous: WorktreeList | null, answer: WorktreeList, pick: Selection): boolean {
  if (previous?.focusedWorkspaceId !== answer.focusedWorkspaceId) return true
  if (previous?.projectId !== answer.projectId) return true
  return !answer.worktrees.some((w) => w.workspaceId === pick.workspaceId)
}

async function inspect(workspaceId: string): Promise<void> {
  const id = ++latestInspection
  if (read(selected)?.workspaceId !== workspaceId) set(selected, { workspaceId, worktree: null, error: null })
  try {
    const answer = await plugin.request('hookah.inspect', { workspaceId })
    if (id !== latestInspection) return
    set(selected, { workspaceId, ...answer })
    syncLoadedBranch()
  } catch (e) {
    if (id === latestInspection) set(selected, { workspaceId, worktree: null, error: errorMessage(e) })
  }
}

async function refresh(force = false): Promise<void> {
  const id = ++latestRefresh
  try {
    const answer = force
      ? await plugin.request('hookah.list', { refresh: true })
      : await plugin.request('hookah.list')
    if (id !== latestRefresh) return
    const pick = read(selected)
    if (pick !== null && shouldClearSelection(read(snapshot), answer, pick)) resetSelection()
    set(snapshot, answer)
    set(requestError, null)
    if (answer.error === null && read(selected) !== null && pick !== null) await inspect(pick.workspaceId)
    else syncLoadedBranch()
  } catch (e) {
    if (id === latestRefresh) set(requestError, errorMessage(e))
  }
}

async function check(workspaceId: string): Promise<void> {
  set(startingCheck, workspaceId)
  set(checkRequestError, null)
  try {
    const answer = await plugin.request('hookah.check', { workspaceId })
    if (answer.error !== null) set(checkRequestError, { workspaceId, message: answer.error })
  } catch (e) {
    set(checkRequestError, { workspaceId, message: errorMessage(e) })
  } finally {
    set(startingCheck, null)
    void refresh()
  }
}

export function setup(ctx: PanelContext): void {
  ctx.subscriptions.push(plugin.on('hookah.changed', ({ workspaceId, focusChanged }) => {
    if (focusChanged) {
      resetSelection()
      set(snapshot, null)
      set(requestError, null)
    }
    if (workspaceId === null && read(activeTab) === 'settings') void refreshSettings()
    invalidateComparison(workspaceId)
    invalidateRefs(workspaceId)
    void refresh(false)
  }))
  if (read(activeTab) === 'settings') void refreshSettings()
  void refresh()
}

function DashboardMeta({ worktree }: { worktree: WorktreeRow }) {
  const showBranch = worktree.branch !== null && worktree.branch !== worktree.name
  const hostLabel = worktree.hostLabel ?? null
  const ecosystems = [...new Set(worktree.projects.flatMap(({ toolchain }) => toolchain === null ? [] : [toolchain.ecosystem]))]
  if (!showBranch && hostLabel === null && ecosystems.length === 0) return null
  return (
    <Row gap="xs" align="center" wrap>
      {showBranch && <Text muted size="xs">{worktree.branch}</Text>}
      {hostLabel !== null && <Badge>{hostLabel}</Badge>}
      {ecosystems.map((ecosystem) => <Badge key={ecosystem}>{ecosystem}</Badge>)}
    </Row>
  )
}

function DashboardBar({ worktree, focusId, unavailable }: {
  worktree: WorktreeRow
  focusId: string | null
  unavailable: boolean
}) {
  const pending = read(startingCheck)
  const checking = worktree.running || pending === worktree.workspaceId
  return (
    <Stack gap="xs">
      <Row justify="between" align="center">
        <Row gap="xs" align="center">
          <Heading level={2}>{worktree.name}</Heading>
          <Badge tone={unavailable ? 'warning' : standingTone(worktree)}>{unavailable ? 'Status unavailable' : standing(worktree)}</Badge>
        </Row>
        <Row gap="xs" align="center">
          {worktree.workspaceId !== focusId && (
            <Button variant="ghost" size="sm" onPress={clearSelection}>Back to focused</Button>
          )}
          <Button size="sm" variant="solid" icon="play" disabled={unavailable || worktree.running || pending !== null}
            onPress={() => check(worktree.workspaceId)}>
            {checking ? 'Checking\u2026' : 'Check'}
          </Button>
          <RefreshButton />
        </Row>
      </Row>
      <DashboardMeta worktree={worktree} />
    </Stack>
  )
}

function RefreshButton() {
  return <IconButton icon="refresh" label="Refresh" size="sm" onPress={() => {
    if (read(activeTab) === 'settings') void refreshSettings()
    const activeId = activeWorkspaceId()
    invalidateComparison(activeId, true)
    invalidateRefs(activeId)
    return refresh(true)
  }} />
}

function UnfocusedState({ unsupported }: { unsupported: UnsupportedWorkspace | null }) {
  if (unsupported === null) return <EmptyState title="No local worktree focused" icon="branch" />
  const title = unsupported.hostId?.startsWith('ssh:')
    ? `Remote workspace (${unsupported.name})`
    : `Paired workspace (${unsupported.name})`
  return (
    <Stack gap="xs">
      <Callout tone="neutral" icon="info" title={title}>
        {unsupported.reason}
      </Callout>
      <Row gap="xs">
        <Button variant="outline" size="sm" onPress={() => openTab('settings')}>Open Settings</Button>
      </Row>
    </Stack>
  )
}

function OverviewTab({ current, pick, unavailable, checkError, unsupported }: {
  current: WorktreeRow | null
  pick: Selection | null
  unavailable: string | null
  checkError: string | null
  unsupported: UnsupportedWorkspace | null
}) {
  if (current !== null) {
    return (
      <Overview worktree={current} unavailable={unavailable !== null} checkError={checkError}
        onDetails={() => { set(scope, 'project'); openTab('slop') }}
        onBranch={() => { set(scope, 'branch'); openTab('slop') }}
        onConfigure={() => openTab('settings')} />
    )
  }
  if (pick !== null) return !pick.error && unavailable === null ? <Spinner label="Inspecting worktree" /> : null
  return unavailable === null ? <UnfocusedState unsupported={unsupported} /> : null
}

function SlopTab({ current, unsupported }: {
  current: WorktreeRow | null
  unsupported: UnsupportedWorkspace | null
}) {
  if (current === null) return <UnfocusedState unsupported={unsupported} />
  return <Slop worktree={current} />
}

function WorktreesTab({ worktrees, focusId, selectedId, unavailable, unsupported, onSelect }: {
  worktrees: WorktreeRow[]
  focusId: string | null
  selectedId: string | null
  unavailable: boolean
  unsupported: UnsupportedWorkspace | null
  onSelect: (id: string) => void
}) {
  if (worktrees.length === 0) return <UnfocusedState unsupported={unsupported} />
  return (
    <Worktrees worktrees={worktrees} focusId={focusId} selectedId={selectedId}
      unavailable={unavailable} onSelect={onSelect} />
  )
}

function activeCheckError(current: WorktreeRow | null, failure: ActionReport | null): string | null {
  if (current === null) return null
  return failure?.workspaceId === current.workspaceId ? failure.message : current.checkError
}

export default function Panel() {
  const data = read(snapshot)
  const pick = read(selected)
  const tab = tabId(read(activeTab))
  const unavailable = read(requestError) ?? data?.error ?? null
  if (data === null && unavailable === null) return <Spinner label="Reading Hookah status" />

  const focusId = data?.focusedWorkspaceId ?? null
  const worktrees = data?.worktrees ?? []
  const unsupported = data?.unsupportedWorkspace ?? null
  const focus = worktrees.find((w) => w.workspaceId === focusId) ?? null
  const current = pick === null ? focus : pick.worktree
  const header = current ?? worktrees.find((w) => w.workspaceId === pick?.workspaceId) ?? null
  const checkError = activeCheckError(current, read(checkRequestError))

  function selectWorktree(id: string): void {
    openTab('overview')
    if (id === focusId) clearSelection()
    else void inspect(id)
  }

  return (
    <Stack gap="sm">
      {header !== null ? <DashboardBar worktree={header} focusId={focusId} unavailable={unavailable !== null || current === null} /> : (
        <Row gap="xs">
          {pick !== null && <Button variant="ghost" size="sm" onPress={clearSelection}>Back to focused</Button>}
          <RefreshButton />
        </Row>
      )}
      {unavailable !== null && <Callout tone="warning" title="Hookah status unavailable">{unavailable}</Callout>}
      {pick?.error && <Callout tone="warning" title="Could not inspect worktree">{pick.error}</Callout>}
      <Tabs label="Sections" value={tab} onChange={openTab}>
        <Tab label="Overview" value="overview">
          {tab === 'overview' && (
            <OverviewTab current={current} pick={pick} unavailable={unavailable}
              checkError={checkError} unsupported={unsupported} />
          )}
        </Tab>
        <Tab label="Slop" value="slop">
          {tab === 'slop' && <SlopTab current={current} unsupported={unsupported} />}
        </Tab>
        <Tab label="Worktrees" value="worktrees">
          {tab === 'worktrees' && (
            <WorktreesTab worktrees={worktrees} focusId={focusId} selectedId={pick?.workspaceId ?? focusId}
              unavailable={unavailable !== null} unsupported={unsupported} onSelect={selectWorktree} />
          )}
        </Tab>
        <Tab label="Settings" value="settings">
          {tab === 'settings' && <Settings worktree={current} unavailable={unavailable !== null} refresh={refresh} />}
        </Tab>
      </Tabs>
    </Stack>
  )
}
