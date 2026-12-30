import { Box, Grid, Stack, Text } from 'orca'
import type { BranchReport, SlopEvidence } from '../../protocol'
import { RateRing } from '../../slop/chart/ring'

function ratios(report: SlopEvidence) {
  const structural = report.families.find((family) => family.family === 'structural')
  const duplication = report.families.find((family) => family.family === 'duplication')
  return [structural?.context.over_limit_fraction ?? null, duplication?.context.duplicated_fraction ?? null]
}

function RatioPair({ label, before, after, target }: {
  label: string; before: number | null; after: number | null; target: string
}) {
  const alone = before === null || after === null || before === after
  const tone = alone ? 'accent' : after > before ? 'danger' : 'success'
  return (
    <Box border radius="sm" padding="xs" gap="xs">
      <Text size="xs" weight="semibold">{label}</Text>
      <Grid columns={2} gap="xs">
        <Stack align="center" gap="xs">
          <RateRing fraction={before} />
          <Text size="xs" muted>Base</Text>
        </Stack>
        <Stack align="center" gap="xs">
          <RateRing fraction={after} tone={tone} />
          <Text size="xs" muted>{target}</Text>
        </Stack>
      </Grid>
    </Box>
  )
}

export function BranchRates({ report, target }: { report: BranchReport; target: string }) {
  const [overBefore, dupBefore] = ratios(report.before)
  const [overAfter, dupAfter] = ratios(report.after)
  return (
    <Grid columns={2} gap="xs">
      <RatioPair label="Entities over limit" before={overBefore} after={overAfter} target={target} />
      <RatioPair label="Duplicated lines" before={dupBefore} after={dupAfter} target={target} />
    </Grid>
  )
}
