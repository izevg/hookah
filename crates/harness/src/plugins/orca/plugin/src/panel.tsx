// The dashboard follows Orca's focused project and can inspect one of its local worktrees.
import {
  atom, Badge, Button, Callout, EmptyState, Heading, IconButton, plugin, read, Row, set, Spinner, Stack, Tab, Tabs, Text,
  type PanelContext
} from 'orca'
import type { WorktreeList, WorktreeRow } from './protocol'
import Overview, { standing, standingTone } from './tabs/overview'
import Settings, { refreshSettings } from './tabs/settings'
import Slop from './tabs/slop'
import Worktrees from './tabs/worktrees'

type Selection = { workspaceId: string; worktree: WorktreeRow | null; error: string | null }
type ActionReport = { workspaceId: string; message: string }
type TabId = 'overview' | 'slop' | 'worktrees' | 'settings'

const activeTab = atom<TabId>('hookah.activeTab', 'overview', { persist: 'workspace' })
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

function clearSelection(): void {
  latestInspection++
  set(selected, null)
}

function tabId(value: string): TabId {
  return value === 'slop' || value === 'worktrees' || value === 'settings' ? value : 'overview'
}

function openTab(value: string): void {
  const tab = tabId(value)
  set(activeTab, tab)
  if (tab === 'settings') void refreshSettings()
}

async function inspect(workspaceId: string): Promise<void> {
  const id = ++latestInspection
  if (read(selected)?.workspaceId !== workspaceId) set(selected, { workspaceId, worktree: null, error: null })
  try {
    const answer = await plugin.request('hookah.inspect', { workspaceId })
    if (id === latestInspection) set(selected, { workspaceId, ...answer })
  } catch (e) {
    if (id === latestInspection) set(selected, { workspaceId, worktree: null, error: errorMessage(e) })
  }
}

async function refresh(): Promise<void> {
  const id = ++latestRefresh
  try {
    const answer = await plugin.request('hookah.list')
    if (id !== latestRefresh) return
    const previous = read(snapshot)
    const pick = read(selected)
    if (pick !== null && (previous?.focusedWorkspaceId !== answer.focusedWorkspaceId || previous?.projectId !== answer.projectId ||
        !answer.worktrees.some((w) => w.workspaceId === pick.workspaceId))) {
      clearSelection()
    }
    set(snapshot, answer)
    set(requestError, null)
    if (answer.error === null && read(selected) !== null && pick !== null) await inspect(pick.workspaceId)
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
      clearSelection()
      set(snapshot, null)
      set(requestError, null)
    }
    if (workspaceId === null && read(activeTab) === 'settings') void refreshSettings()
    void refresh()
  }))
  if (read(activeTab) === 'settings') void refreshSettings()
  void refresh()
}

function DashboardBar({ worktree, focusId, unavailable }: {
  worktree: WorktreeRow
  focusId: string | null
  unavailable: boolean
}) {
  const pending = read(startingCheck)
  const ecosystems = [...new Set(worktree.projects.flatMap(({ toolchain }) => toolchain === null ? [] : [toolchain.ecosystem]))]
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
            {worktree.running || pending === worktree.workspaceId ? 'Checking\u2026' : 'Check'}
          </Button>
          <RefreshButton />
        </Row>
      </Row>
      {((worktree.branch !== null && worktree.branch !== worktree.name) || ecosystems.length > 0) && (
        <Row gap="xs" align="center" wrap>
          {worktree.branch !== null && worktree.branch !== worktree.name && <Text muted size="xs">{worktree.branch}</Text>}
          {ecosystems.map((ecosystem) => <Badge key={ecosystem}>{ecosystem}</Badge>)}
        </Row>
      )}
    </Stack>
  )
}

function RefreshButton() {
  return <IconButton icon="refresh" label="Refresh" size="sm" onPress={() => {
    if (read(activeTab) === 'settings') void refreshSettings()
    return refresh()
  }} />
}

export default function Panel() {
  const data = read(snapshot)
  const pick = read(selected)
  const tab = tabId(read(activeTab))
  const unavailable = read(requestError) ?? data?.error ?? null
  const focusId = data?.focusedWorkspaceId ?? null
  const worktrees = data?.worktrees ?? []
  const focus = worktrees.find((w) => w.workspaceId === focusId) ?? null
  const current = pick === null ? focus : pick.worktree
  const header = current ?? worktrees.find((w) => w.workspaceId === pick?.workspaceId) ?? null
  const requestFailure = read(checkRequestError)
  const checkError = current !== null && requestFailure?.workspaceId === current.workspaceId
    ? requestFailure.message : current?.checkError ?? null

  if (data === null && unavailable === null) return <Spinner label="Reading Hookah status" />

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
        <Tab label="Overview" value="overview" icon="gauge">
          {tab === 'overview' && (current !== null ? (
            <Overview worktree={current} unavailable={unavailable !== null} checkError={checkError}
              onDetails={() => openTab('slop')} onConfigure={() => openTab('settings')} />
          ) : pick !== null ? (
            !pick.error && unavailable === null && <Spinner label="Inspecting worktree" />
          ) : unavailable === null && <EmptyState title="No local worktree focused" icon="branch" />)}
        </Tab>
        <Tab label="Slop" value="slop" icon="bar-chart-3">
          {tab === 'slop' && <Slop slop={current?.slop ?? { overall: null, changed: null }} />}
        </Tab>
        <Tab label="Worktrees" value="worktrees" icon="branch">
          {tab === 'worktrees' && (worktrees.length > 0 ? (
            <Worktrees worktrees={worktrees} focusId={focusId} selectedId={pick?.workspaceId ?? focusId}
              unavailable={unavailable !== null} onSelect={selectWorktree} />
          ) : <EmptyState title="No local worktree focused" icon="branch" />)}
        </Tab>
        <Tab label="Settings" value="settings" icon="settings">
          {tab === 'settings' && <Settings worktree={current} unavailable={unavailable !== null} refresh={refresh} />}
        </Tab>
      </Tabs>
    </Stack>
  )
}
