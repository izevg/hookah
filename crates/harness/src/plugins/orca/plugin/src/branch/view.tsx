import {
  Badge, Box, Button, Callout, Checkbox, Code, Collapsible, Heading, Link, read, Row, set, Spinner, Stack, Table, Text
} from 'orca'
import type { BranchReport, EvidenceSummary, SlopEvidence } from '../protocol'
import { EvidenceFamilies } from '../slop/cards'
import { dot } from '../slop/metrics'
import { onChangedLine, parseFinding, safeLocation } from './report'
import { changedOnly, compareBranch, comparison, openFinding, visibleFindings, type Comparison } from './state'
import { BaseControls } from './controls/picker'
import { BranchSummary } from './evidence/summary'
import { BranchRates } from './evidence/rates'

const metrics = [
  ['Excess', 'structuralExcess'],
  ['Over limit', 'overLimitEntities'],
  ['Dup lines', 'duplicatedLines'],
  ['Review sites', 'reviewSites'],
  ['Findings', 'totalFindings']
] as const satisfies ReadonlyArray<readonly [string, keyof EvidenceSummary]>

function Coverage({ name, report, touched }: { name: string; report: SlopEvidence; touched: number }) {
  const { measuredProductionFiles, measuredTestFiles } = report.summary
  const coverage = report.partial ? 'Partial report' : touched === 0 ? 'No touched files' : 'Report complete'
  return (
    <Stack gap="xs">
      <Row wrap gap="xs" align="center">
        <Text size="sm" weight="semibold">{name}</Text>
        <Badge tone={report.partial ? 'warning' : 'neutral'}>
          {coverage}
        </Badge>
      </Row>
      <Text muted size="xs">
        {`${report.filesCount} analyzed of ${touched} touched (${measuredProductionFiles} production and ${measuredTestFiles} test measured)`}
      </Text>
      <Collapsible title={`${name} coverage`} defaultOpen={report.partial}>
        {report.families.map((family) => (
          <Text key={family.family} size="xs">{family.family}: {family.status}</Text>
        ))}
        {report.reasons.map((reason) => <Text key={reason} size="xs">{reason}</Text>)}
      </Collapsible>
    </Stack>
  )
}

function EvidenceComparison({ report }: { report: BranchReport }) {
  const target = report.target === 'head' ? 'HEAD' : 'Tree'
  const { before, after, shared, added, modified, renamed, deleted } = report.touchedFiles
  return (
    <Box border background="card" radius="md" padding="sm">
      <Stack gap="sm">
        <Heading level={3}>Before and after evidence</Heading>
        <Text size="sm">{`Resolved base ${report.resolvedBase} (${report.mergeBase.slice(0, 12)})`}</Text>
        <Text muted size="xs">{`${before} before${dot}${after} after${dot}${shared} shared`}</Text>
        <Text muted size="xs">{`${added} added${dot}${modified} modified${dot}${renamed} renamed${dot}${deleted} deleted`}</Text>
        <BranchSummary report={report} />
        <BranchRates report={report} target={target} />
        <Collapsible title="Metric comparison">
          <Table label="Branch evidence comparison"
          columns={[
            { key: 'metric', label: 'Metric' },
            { key: 'before', label: 'Base', width: 'xs', align: 'end' },
            { key: 'after', label: target, width: 'xs', align: 'end' },
            { key: 'delta', label: 'Delta', width: 'xs', align: 'end' }
          ]}
          rows={metrics.map(([label, metric]) => {
            const prior = report.before.summary[metric]
            const next = report.after.summary[metric]
            const delta = next - prior
            return { key: metric, cells: { metric: label, before: prior, after: next, delta: delta > 0 ? `+${delta}` : String(delta) } }
            })} />
        </Collapsible>
        <Collapsible title="Measurement coverage" defaultOpen={report.before.partial || report.after.partial}>
          <Coverage name="Merge base" report={report.before} touched={before} />
          <Coverage name={target === 'HEAD' ? target : 'Working tree'} report={report.after} touched={after} />
        </Collapsible>
      </Stack>
    </Box>
  )
}

function BranchFindings({ report, workspaceId, canOpen }: { report: BranchReport; workspaceId: string; canOpen: boolean }) {
  const filter = read(changedOnly)
  const max = read(visibleFindings)
  const paths = new Set(report.after.selection.selectedPaths)
  const findings = report.after.findings
    .filter((text) => !/^\+\d+ more$/.test(text))
    .map((text) => ({ text, parsed: parseFinding(text, paths) }))
  const changed = findings.filter(({ parsed }) => parsed !== null && onChangedLine(parsed.location, report.changedLines))
  const shown = filter ? changed : findings
  const more = shown.length > max
  const changeFilter = (value: boolean) => {
    set(changedOnly, value)
    set(visibleFindings, 25)
  }
  return (
    <Stack gap="xs">
      <Heading level={3}>Findings</Heading>
      <Row gap="xs" wrap>
        <Button size="sm" variant={filter ? 'solid' : 'outline'} onPress={() => changeFilter(true)}>
          {`On changed lines (${changed.length})`}
        </Button>
        <Button size="sm" variant={filter ? 'outline' : 'solid'} onPress={() => changeFilter(false)}>
          {`All findings (${report.after.totalFindings})`}
        </Button>
      </Row>
      {report.after.findingsTruncated && <Text size="xs" tone="warning">The report capped the findings shown.</Text>}
      {shown.length === 0 && <Text muted size="sm">{filter
        ? 'No findings on changed lines. Choose All findings to inspect the touched files.'
        : 'No findings in the touched files. Choose Project or Changed for another scope.'}</Text>}
      {shown.slice(0, max).map(({ text, parsed }, index) => {
        if (parsed === null) return <Code key={index}>{text}</Code>
        const { location, message } = parsed
        const position = `${location.path}:${location.line}${location.column === null ? '' : `:${location.column}`}`
        return (
          <Stack key={index} gap="xs">
            {canOpen && safeLocation(location)
              ? <Link onPress={() => openFinding(workspaceId, location)}>{position}</Link>
              : <Code>{position}</Code>}
            <Text size="xs">{message}</Text>
          </Stack>
        )
      })}
      {more && <Button variant="outline" size="sm" onPress={() => set(visibleFindings, max + 25)}>Show more</Button>}
    </Stack>
  )
}

function ComparisonResult({ state }: { state: Comparison }) {
  const { response, busy, workspaceId, openError } = state
  if (busy) return <Spinner label="Comparing branch" />
  if (response === null) return null
  if (response.error !== null) {
    return <>
      <Callout tone="warning" title="Branch comparison unavailable">{response.error}</Callout>
      <Button size="sm" variant="outline" onPress={() => compareBranch(workspaceId, { refresh: true })}>Retry</Button>
    </>
  }
  if (response.report === null) {
    return (
      <Callout tone="neutral" title="Choose a branch base">
        Enter a Git base ref such as main, origin/main, or release/0.9.0.
      </Callout>
    )
  }
  return (
    <>
      <EvidenceComparison report={response.report} />
      <BranchFindings report={response.report} workspaceId={workspaceId} canOpen={response.canOpen} />
      {openError && <Callout tone="warning" title="Could not open finding">{openError}</Callout>}
      <Heading level={3}>After evidence</Heading>
      <EvidenceFamilies report={response.report.after} />
    </>
  )
}

export default function BranchView({ workspaceId }: { workspaceId: string }) {
  const state = read(comparison)
  if (state?.workspaceId !== workspaceId) return <Spinner label="Reading branch base" />
  return (
    <Stack gap="sm">
      <BaseControls state={state} />
      <Checkbox label="Include uncommitted changes" checked={state.includeUncommitted} disabled={state.busy}
        onChange={(checked) => compareBranch(workspaceId, { includeUncommitted: checked })} />
      <ComparisonResult state={state} />
    </Stack>
  )
}
