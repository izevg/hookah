import { Badge, Box, Grid, Row, Stack, Text } from 'orca'
import type { BranchReport } from '../../protocol'

const indicators = [
  ['Excess', 'structuralExcess'], ['Dup lines', 'duplicatedLines'], ['Review sites', 'reviewSites']
] as const

const signed = (value: number) => value > 0 ? `+${value}` : String(value)
const deltaTone = (value: number) => value > 0 ? 'danger' : value < 0 ? 'success' : 'neutral'

function outcome(deltas: number[], partial: boolean) {
  if (partial) return { label: 'Partial comparison', tone: 'warning' } as const
  const higher = deltas.some((delta) => delta > 0)
  const lower = deltas.some((delta) => delta < 0)
  if (higher && lower) return { label: 'Mixed changes', tone: 'warning' } as const
  if (higher) return { label: 'Regressed', tone: 'danger' } as const
  if (lower) return { label: 'Improved', tone: 'success' } as const
  return { label: 'No change', tone: 'neutral' } as const
}

export function BranchSummary({ report }: { report: BranchReport }) {
  const prior = report.before.summary
  const current = report.after.summary
  const change = indicators.map(([name, key]) => ({
    name, before: prior[key], after: current[key], delta: current[key] - prior[key]
  }))
  const result = outcome(change.map(({ delta }) => delta).concat(
    current.totalFindings - prior.totalFindings, current.overLimitEntities - prior.overLimitEntities
  ), report.before.partial || report.after.partial)
  return (
    <Stack gap="xs">
      <Row gap="xs" align="center" justify="between" wrap>
        <Text size="sm" weight="semibold">Evidence change</Text>
        <Badge tone={result.tone}>{result.label}</Badge>
      </Row>
      <Grid columns={3} gap="xs">
        {change.map(({ name, before, after, delta }) => (
          <Box key={name} background="card" border={deltaTone(delta)} radius="sm" padding="xs" gap="xs">
            <Text size="xs" muted>{name}</Text>
            <Text size="md" weight="semibold" tone={deltaTone(delta)}>{signed(delta)}</Text>
            <Text size="xs">{`${before} \u2192 ${after}`}</Text>
          </Box>
        ))}
      </Grid>
    </Stack>
  )
}
