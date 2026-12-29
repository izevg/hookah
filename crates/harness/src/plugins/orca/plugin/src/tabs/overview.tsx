import { Box, Callout, Card, Code, Grid, Heading, Link, RelativeTime, Row, Stack, Table, Text } from 'orca'
import type { SlopSummary, ToolHealthRow, WorktreeRow } from '../protocol'
import { formatEvidence, isCleanEvidence, isEmptyScope, isPartial } from '../slop/evidence'

export function standing(row: WorktreeRow): string {
  if (row.statusError !== null) return 'Status unavailable'
  switch (row.overall) {
    case 'pass': return 'Passed'
    case 'degraded': return 'Skipped'
    case 'fail': return `${row.problems} ${row.problems === 1 ? 'problem' : 'problems'}`
    default: return 'Unchecked'
  }
}

export function standingTone(row: WorktreeRow): 'success' | 'warning' | 'danger' | 'neutral' {
  if (row.statusError !== null || row.overall === 'degraded') return 'warning'
  if (row.overall === 'fail') return 'danger'
  if (row.overall === 'pass') return 'success'
  return 'neutral'
}

function slopTone(report: SlopSummary | null): 'success' | 'neutral' | 'warning' {
  if (report === null) return 'neutral'
  if (isPartial(report)) return 'warning'
  return isCleanEvidence(report) ? 'success' : 'neutral'
}

function changedLabel(changed: SlopSummary): string {
  return isEmptyScope(changed) ? 'no changes' : formatEvidence(changed)
}

function projectName(worktreePath: string, root: string): string {
  const path = worktreePath.replaceAll('\\', '/')
  const project = root.replaceAll('\\', '/')
  if (project === path) return 'Worktree root'
  const prefix = path.endsWith('/') ? path : path + '/'
  return project.startsWith(prefix) ? project.slice(prefix.length) : project.split('/').at(-1) || root
}

function toolResult(tool: ToolHealthRow): string {
  return tool.state === 'fail' ? `${tool.count} ${tool.count === 1 ? 'issue' : 'issues'}` : tool.state
}

function ToolHealth({ worktree }: { worktree: WorktreeRow }) {
  const projects = worktree.projects.filter((project) => project.toolchain !== null)
  if (projects.length === 0) return null
  return (
    <Stack gap="xs">
      <Heading level={3}>Tool health</Heading>
      {projects.map(({ root, health }) => (
        <Stack key={root} gap="xs">
          {worktree.projects.length > 1 && <Text weight="semibold" size="xs">{projectName(worktree.path, root)}</Text>}
          <Table label={worktree.projects.length > 1 ? `Tool health for ${projectName(worktree.path, root)}` : 'Tool health'}
            emptyText="No configured tools"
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
    </Stack>
  )
}

function ActiveFindings({ worktree, checkError }: { worktree: WorktreeRow; checkError: string | null }) {
  const affected = worktree.projects.flatMap(({ root, status }) =>
    status !== null && (status.lines.length > 0 || status.detail !== null) ? [{ root, status }] : [])
  if (affected.length === 0 && worktree.statusError === null && checkError === null) return null
  return (
    <Card title="Active findings">
      <Box scroll="y" maxHeight={160} gap="xs">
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
      </Box>
    </Card>
  )
}

function SlopCard({ slop: { overall, changed }, onDetails, onBranch }: {
  slop: WorktreeRow['slop']; onDetails: () => void; onBranch: () => void
}) {
  return (
    <Box border={slopTone(overall ?? changed)} background="card" radius="md" padding="sm" gap="xs">
      <Text muted size="xs">Sloppiness</Text>
      <Text size="md" weight="semibold" tone={slopTone(overall)}>
        {overall === null ? 'Unavailable' : formatEvidence(overall)}
      </Text>
      {changed !== null && <Text muted size="xs">{`Changed: ${changedLabel(changed)}`}</Text>}
      <Row gap="xs" wrap>
        {(overall !== null || changed !== null) && <Link onPress={onDetails}>Details</Link>}
        <Link onPress={onBranch}>Branch diff</Link>
      </Row>
    </Box>
  )
}

function ToolsAndHooksCards({ worktree, onConfigure }: { worktree: WorktreeRow; onConfigure: () => void }) {
  const health = worktree.projects.flatMap((project) => project.health)
  const missing = health.filter((tool) => tool.state === 'missing').length
  const ready = worktree.agentHooks.filter((agent) => agent.scope === null).length
  const needsHooks = ready < worktree.agentHooks.length
  return (
    <>
      <Box border={missing > 0 ? 'warning' : 'neutral'} background="card" radius="md" padding="sm" gap="xs">
        <Text muted size="xs">Tools</Text>
        <Text weight="semibold">{`${health.length - missing} active`}</Text>
        {missing > 0 && <Text tone="warning" size="xs">{`${missing} missing`}</Text>}
      </Box>
      <Box border={needsHooks ? 'warning' : 'neutral'} background="card" radius="md" padding="sm" gap="xs">
        <Text muted size="xs">Hooks</Text>
        <Text weight="semibold">{`${ready}/${worktree.agentHooks.length} ready`}</Text>
        {needsHooks && <><Text tone="warning" size="xs">Setup needed</Text><Link onPress={onConfigure}>Configure</Link></>}
      </Box>
    </>
  )
}

export default function Overview({ worktree, unavailable, checkError, onDetails, onBranch, onConfigure }: {
  worktree: WorktreeRow
  unavailable: boolean
  checkError: string | null
  onDetails: () => void
  onBranch: () => void
  onConfigure: () => void
}) {
  return (
    <Stack gap="sm">
      <Grid columns={2} gap="xs">
        <Box border={unavailable ? 'warning' : standingTone(worktree)} background="card" radius="md" padding="sm" gap="xs">
          <Text muted size="xs">Checks</Text>
          <Text weight="semibold">{unavailable ? 'Unavailable' : standing(worktree)}</Text>
          {worktree.atMs !== null && worktree.atMs > 0 && <RelativeTime at={worktree.atMs} format="short" />}
        </Box>
        <SlopCard slop={worktree.slop} onDetails={onDetails} onBranch={onBranch} />
        <ToolsAndHooksCards worktree={worktree} onConfigure={onConfigure} />
      </Grid>
      <ToolHealth worktree={worktree} />
      <ActiveFindings worktree={worktree} checkError={checkError} />
    </Stack>
  )
}
