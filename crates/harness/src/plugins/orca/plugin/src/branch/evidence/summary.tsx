import { Badge, Box, Grid, Row, Stack, Text } from 'orca'
import type { BranchReport, EvidenceSummary, RoleEvidenceSummary } from '../../protocol'
import { dot } from '../../slop/metrics'

const roleMetrics = [
  ['Complexity excess', 'structuralExcess'],
  ['Items over limit', 'overLimitEntities'],
  ['Repeated lines', 'duplicatedLines'],
  ['Review items', 'reviewSites'],
  ['Findings', 'findingsCount']
] as const satisfies ReadonlyArray<readonly [string, keyof RoleEvidenceSummary]>

const kpiIndices = [0, 2, 3] as const
const signed = (value: number) => value > 0 ? `+${value}` : String(value)
const deltaTone = (value: number) => value > 0 ? 'danger' : value < 0 ? 'success' : 'neutral'

function measuredRoles(prior: EvidenceSummary, current: EvidenceSummary) {
  const prod = prior.measuredProductionFiles > 0 || current.measuredProductionFiles > 0
  const test = prior.measuredTestFiles > 0 || current.measuredTestFiles > 0
  return { prod, test }
}

function roleDeltas(before: RoleEvidenceSummary, after: RoleEvidenceSummary): number[] {
  return roleMetrics.map(([, key]) => after[key] - before[key])
}

function outcome(deltas: number[], partial: boolean, measuredAny: boolean) {
  if (partial) return { label: 'Partial comparison', tone: 'warning' } as const
  const higher = deltas.some((delta) => delta > 0)
  const lower = deltas.some((delta) => delta < 0)
  if (higher && lower) return { label: 'Mixed changes', tone: 'warning' } as const
  if (higher) return { label: 'Regressed', tone: 'danger' } as const
  if (lower) return { label: 'Improved', tone: 'success' } as const
  return { label: measuredAny ? 'No change' : 'Unmeasured', tone: 'neutral' } as const
}

function roleLabel(prod: boolean, test: boolean): string {
  if (prod && test) return 'Production and test files'
  if (prod) return 'Production files'
  if (test) return 'Test files'
  return 'No measured files'
}

function rowsForRole(before: RoleEvidenceSummary, after: RoleEvidenceSummary, prefix: string) {
  return roleMetrics.map(([label, key]) => {
    const prior = before[key]
    const next = after[key]
    return {
      key: `${prefix}${key}`,
      cells: { metric: `${prefix}${label}`, before: prior, after: next, delta: signed(next - prior) }
    }
  })
}

export function metricRows(report: BranchReport) {
  const prior = report.before.summary
  const current = report.after.summary
  const { prod, test } = measuredRoles(prior, current)
  if (prod && test) {
    return [
      ...rowsForRole(prior.production, current.production, `Production${dot}`),
      ...rowsForRole(prior.test, current.test, `Test${dot}`)
    ]
  }
  if (!prod && test) return rowsForRole(prior.test, current.test, `Test${dot}`)
  return rowsForRole(prior.production, current.production, '')
}

function testRoleLine(before: RoleEvidenceSummary, after: RoleEvidenceSummary): string {
  const parts = [0, 2, 3, 4].map((index) => {
    const [name, key] = roleMetrics[index]
    const delta = after[key] - before[key]
    return `${name} ${signed(delta)} (${before[key]} \u2192 ${after[key]})`
  })
  return `Test files: ${parts.join(dot)}`
}

function combinedDeltas(prior: EvidenceSummary, current: EvidenceSummary, prod: boolean, test: boolean, primary: number[]): number[] {
  if (prod && test) return primary.concat(roleDeltas(prior.test, current.test))
  return prod || test ? primary : [current.totalFindings - prior.totalFindings]
}

function summaryPlan(report: BranchReport) {
  const prior = report.before.summary
  const current = report.after.summary
  const { prod, test } = measuredRoles(prior, current)
  const useTest = !prod && test
  const primaryBefore = useTest ? prior.test : prior.production
  const primaryAfter = useTest ? current.test : current.production
  const primaryDeltas = roleDeltas(primaryBefore, primaryAfter)
  const deltas = combinedDeltas(prior, current, prod, test, primaryDeltas)
  const change = kpiIndices.map((index) => {
    const [name, key] = roleMetrics[index]
    return { name, before: primaryBefore[key], after: primaryAfter[key], delta: primaryDeltas[index] }
  })
  return { prod, test, prior, current, change, result: outcome(deltas, report.before.partial || report.after.partial, prod || test) }
}

export function BranchSummary({ report }: { report: BranchReport }) {
  const { prod, test, prior, current, change, result } = summaryPlan(report)
  return (
    <Stack gap="xs">
      <Row gap="xs" align="center" justify="between" wrap>
        <Text size="sm" weight="semibold">Evidence change</Text>
        <Badge tone={result.tone}>{result.label}</Badge>
      </Row>
      <Text muted size="xs">{roleLabel(prod, test)}</Text>
      <Grid columns={3} gap="xs">
        {change.map(({ name, before, after, delta }) => (
          <Box key={name} background="card" border={deltaTone(delta)} radius="sm" padding="xs" gap="xs">
            <Text size="xs" muted>{name}</Text>
            <Text size="md" weight="semibold" tone={deltaTone(delta)}>{signed(delta)}</Text>
            <Text size="xs">{`${before} \u2192 ${after}`}</Text>
          </Box>
        ))}
      </Grid>
      {prod && test && <Text muted size="xs">{testRoleLine(prior.test, current.test)}</Text>}
    </Stack>
  )
}
