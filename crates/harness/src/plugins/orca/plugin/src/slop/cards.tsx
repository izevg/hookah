import { Badge, Box, Code, Collapsible, Grid, Heading, Progress, Row, Stack, Table, Text } from 'orca'
import type { EvidenceFamily, ExternalAnalyzer, SlopEvidence, StructuralContext } from '../protocol'
import { RateRing } from './chart/ring'
import { isPartial } from './evidence'
import { dot, findingRuleCounts, headlineMetrics, measured, percent, reviewCounts, riskTone, structuralAxes } from './metrics'

export function Reasons({ reasons }: { reasons: string[] }) {
  return <>{[...new Set(reasons)].map((reason) => <Text key={reason} size="xs">{reason}</Text>)}</>
}

export function EvidenceSummary({ report }: { report: SlopEvidence }) {
  const { totalFiles, peerUniverse, displayedFiles } = report.selection
  const shown = displayedFiles < totalFiles ? ` (${displayedFiles} shown)` : ''
  return (
    <Stack gap="xs">
      <Grid columns={3} gap="xs">
        {headlineMetrics(report).map(([label, value, detail, tone]) => (
          <Box key={label} background="card" border radius="md" padding="xs" gap="xs">
            <Text muted size="xs">{label}</Text>
            <Text size="md" weight="semibold" tone={tone}>{String(value)}</Text>
            <Text size="xs">{detail}</Text>
          </Box>
        ))}
      </Grid>
      <Row wrap align="center" gap="xs">
        <Text muted size="xs">{`${totalFiles} ${totalFiles === 1 ? 'file' : 'files'}${shown}${dot}${peerUniverse} peers`}</Text>
        {isPartial(report) && <Badge tone="warning">Partial</Badge>}
      </Row>
      <Reasons reasons={report.reasons} />
    </Stack>
  )
}

function StructuralAxes({ context }: { context: StructuralContext }) {
  const rows = structuralAxes(context)
  if (rows.length === 0) return <Text muted size="xs">{context.over_limit_fraction === null
    ? 'No structural measurements in this scope.' : 'No excess across the five structural axes.'}</Text>
  return (
    <Table label="Structural axes"
      columns={[
        { key: 'axis', label: 'Axis' },
        { key: 'over', label: 'Over', width: 'xs', align: 'end' },
        { key: 'distribution', label: 'P90/Max', width: 'sm', align: 'end' },
        { key: 'excess', label: 'Excess', width: 'xs', align: 'end' }
      ]}
      rows={rows.map((axis) => ({
        key: axis.key, cells: {
          axis: axis.label, over: axis.over_limit,
          distribution: `${measured(axis.p90)}/${measured(axis.max)}`, excess: axis.excess
        }
      }))} />
  )
}

function Structural({ row }: { row: Extract<EvidenceFamily, { family: 'structural' }> }) {
  const { cc_p50, cc_p90, cc_max, excess_per_ksloc, functions, files, over_limit_fraction } = row.context
  const pct = percent(over_limit_fraction)
  return (
    <>
      {pct !== null && <Grid columns={2} gap="xs">
        <Gauge label="Measured entities" count={functions + files} value={100} />
        <Gauge label="Entities over structural limits" caption="Over limit"
          count={row.extensive.over_limit_entities} value={pct} risk />
      </Grid>}
      <Text size="xs">{`CC p50 ${measured(cc_p50)} / p90 ${measured(cc_p90)} / max ${measured(cc_max)}`}</Text>
      <Text muted size="xs">{`${excess_per_ksloc?.toFixed(1) ?? 'N/A'} excess/kSLOC${dot}${functions} functions${dot}${files} files`}</Text>
      <StructuralAxes context={row.context} />
    </>
  )
}

function Gauge({ label, caption = label, count, value, risk = false }: {
  label: string; caption?: string; count: number; value: number; risk?: boolean
}) {
  const tone = risk ? riskTone(value) : 'accent'
  return (
    <Box border={tone} radius="sm" padding="xs" gap="xs">
      <Text size="xs" tone={tone}>{caption}</Text>
      <Text weight="semibold" size="sm">{String(count)}</Text>
      <Progress label={label} labelHidden value={value} />
    </Box>
  )
}

function Duplication({ row }: { row: Extract<EvidenceFamily, { family: 'duplication' }> }) {
  const { exact_lines, parameterized_lines, clone_groups } = row.extensive
  const { eligible_lines, duplicated_fraction } = row.context
  const pct = percent(duplicated_fraction)
  return (
    <>
      {pct !== null && <Progress label="Duplicated eligible lines" labelHidden value={pct} />}
      <Row align="center" gap="sm">
        {pct !== null && <RateRing fraction={duplicated_fraction} tone={riskTone(pct)} />}
        <Stack gap="xs">
          <Text size="xs">{`${exact_lines} exact${dot}${parameterized_lines} parameterized`}</Text>
          <Text muted size="xs">{`${clone_groups} clone groups${dot}${eligible_lines} eligible lines`}</Text>
        </Stack>
      </Row>
    </>
  )
}

function Review({ row }: { row: Extract<EvidenceFamily, { family: 'review' }> }) {
  const counts = reviewCounts(row)
  return (
    <>
      <Text size="xs">{counts.length > 0 ? counts.join(dot) : 'No review sites'}</Text>
      <Text muted size="xs">{`${row.context.sloc} source lines`}</Text>
    </>
  )
}

const names = { structural: 'Structural', duplication: 'Duplication', review: 'Review' }

function familyRate(row: EvidenceFamily): string {
  if (row.family === 'review') {
    const rate = row.context.sites_per_ksloc
    return rate === null ? 'N/A' : `${rate.toFixed(1)} / kSLOC`
  }
  const structural = row.family === 'structural'
  const pct = percent(structural ? row.context.over_limit_fraction : row.context.duplicated_fraction)
  return pct === null ? 'N/A' : `${pct.toFixed(1)}%${structural ? ' over limit' : ''}`
}

function familyTone(row: EvidenceFamily) {
  if (row.family === 'review') return 'neutral'
  const fraction = row.family === 'structural' ? row.context.over_limit_fraction : row.context.duplicated_fraction
  return fraction === null ? 'neutral' : riskTone(fraction * 100)
}

export function EvidenceFamilies({ report }: { report: SlopEvidence }) {
  return <>{report.families.map((row) => (
    <Box key={row.family} border background="card" radius="md" padding="sm" gap="xs">
      <Row align="center" justify="between" gap="xs" wrap>
        <Row align="center" gap="xs" wrap>
          <Text weight="semibold" size="sm">{names[row.family]}</Text>
          {row.status !== 'complete' && (
            <Badge tone={row.status === 'incomplete' || row.status === 'unavailable' ? 'warning' : 'neutral'}>
              {row.status}
            </Badge>
          )}
        </Row>
        <Text weight="semibold" size="xs" tone={familyTone(row)}>{familyRate(row)}</Text>
      </Row>
      {row.family === 'structural' && <Structural row={row} />}
      {row.family === 'duplication' && <Duplication row={row} />}
      {row.family === 'review' && <Review row={row} />}
      <Reasons reasons={row.reasons} />
    </Box>
  ))}</>
}

const analyzerStatus = {
  pass: ['ok', 'success'], ok: ['ok', 'success'], fail: ['fail', 'danger'],
  skipped: ['skipped', 'neutral'], timeout: ['timeout', 'warning'],
  error: ['error', 'warning'], unavailable: ['unavailable', 'warning']
} as const

function AnalyzerCard({ entry }: { entry: ExternalAnalyzer }) {
  const [status, tone] = analyzerStatus[entry.status]
  const rules = findingRuleCounts(entry.findings)
  return (
    <Box border background="card" radius="md" padding="sm" gap="xs">
      <Row align="center" justify="between" gap="xs" wrap>
        <Text weight="semibold" size="sm">{entry.engine}</Text>
        <Badge tone={tone}>{status}</Badge>
      </Row>
      {entry.healthScore !== null && <>
        <Text size="xs">{`Health ${entry.healthScore}/100`}</Text>
        <Progress label={`${entry.engine} health score`} labelHidden value={entry.healthScore} />
      </>}
      <Text size="xs">{`${entry.findingsCount} ${entry.findingsCount === 1 ? 'finding' : 'findings'}`}</Text>
      {entry.detail && <Text muted size="xs">{entry.detail}</Text>}
      {rules.size > 0 && <Row gap="xs" wrap>
        <Text muted size="xs">Listed rules</Text>
        {[...rules].map(([rule, count]) => <Badge key={rule}>{`${rule} (${count})`}</Badge>)}
      </Row>}
      {entry.findings.length > 0 && <Collapsible title={`${entry.engine} findings`}>
        <Code block>{entry.findings.join('\n')}</Code>
      </Collapsible>}
    </Box>
  )
}

export function ExternalAnalyzers({ entries }: { entries: ExternalAnalyzer[] }) {
  if (entries.length === 0) return null
  return (
    <Stack gap="xs">
      <Heading level={3}>External analyzers</Heading>
      {entries.map((entry, index) => <AnalyzerCard key={`${entry.engine}:${index}`} entry={entry} />)}
    </Stack>
  )
}
