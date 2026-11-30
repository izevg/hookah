// The sidebar shows the focused worktree first and lets the user inspect other results.
import {
  atom,
  Badge,
  Button,
  Callout,
  Card,
  Code,
  EmptyState,
  Heading,
  plugin,
  read,
  RelativeTime,
  Row,
  set,
  Spinner,
  Stack,
  Table,
  Text,
  type PanelContext
} from 'orca'
import type { Standing, StatusEntry, WorktreeList, WorktreeRow } from './protocol'

const snapshot = atom<WorktreeList | null>(null)
const requestError = atom<string | null>(null)
const selected = atom<string | null>(null)
const showUnchecked = atom(false)
const startingCheck = atom<string | null>(null)
const checkRequestError = atom<{ workspaceId: string; message: string } | null>(null)
let latestRefresh = 0

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}

async function refresh(): Promise<void> {
  const id = ++latestRefresh
  try {
    const answer = await plugin.request('hookah.list')
    if (id !== latestRefresh) return
    if (read(snapshot)?.focusedWorkspaceId !== answer.focusedWorkspaceId) set(selected, null)
    set(snapshot, answer)
    set(requestError, null)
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
  ctx.subscriptions.push(plugin.on('hookah.changed', () => void refresh()))
  void refresh()
}

const RESULT: Record<Standing, string> = { pass: 'Passed', degraded: 'Skipped', fail: 'Failed' }

function result(row: WorktreeRow): string {
  if (row.running) return 'Checking'
  if (row.statusError !== null) return 'Status unavailable'
  if (row.overall !== null) return RESULT[row.overall]
  return row.checkError === null ? 'No result' : 'Check failed to run'
}

function tone(row: WorktreeRow): 'success' | 'warning' | 'danger' | 'neutral' {
  if (row.running) return 'neutral'
  if (row.statusError !== null || row.overall === 'degraded') return 'warning'
  if (row.overall === 'fail') return 'danger'
  if (row.overall === 'pass') return 'success'
  return row.checkError === null ? 'neutral' : 'warning'
}

function problems(count: number): string {
  return `${count} ${count === 1 ? 'problem' : 'problems'}`
}

function scope(phase: StatusEntry['phase']): string {
  if (phase === 'edit') return 'Edit check'
  if (phase === 'stop') return 'Changed files check'
  return `${phase} check`
}

function projectName(worktreePath: string, root: string): string {
  const path = worktreePath.replaceAll('\\', '/')
  const project = root.replaceAll('\\', '/')
  if (project === path) return 'Worktree root'
  const prefix = path.endsWith('/') ? path : `${path}/`
  return project.startsWith(prefix) ? project.slice(prefix.length) : root
}

function WorktreeDetails({ worktree, focusId, unavailable }: {
  worktree: WorktreeRow
  focusId: string | null
  unavailable: boolean
}) {
  const pending = read(startingCheck)
  const checkFailure = read(checkRequestError)
  const error = checkFailure?.workspaceId === worktree.workspaceId ? checkFailure.message : worktree.checkError
  return (
    <Card title={worktree.name} description={worktree.branch === worktree.name ? undefined : worktree.branch ?? undefined}>
      <Stack gap="sm">
        <Row align="center" justify="between" wrap>
          <Badge tone={unavailable ? 'warning' : tone(worktree)}>{unavailable ? 'Status unavailable' : result(worktree)}</Badge>
          <Button
            size="sm"
            variant="solid"
            icon="play"
            disabled={unavailable || worktree.running || pending !== null}
            onPress={() => check(worktree.workspaceId)}
          >
            {worktree.running || pending === worktree.workspaceId ? 'Checking\u2026' : 'Check now'}
          </Button>
        </Row>
        {worktree.workspaceId !== focusId && focusId !== null && (
          <Button variant="ghost" size="sm" onPress={() => set(selected, null)}>Back to focused worktree</Button>
        )}
        <Text muted size="xs">{worktree.path}</Text>
        {error !== null && <Callout tone="warning" title="Manual check could not run">{error}</Callout>}
        {worktree.statusError !== null && (
          <Callout tone="warning" title="Could not read check status">{worktree.statusError}</Callout>
        )}
        {!unavailable && worktree.statusError === null && error === null && worktree.overall === null && !worktree.running && (
          <Text muted>
            {worktree.projects.length === 0
              ? 'No supported projects found in this worktree.'
              : 'No checks recorded yet. Run Check now to check changed files.'}
          </Text>
        )}
        {worktree.overall !== null && (
          <Text size="xs" muted>
            Latest results {'\u00b7'} {problems(worktree.problems)}
            {worktree.atMs !== null && worktree.atMs > 0 && <> {'\u00b7'} <RelativeTime at={worktree.atMs} format="short" /></>}
          </Text>
        )}
        {worktree.overall !== null && worktree.projects.map(({ root, status }) => (
          <Stack key={root} gap="xs">
            <Text weight="semibold">{projectName(worktree.path, root)}</Text>
            {status === null ? (
              <Text muted size="xs">No check recorded</Text>
            ) : (
              <>
                <Text muted size="xs">
                  {scope(status.phase)} {'\u00b7'} {status.standing === 'fail' ? problems(status.problems) : RESULT[status.standing]}
                  {status.atMs > 0 && <> {'\u00b7'} <RelativeTime at={status.atMs} format="short" /></>}
                </Text>
                {status.detail !== null && <Text size="xs">{status.detail}</Text>}
                {status.lines.length > 0 && <Code block>{status.lines.join('\n')}</Code>}
              </>
            )}
          </Stack>
        ))}
      </Stack>
    </Card>
  )
}

export default function Panel() {
  const data = read(snapshot)
  const unavailable = read(requestError) ?? data?.error ?? null
  const focusId = data?.focusedWorkspaceId ?? null
  const pick = read(selected)
  const expanded = read(showUnchecked)
  const worktrees = data?.worktrees ?? []
  const current = worktrees.find((w) => w.workspaceId === pick)
    ?? worktrees.find((w) => w.workspaceId === focusId)
    ?? null
  const others = worktrees.filter((w) => w.workspaceId !== focusId)
  const withResults = others.filter((w) => w.overall !== null || w.running || w.checkError !== null)
  const unchecked = others.length - withResults.length
  const visible = expanded ? others : withResults
  return (
    <Stack gap="md">
      <Row align="center" justify="between">
        <Heading>hookah</Heading>
        <Button variant="ghost" icon="refresh" onPress={refresh}>Refresh</Button>
      </Row>
      {unavailable !== null && <Callout tone="warning" title="Hookah status unavailable">{unavailable}</Callout>}
      {data === null && unavailable === null && <Spinner label="Reading Hookah status" />}
      {data !== null && unavailable === null && current === null && (
        <EmptyState
          title="No local worktree focused"
          description="Focus a local Git worktree to see its status and run checks."
          icon="branch"
        />
      )}
      {current !== null && <WorktreeDetails worktree={current} focusId={focusId} unavailable={unavailable !== null} />}
      {visible.length > 0 && (
        <Table
          label="Other worktrees"
          selectionMode="single"
          selected={pick === null ? [] : [pick]}
          onSelectionChange={({ keys }) => set(selected, keys[0] ?? null)}
          columns={[
            { key: 'name', label: 'Worktree' },
            { key: 'result', label: 'Result', width: 'sm' },
            { key: 'when', label: 'Checked', width: 'sm', hideBelow: 'md' }
          ]}
          rows={visible.map((w) => ({
            key: w.workspaceId,
            cells: {
              name: w.name,
              result: unavailable === null ? result(w) : 'Status unavailable',
              when: w.atMs === null || w.atMs <= 0 ? '\u2014' : { type: 'relative', at: w.atMs, format: 'short' }
            }
          }))}
        />
      )}
      {unchecked > 0 && unavailable === null && (
        <Button variant="ghost" onPress={() => {
          if (expanded && current !== null && !withResults.includes(current) && current.workspaceId !== focusId) set(selected, null)
          set(showUnchecked, !expanded)
        }}>
          {expanded ? 'Hide worktrees without results' : `Show ${unchecked} without results`}
        </Button>
      )}
    </Stack>
  )
}
