import { Box, Grid, List, ListItem, Stack, Text } from 'orca'
import type { WorktreeRow } from '../protocol'
import { formatChangedEvidence } from '../slop/evidence'
import { standing } from './overview'

export default function Worktrees({ worktrees, focusId, selectedId, unavailable, onSelect }: {
  worktrees: WorktreeRow[]
  focusId: string | null
  selectedId: string | null
  unavailable: boolean
  onSelect: (id: string) => void
}) {
  const issues = (w: WorktreeRow) => w.overall === 'fail' || w.statusError !== null || w.checkError !== null
  return (
    <Stack gap="sm">
      <Grid columns={3} gap="xs">
        {[
          ['Total', worktrees.length],
          ['Passing', worktrees.filter((w) => w.overall === 'pass' && !issues(w)).length],
          ['Issues', worktrees.filter(issues).length]
        ].map(([label, value]) => (
          <Box key={label} border background="card" radius="md" padding="sm" gap="xs">
            <Text muted size="xs">{label}</Text>
            <Text weight="semibold">{value}</Text>
          </Box>
        ))}
      </Grid>
      <List label="Project worktrees">
        {worktrees.map((w) => {
          const diff = w.slop.changed
          const detail = [
            w.branch !== w.name ? w.branch : null,
            unavailable ? 'Status unavailable' : w.running ? 'Checking' : w.checkError !== null ? 'Check error' : standing(w),
            diff === null ? null : formatChangedEvidence(diff, ' \u00b7 '),
            w.workspaceId === focusId ? 'focused' : null
          ].filter(Boolean).join(' \u00b7 ')
          return <ListItem key={w.workspaceId} title={w.name} description={detail} current={w.workspaceId === selectedId}
            onPress={() => onSelect(w.workspaceId)} />
        })}
      </List>
      {worktrees.length === 1 && <Text muted size="xs">Sibling worktrees of this project will appear here.</Text>}
    </Stack>
  )
}
