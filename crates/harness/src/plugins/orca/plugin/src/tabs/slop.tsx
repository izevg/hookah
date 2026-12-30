import { Badge, Box, Button, Card, Code, Collapsible, EmptyState, Heading, read, Row, set, Stack, Table, Text } from 'orca'
import type { CloneBucket, SlopEvidence, SlopSummary, WorktreeRow } from '../protocol'
import { EvidenceFamilies, EvidenceSummary, ExternalAnalyzers } from '../slop/cards'
import { formatEvidence, isEmptyScope, isHotspot } from '../slop/evidence'
import { compactPath, measured } from '../slop/metrics'
import { compareBranch, comparisonTarget, scope, type ComparisonTarget } from '../branch/state'
import BranchView from '../branch/view'

function BucketNotices({ buckets }: { buckets: CloneBucket[] }) {
  const flagged = buckets.filter((bucket) => bucket.cloneSearchTruncated || bucket.status !== 'complete')
  if (flagged.length === 0) return null
  return (
    <Box border="warning" background="card" radius="md" padding="sm" gap="xs">
      <Text weight="semibold" size="sm">Clone buckets</Text>
      {flagged.map((bucket) => {
        const detail = bucket.truncationReason ? ` - ${bucket.truncationReason}` : ''
        return (
          <Text key={`${bucket.role}:${bucket.language}`} size="xs">
            {`${bucket.role} (${bucket.language}): ${bucket.status}${detail}`}
          </Text>
        )
      })}
    </Box>
  )
}

function HotspotsTable({ report }: { report: SlopEvidence }) {
  const hotspots = report.topFiles.filter(isHotspot)
  if (hotspots.length === 0) return null
  return (
    <Stack gap="xs">
      <Heading level={3}>{hotspots[0].isTest ? 'Test hotspots' : 'Hotspots'}</Heading>
      <Table label="Hotspot files" maxHeight="md"
        columns={[
          { key: 'file', label: 'File' },
          { key: 'findings', label: 'Issues', width: 'xs', align: 'end' },
          { key: 'maxCc', label: 'Max branches', width: 'sm', align: 'end' },
          { key: 'dup', label: 'Repeated', width: 'xs', align: 'end', hideBelow: 'sm' },
          { key: 'excess', label: 'Excess', width: 'xs', align: 'end', hideBelow: 'sm' }
        ]}
        rows={hotspots.map((file) => ({
          key: file.path,
          cells: {
            file: compactPath(file.path),
            findings: file.findings,
            maxCc: measured(file.maxCc),
            dup: file.duplicatedLines,
            excess: file.structuralExcess
          }
        }))}
      />
    </Stack>
  )
}

function EvidenceDetails({ report, choice }: { report: SlopEvidence; choice: string }) {
  return (
    <>
      <EvidenceSummary report={report} />
      <EvidenceFamilies report={report} />
      <ExternalAnalyzers entries={report.external} />
      <BucketNotices buckets={report.buckets} />
      <HotspotsTable report={report} />
      {report.findings.length > 0 && (
        <Collapsible key={choice} title={`Findings (${report.totalFindings})`} defaultOpen={false}>
          <Code block>{report.findings.join('\n')}</Code>
        </Collapsible>
      )}
    </>
  )
}

function ScopeControls({ choice, workingTreeClean, target }: {
  choice: 'project' | 'branch' | 'changed'
  workingTreeClean: boolean
  target: ComparisonTarget
}) {
  return (
    <Stack gap="xs" align="start">
      <Row align="center" gap="xs">
        <Button size="sm" variant={choice === 'project' ? 'solid' : 'outline'} onPress={() => set(scope, 'project')}>
          Project
        </Button>
        <Button size="sm" variant={choice === 'branch' ? 'solid' : 'outline'}
          onPress={() => { set(scope, 'branch'); return compareBranch(target) }}>
          Branch
        </Button>
        <Button size="sm" variant={choice === 'changed' ? 'solid' : 'outline'} onPress={() => set(scope, 'changed')}>
          Changed
        </Button>
      </Row>
      {workingTreeClean && <Badge>Working tree clean</Badge>}
    </Stack>
  )
}

function ScopeReport({ report, choice }: { report: SlopSummary | null; choice: string }) {
  if (report === null) return <EmptyState icon="bar-chart-3" title="Sloppiness data unavailable"
    description="Refresh the workspace to retry the analysis." />
  if (report.legacy) return <Card><Text>{`Legacy index: ${formatEvidence(report)}`}</Text></Card>
  if (isEmptyScope(report) && report.external.length === 0) return <EmptyState icon="file" title={report.selection.mode === 'changed' ? 'No changed files' : 'No analyzed files'}
    description="Choose another scope to inspect its evidence." />
  return <EvidenceDetails report={report} choice={choice} />
}

export default function Slop({ worktree }: { worktree: WorktreeRow }) {
  const { slop: { overall, changed } } = worktree
  const target = comparisonTarget(worktree)
  const choice = read(scope)
  const selected = { project: overall, changed, branch: null }[choice]
  const report = selected ?? overall ?? changed
  const fallback = choice === 'project' ? 'Project report unavailable. Showing changed files.' : 'Changed report unavailable. Showing the project.'
  return (
    <Stack gap="sm">
      <ScopeControls choice={choice}
        target={target} workingTreeClean={changed !== null && isEmptyScope(changed)} />
      {choice === 'branch' ? <BranchView target={target} /> : <>
        {selected === null && report !== null && <Text muted size="xs">{fallback}</Text>}
        <ScopeReport report={report} choice={choice} />
      </>}
    </Stack>
  )
}
