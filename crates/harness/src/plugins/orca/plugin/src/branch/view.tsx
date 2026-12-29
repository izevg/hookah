import {
  Badge, Button, Callout, Card, Checkbox, Code, Collapsible, Heading, Input, Link, read, Row, set, Spinner, Stack, Table, Text
} from 'orca'
import type { BranchReport, EvidenceSummary, SlopEvidence } from '../protocol'
import { onChangedLine, parseFinding, safeLocation } from './report'
import { changedOnly, compareBranch, comparison, openFinding, updateDraft, visibleFindings } from './state'

const metrics = [
  ['Structural excess', 'structuralExcess'],
  ['Over-limit entities', 'overLimitEntities'],
  ['Duplicated lines', 'duplicatedLines'],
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
  const target = report.target === 'head' ? 'HEAD' : 'Working tree'
  const { before, after, shared, added, modified, renamed, deleted } = report.touchedFiles
  return (
    <Card>
      <Stack gap="sm">
        <Heading level={3}>Before and after evidence</Heading>
        <Text size="sm">{`Resolved base ${report.resolvedBase} (${report.mergeBase.slice(0, 12)})`}</Text>
        <Text muted size="xs">{`${before} before / ${after} after / ${shared} matched files`}</Text>
        <Text muted size="xs">{`${added} added, ${modified} modified, ${renamed} renamed, ${deleted} deleted`}</Text>
        <Table label="Branch evidence comparison"
          columns={[
            { key: 'metric', label: 'Evidence' },
            { key: 'before', label: 'Merge base', align: 'end' },
            { key: 'after', label: target, align: 'end' },
            { key: 'delta', label: 'Delta', align: 'end' }
          ]}
          rows={metrics.map(([label, metric]) => {
            const prior = report.before.summary[metric]
            const next = report.after.summary[metric]
            const delta = next - prior
            return { key: metric, cells: { metric: label, before: prior, after: next, delta: delta > 0 ? `+${delta}` : String(delta) } }
          })} />
        <Coverage name="Merge base" report={report.before} touched={before} />
        <Coverage name={target} report={report.after} touched={after} />
      </Stack>
    </Card>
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
      {shown.length === 0 && <Text muted size="sm">{filter ? 'No findings on changed lines.' : 'No findings.'}</Text>}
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

export default function BranchView({ workspaceId }: { workspaceId: string }) {
  const state = read(comparison)
  if (state?.workspaceId !== workspaceId) return <Spinner label="Reading branch base" />
  const { response, busy, draft, includeUncommitted, openError } = state
  const detected = response?.detectedBase ?? null
  const apply = () => compareBranch(workspaceId, { baseOverride: draft })
  return (
    <Stack gap="sm">
      {detected !== null && <Text muted size="sm">{`Orca base ${detected}`}</Text>}
      <Input label="Base ref override" value={draft} placeholder={detected ?? 'origin/main'}
        disabled={busy} onChange={(value) => updateDraft(workspaceId, value)} onSubmit={apply} />
      <Row gap="xs">
        <Button size="sm" disabled={busy || draft.trim() === ''} onPress={apply}>Apply</Button>
        <Button size="sm" variant="ghost" disabled={busy || response?.baseOverride == null}
          onPress={() => compareBranch(workspaceId, { baseOverride: null })}>Reset</Button>
      </Row>
      <Checkbox label="Include uncommitted changes" checked={includeUncommitted} disabled={busy}
        onChange={(checked) => compareBranch(workspaceId, { includeUncommitted: checked })} />
      {busy && <Spinner label="Comparing branch" />}
      {!busy && response?.error && <Callout tone="warning" title="Branch comparison unavailable">{response.error}</Callout>}
      {!busy && response !== null && response.error === null && response.report === null && (
        <Callout tone="neutral" title="Choose a branch base">
          Enter a Git base ref such as main, origin/main, or release/0.9.0.
        </Callout>
      )}
      {!busy && response?.report && (
        <>
          <EvidenceComparison report={response.report} />
          <BranchFindings report={response.report} workspaceId={workspaceId} canOpen={response.canOpen} />
          {openError && <Callout tone="warning" title="Could not open finding">{openError}</Callout>}
        </>
      )}
    </Stack>
  )
}
