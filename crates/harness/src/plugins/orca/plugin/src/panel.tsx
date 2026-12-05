// The dashboard follows Orca's focused project and can inspect one of its local worktrees.
import {
  atom, Badge, Box, Button, Callout, Card, Code, Collapsible, EmptyState, Grid, Heading, IconButton,
  KeyValue, plugin, Progress, read, RelativeTime, Row, set, Spinner, Stack, Table, Text, type PanelContext
} from 'orca'
import type { ProjectHealth, StatusEntry, ToolHealthRow, WorktreeList, WorktreeRow } from './protocol'

type Selection = { workspaceId: string; worktree: WorktreeRow | null; error: string | null }
type ActionReport = { workspaceId: string; message: string }

const snapshot = atom<WorktreeList | null>(null)
const requestError = atom<string | null>(null)
const selected = atom<Selection | null>(null)
const startingCheck = atom<string | null>(null)
const checkRequestError = atom<ActionReport | null>(null)
const startingSetup = atom<string | null>(null)
const setupReport = atom<(ActionReport & { ok: boolean }) | null>(null)
let latestRefresh = 0
let latestInspection = 0

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}

function clearSelection(): void {
  latestInspection++
  set(selected, null)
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
    set(snapshot, answer)
    set(requestError, null)
    if (pick === null) return
    if (previous?.focusedWorkspaceId !== answer.focusedWorkspaceId || previous?.projectId !== answer.projectId ||
        !answer.worktrees.some((w) => w.workspaceId === pick.workspaceId)) {
      clearSelection()
    } else if (answer.error === null) {
      await inspect(pick.workspaceId)
    }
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

async function setupHooks(workspaceId: string): Promise<void> {
  set(startingSetup, workspaceId)
  set(setupReport, null)
  try {
    const answer = await plugin.request('hookah.setup', { workspaceId })
    set(setupReport, { workspaceId, ...answer })
  } catch (e) {
    set(setupReport, { workspaceId, ok: false, message: errorMessage(e) })
  } finally {
    set(startingSetup, null)
    void refresh()
  }
}

export function setup(ctx: PanelContext): void {
  ctx.subscriptions.push(plugin.on('hookah.changed', ({ workspaceId }) => {
    if (workspaceId === null) {
      clearSelection()
      set(snapshot, null)
      set(requestError, null)
    }
    void refresh()
  }))
  void refresh()
}

const DASH = '\u2014'

function problems(count: number): string {
  return count + (count === 1 ? ' problem' : ' problems')
}

function standing(row: WorktreeRow): string {
  if (row.statusError !== null) return 'Status unavailable'
  switch (row.overall) {
    case 'pass': return 'Passed'
    case 'degraded': return 'Skipped'
    case 'fail': return problems(row.problems)
    default: return 'Unchecked'
  }
}

function standingTone(row: WorktreeRow): 'success' | 'warning' | 'danger' | 'neutral' {
  if (row.statusError !== null || row.overall === 'degraded') return 'warning'
  if (row.overall === 'fail') return 'danger'
  if (row.overall === 'pass') return 'success'
  return 'neutral'
}

function slopTone(index: number): 'success' | 'neutral' | 'warning' | 'danger' {
  if (index <= 20) return 'success'
  if (index <= 45) return 'neutral'
  if (index <= 70) return 'warning'
  return 'danger'
}

function projectName(worktreePath: string, root: string): string {
  const path = worktreePath.replaceAll('\\', '/')
  const project = root.replaceAll('\\', '/')
  if (project === path) return 'Worktree root'
  const prefix = path.endsWith('/') ? path : path + '/'
  return project.startsWith(prefix) ? project.slice(prefix.length) : project.split('/').at(-1) || root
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
      <Row justify="between" align="center" wrap>
        <Row gap="xs" align="center" wrap>
          <Heading level={2}>{worktree.name}</Heading>
          <Badge tone={unavailable ? 'warning' : standingTone(worktree)}>{unavailable ? 'Status unavailable' : standing(worktree)}</Badge>
          {ecosystems.map((ecosystem) => <Badge key={ecosystem}>{ecosystem}</Badge>)}
        </Row>
        <Row gap="xs" align="center" wrap>
          {worktree.workspaceId !== focusId && (
            <Button variant="ghost" size="sm" onPress={clearSelection}>Back to focused</Button>
          )}
          <Button size="sm" variant="solid" icon="play" disabled={unavailable || worktree.running || pending !== null}
            onPress={() => check(worktree.workspaceId)}>
            {worktree.running || pending === worktree.workspaceId ? 'Checking\u2026' : 'Check now'}
          </Button>
          <IconButton icon="refresh" label="Refresh" size="sm" onPress={refresh} />
        </Row>
      </Row>
      {worktree.branch !== null && worktree.branch !== worktree.name && <Text muted size="xs">{worktree.branch}</Text>}
    </Stack>
  )
}

function Metrics({ worktree, unavailable }: { worktree: WorktreeRow; unavailable: boolean }) {
  const health = worktree.projects.flatMap((project) => project.health)
  const missing = health.filter((tool) => tool.state === 'missing').length
  const hasToolchain = worktree.projects.some((project) => project.toolchain !== null)
  const { overall, changed } = worktree.slop
  return (
    <Grid columns={3} gap="xs">
      <Box border radius="sm" padding="sm" gap="xs">
        <Text muted size="xs">Checks</Text>
        <Text weight="semibold">{unavailable ? 'Unavailable' : standing(worktree)}</Text>
        <Text muted size="xs">
          {worktree.overall !== 'fail' && worktree.atMs !== null && <>{problems(worktree.problems)} {'\u00b7'} </>}
          {worktree.atMs !== null && worktree.atMs > 0 ? <RelativeTime at={worktree.atMs} format="short" /> : DASH}
        </Text>
      </Box>
      <Box border radius="sm" padding="sm" gap="xs">
        <Text muted size="xs">Tools</Text>
        <Text weight="semibold">{hasToolchain ? (health.length - missing) + ' active' : DASH}</Text>
        {missing > 0 && <Text tone="warning" size="xs">{missing} missing</Text>}
      </Box>
      <Box border radius="sm" padding="sm" gap="xs">
        <Text muted size="xs">Sloppiness</Text>
        <Text weight="semibold" tone={overall === null ? 'neutral' : slopTone(overall.index)}>
          {overall === null ? DASH : overall.index + '/100'}
        </Text>
        {changed !== null && <Text tone={slopTone(changed.index)} size="xs">Changed: {changed.index}</Text>}
      </Box>
    </Grid>
  )
}

function toolResult(tool: ToolHealthRow): string {
  if (tool.state !== 'fail') return tool.state
  return tool.count + (tool.count === 1 ? ' issue' : ' issues')
}

function Tools({ worktree, unavailable }: { worktree: WorktreeRow; unavailable: boolean }) {
  const pending = read(startingSetup)
  const report = read(setupReport)
  const feedback = report?.workspaceId === worktree.workspaceId ? report : null
  const projects = worktree.projects.filter((p) => p.toolchain !== null)
  const hints = [...new Set(projects.flatMap((p) => p.health.flatMap((tool) => tool.hint === null ? [] : [tool.hint])))]
  const needsSetup = worktree.agentHooks.some((h) => h.scope === 'project')

  if (projects.length === 0 && worktree.agentHooks.length === 0 && feedback === null) return null
  return (
    <Card title="Tools">
      <Stack gap="sm">
        {projects.map(({ root, health }) => (
          <Stack key={root} gap="xs">
            {worktree.projects.length > 1 && <Heading level={3}>{projectName(worktree.path, root)}</Heading>}
            <Table label="Tool health" emptyText="No configured tools"
              columns={[
                { key: 'kind', label: 'Check', width: 'sm' },
                { key: 'tool', label: 'Tool' },
                { key: 'health', label: 'Health', width: 'sm' }
              ]}
              rows={health.map((tool) => ({
                key: tool.kind + ':' + tool.name, cells: { kind: tool.kind, tool: tool.name, health: toolResult(tool) }
              }))}
            />
          </Stack>
        ))}
        {hints.length > 0 && <Collapsible title="Install hints"><Code block>{hints.join('\n')}</Code></Collapsible>}
        {worktree.agentHooks.length > 0 && (
          <Row gap="xs" wrap align="center">
            <Text weight="semibold" size="xs">Agent hooks</Text>
            {worktree.agentHooks.map(({ harness, scope }) => (
              <Badge key={harness} tone={scope === null ? 'success' : 'warning'}>
                {harness} {scope === null ? 'ok' : scope === 'project' ? 'missing' : 'needs user hooks'}
              </Badge>
            ))}
            {needsSetup && (
              <Button size="sm" variant="outline" disabled={unavailable || pending !== null}
                onPress={() => setupHooks(worktree.workspaceId)}>
                {pending === worktree.workspaceId ? 'Setting up\u2026' : 'Setup hooks'}
              </Button>
            )}
          </Row>
        )}
        {feedback !== null && <Callout tone={feedback.ok ? 'success' : 'warning'}><Code block>{feedback.message}</Code></Callout>}
      </Stack>
    </Card>
  )
}

const DIMENSIONS: Record<string, string> = {
  complexity: 'Complexity & Erosion',
  complexityerosion: 'Complexity & Erosion',
  complexityanderosion: 'Complexity & Erosion',
  duplication: 'Duplication',
  aihygiene: 'AI Hygiene',
  safetyescapes: 'Safety Escapes'
}

function Sloppiness({ slop: { overall, changed } }: { slop: WorktreeRow['slop'] }) {
  const report = overall ?? changed
  if (report === null) return null
  return (
    <Card title="Sloppiness">
      <Stack gap="sm">
        <Progress label={overall === null ? 'Changed files sloppiness index' : 'Sloppiness index'} value={report.index} />
        <Row justify="between" align="center" gap="xs" wrap>
          {overall !== null && <Text size="xs">{`Index: ${overall.index}/100 (lower is better)`}</Text>}
          {changed !== null && <Text size="xs">{`Changed files: ${changed.index}/100`}</Text>}
          {(overall?.partial || changed?.partial) && <Badge tone="warning">partial</Badge>}
        </Row>
        {report.dimensions.length > 0 && (
          <KeyValue label="Dimensions" items={report.dimensions.map(({ dimension, points, degraded }) => ({
            label: DIMENSIONS[dimension.toLowerCase().replace(/[^a-z]/g, '')] ?? dimension,
            value: points + ' pts', tone: degraded ? 'warning' : 'neutral'
          }))} />
        )}
        {report.topFiles.length > 0 && (
          <Table label="Hotspot files"
            columns={[
              { key: 'file', label: 'File' },
              { key: 'score', label: 'Score', width: 'xs', align: 'end' },
              { key: 'maxCc', label: 'Max CC', width: 'xs', align: 'end' },
              { key: 'issues', label: 'Issues', width: 'xs', align: 'end' }
            ]}
            rows={report.topFiles.map(({ path, score, maxCc, findings }) => ({
              key: path, cells: { file: path, score, maxCc, issues: findings }
            }))}
          />
        )}
      </Stack>
    </Card>
  )
}

function findingsStatus(project: ProjectHealth): project is ProjectHealth & { status: StatusEntry } {
  return project.status !== null && (project.status.lines.length > 0 || project.status.detail !== null)
}

function Findings({ worktree }: { worktree: WorktreeRow }) {
  const requestFailure = read(checkRequestError)
  const checkError = requestFailure?.workspaceId === worktree.workspaceId ? requestFailure.message : worktree.checkError
  const affected = worktree.projects.filter(findingsStatus)
  if (affected.length === 0 && worktree.statusError === null && checkError === null) return null
  return (
    <Card title="Active findings">
      <Stack gap="sm">
        {worktree.statusError !== null && (
          <Callout tone="warning" title="Could not read check status">{worktree.statusError}</Callout>
        )}
        {checkError !== null && <Callout tone="warning" title="Manual check could not run">{checkError}</Callout>}
        {affected.map(({ root, status }) => (
          <Stack key={root} gap="xs">
            {worktree.projects.length > 1 && <Text weight="semibold" size="xs">{projectName(worktree.path, root)}</Text>}
            {status.detail !== null && <Callout tone="warning">{status.detail}</Callout>}
            {status.lines.length > 0 && <Code block>{status.lines.join('\n')}</Code>}
          </Stack>
        ))}
      </Stack>
    </Card>
  )
}

function Siblings({ worktrees, pick, unavailable }: {
  worktrees: WorktreeRow[]
  pick: Selection | null
  unavailable: boolean
}) {
  if (worktrees.length === 0) return null
  return (
    <Table label="Project worktrees" selectionMode="single"
      selected={pick === null ? [] : [pick.workspaceId]}
      onSelectionChange={({ keys }) => {
        if (keys.length === 0) clearSelection()
        else if (worktrees.some((w) => w.workspaceId === keys[0])) void inspect(keys[0])
      }}
      columns={[
        { key: 'name', label: 'Worktree' },
        { key: 'result', label: 'Result', width: 'sm' },
        { key: 'when', label: 'Checked', width: 'xs' }
      ]}
      rows={worktrees.map((w) => ({
        key: w.workspaceId,
        cells: {
          name: w.name,
          result: unavailable ? 'Unavailable' : w.running ? 'Checking' : w.checkError !== null ? 'Check error' : standing(w),
          when: w.atMs === null || w.atMs <= 0 ? DASH : { type: 'relative', at: w.atMs, format: 'short' }
        }
      }))}
    />
  )
}

export default function Panel() {
  const data = read(snapshot)
  const pick = read(selected)
  const unavailable = read(requestError) ?? data?.error ?? null
  const focusId = data?.focusedWorkspaceId ?? null
  const focus = data?.worktrees.find((w) => w.workspaceId === focusId) ?? null
  const siblings = data?.worktrees.filter((w) => w.workspaceId !== focusId) ?? []
  const current = pick === null ? focus : pick.worktree
  return (
    <Stack gap="md">
      {unavailable !== null && <Callout tone="warning" title="Hookah status unavailable">{unavailable}</Callout>}
      {data === null && unavailable === null && <Spinner label="Reading Hookah status" />}
      {data !== null && unavailable === null && focus === null && <EmptyState title="No local worktree focused" icon="branch" />}
      {current === null && (unavailable !== null || pick !== null) && (
        <Row gap="xs">
          {pick !== null && <Button variant="ghost" size="sm" onPress={clearSelection}>Back to focused</Button>}
          <IconButton icon="refresh" label="Refresh" size="sm" onPress={refresh} />
        </Row>
      )}
      {pick?.error && <Callout tone="warning" title="Could not inspect worktree">{pick.error}</Callout>}
      {pick !== null && current === null && !pick.error && unavailable === null && <Spinner label="Inspecting worktree" />}
      {current !== null && (
        <>
          <DashboardBar worktree={current} focusId={focusId} unavailable={unavailable !== null} />
          <Metrics worktree={current} unavailable={unavailable !== null} />
          <Tools worktree={current} unavailable={unavailable !== null} />
          <Sloppiness slop={current.slop} />
          <Findings worktree={current} />
        </>
      )}
      <Siblings worktrees={siblings} pick={pick} unavailable={unavailable !== null} />
    </Stack>
  )
}
