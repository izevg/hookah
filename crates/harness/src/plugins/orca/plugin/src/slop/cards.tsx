import { Badge, Box, Code, Collapsible, Grid, Heading, Progress, Row, Stack, Table, Text } from 'orca'
import type { EvidenceFamily, ExternalAnalyzer, SlopEvidence, StructuralContext } from '../protocol'
import { RateRing } from './chart/ring'
import { isPartial } from './evidence'
import {
  dot, findingRuleCounts, headlineMetrics, measured, percent, plural, reviewCounts, riskTone,
  structuralAxes, worstValue
} from './metrics'

export function Reasons({ reasons }: { reasons: string[] }) {
  return <>{[...new Set(reasons)].map((reason) => <Text key={reason} size="xs">{reason}</Text>)}</>
}

function peerNote(peerUniverse: SlopEvidence['selection']['peerUniverse']): string {
  if (peerUniverse === 'local') return `${dot}local files only`
  if (peerUniverse === 'branch') return `${dot}compared across branch`
  return ''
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
            <Text size="md" weight="semibold" tone={tone}>{value}</Text>
            <Text size="xs">{detail}</Text>
          </Box>
        ))}
      </Grid>
      <Row wrap align="center" gap="xs">
        <Text muted size="xs">{`${plural(totalFiles, 'file')} checked${shown}${peerNote(peerUniverse)}`}</Text>
        {isPartial(report) && <Badge tone="warning">Partial</Badge>}
      </Row>
      <Reasons reasons={report.reasons} />
    </Stack>
  )
}

function StructuralAxes({ context }: { context: StructuralContext }) {
  const rows = structuralAxes(context)
  if (rows.length === 0) return <Text muted size="xs">{context.over_limit_fraction === null
    ? 'No complexity or size checks in this scope.' : 'All functions and files are within limits.'}</Text>
  return (
    <Table label="Complexity and size checks"
      columns={[
        { key: 'axis', label: 'Check' },
        { key: 'over', label: 'Over', width: 'xs', align: 'end' },
        { key: 'worst', label: 'Worst', width: 'sm', align: 'end' }
      ]}
      rows={rows.map((axis) => ({
        key: axis.key, cells: {
          axis: axis.label, over: axis.over_limit,
          worst: worstValue(axis.max, axis.unit, axis.units)
        }
      }))} />
  )
}

function StructuralStats({ context, excess }: { context: StructuralContext; excess: number }) {
  const { cc_p50, cc_p90, cc_max, excess_per_ksloc, functions, files } = context
  const rows = structuralAxes(context)
  return (
    <Collapsible title="Statistical details" defaultOpen={false}>
      <Stack gap="xs">
        <Text size="xs">{`CC p50 ${measured(cc_p50)} / p90 ${measured(cc_p90)} / max ${measured(cc_max)}`}</Text>
        <Text muted size="xs">
          {`${excess} excess points (${excess_per_ksloc?.toFixed(1) ?? 'N/A'}/kSLOC)${dot}${plural(functions, 'function')}${dot}${plural(files, 'file')}`}
        </Text>
        {rows.length > 0 && (
          <Table label="Structural statistical distribution"
            columns={[
              { key: 'axis', label: 'Axis' },
              { key: 'over', label: 'Over', width: 'xs', align: 'end' },
              { key: 'distribution', label: 'P90/Max', width: 'sm', align: 'end' },
              { key: 'excess', label: 'Excess', width: 'xs', align: 'end' }
            ]}
            rows={rows.map((axis) => ({
              key: axis.key, cells: {
                axis: axis.statLabel, over: axis.over_limit,
                distribution: `${measured(axis.p90)}/${measured(axis.max)}`, excess: axis.excess
              }
            }))} />
        )}
      </Stack>
    </Collapsible>
  )
}

function Structural({ row, excess }: { row: Extract<EvidenceFamily, { family: 'structural' }>; excess: number }) {
  const { functions, files, over_limit_fraction } = row.context
  const pct = percent(over_limit_fraction)
  return (
    <>
      {pct !== null && <Grid columns={2} gap="xs">
        <Gauge label="Checked functions and files" caption="Checked" count={functions + files} value={100} />
        <Gauge label="Items over complexity or size limits" caption="Over limit"
          count={row.extensive.over_limit_entities} value={pct} risk />
      </Grid>}
      <StructuralAxes context={row.context} />
      <StructuralStats context={row.context} excess={excess} />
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
  const { exact_lines, parameterized_lines, clone_groups, duplicated_lines } = row.extensive
  const { eligible_lines, duplicated_fraction } = row.context
  const pct = percent(duplicated_fraction)
  const summary = duplicated_lines === 0
    ? 'No repeated code found'
    : `${plural(duplicated_lines, 'duplicated line')} in ${plural(clone_groups, 'group')}`
  return (
    <>
      {pct !== null && <Progress label="Repeated code share" labelHidden value={pct} />}
      <Row align="center" gap="sm">
        {pct !== null && <RateRing fraction={duplicated_fraction} tone={riskTone(pct)} />}
        <Stack gap="xs">
          <Text size="xs">{summary}</Text>
          {duplicated_lines > 0 && (
            <Text size="xs">{`${exact_lines} identical${dot}${parameterized_lines} similar`}</Text>
          )}
          <Text muted size="xs">{`${plural(eligible_lines, 'line')} checked`}</Text>
        </Stack>
      </Row>
    </>
  )
}

function Review({ row }: { row: Extract<EvidenceFamily, { family: 'review' }> }) {
  const counts = reviewCounts(row)
  const rate = row.context.sites_per_ksloc
  const rateText = rate === null ? '' : `${dot}${rate.toFixed(1)} per 1k lines`
  return (
    <>
      <Text size="xs">{counts.length > 0 ? counts.join(dot) : 'Nothing flagged for review'}</Text>
      <Text muted size="xs">{`${plural(row.context.sloc, 'source line')}${rateText}`}</Text>
    </>
  )
}

const names = { structural: 'Complexity & size', duplication: 'Repeated code', review: 'Code to review' }

function familyRate(row: EvidenceFamily): string {
  if (row.family === 'review') {
    const total = row.extensive.review_sites ?? 0
    return row.context.sites_per_ksloc === null ? 'N/A' : total === 0 ? 'None' : plural(total, 'item')
  }
  const structural = row.family === 'structural'
  const pct = percent(structural ? row.context.over_limit_fraction : row.context.duplicated_fraction)
  if (pct === null) return 'N/A'
  if (pct === 0) return structural ? 'All within limits' : 'Clean'
  return `${pct.toFixed(1)}%${structural ? ' over limit' : ''}`
}

function familyTone(row: EvidenceFamily) {
  if (row.family === 'review') {
    if (row.context.sites_per_ksloc === null) return 'neutral'
    return (row.extensive.review_sites ?? 0) === 0 ? 'success' : 'warning'
  }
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
      {row.family === 'structural' && <Structural row={row} excess={report.summary.structuralExcess} />}
      {row.family === 'duplication' && <Duplication row={row} />}
      {row.family === 'review' && <Review row={row} />}
      <Reasons reasons={row.reasons} />
    </Box>
  ))}</>
}

const analyzerStatus = {
  pass: ['OK', 'success'], ok: ['OK', 'success'], fail: ['Failed', 'danger'],
  skipped: ['Skipped', 'neutral'], timeout: ['Timeout', 'warning'],
  error: ['Error', 'warning'], unavailable: ['Unavailable', 'warning']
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
      <Text size="xs">{plural(entry.findingsCount, 'finding')}</Text>
      {entry.detail && <Text muted size="xs">{entry.detail}</Text>}
      {rules.size > 0 && <Row gap="xs" wrap>
        <Text muted size="xs">Rules triggered</Text>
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
