import { Badge, Box, Button, Card, Code, Collapsible, EmptyState, Heading, read, Row, set, Stack, Table, Text } from 'orca'
import type { CloneBucket, EvidenceFamily, SlopEvidence, SlopSummary, WorktreeRow } from '../protocol'
import { formatEvidence, formatMetrics, isEmptyScope, isHotspot } from '../slop/evidence'
import { compareBranch, scope } from '../branch/state'
import BranchView from '../branch/view'

const familyNames = { structural: 'Structural', duplication: 'Duplication', review: 'Review' }

function familyExposure(entry: EvidenceFamily): string {
  switch (entry.family) {
    case 'structural': return `${entry.context.functions} functions across ${entry.context.files} files`
    case 'duplication': return `${entry.context.eligible_lines} eligible lines`
    case 'review': return `${entry.context.sloc} source lines`
  }
}

function Reasons({ reasons }: { reasons: string[] }) {
  return <>{[...new Set(reasons)].map((reason) => <Text key={reason} size="xs">{reason}</Text>)}</>
}

function selectionSummary(report: SlopEvidence): string {
  const { mode, peerUniverse, totalFiles, displayedFiles } = report.selection
  const shown = displayedFiles < totalFiles ? ` (${displayedFiles} shown)` : ''
  return `Scope: ${mode}, peers: ${peerUniverse}, ${totalFiles} ${totalFiles === 1 ? 'file' : 'files'}${shown}`
}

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
          { key: 'evidence', label: 'Evidence', width: 'sm' },
          { key: 'maxCc', label: 'Max CC', width: 'xs', align: 'end', hideBelow: 'sm' },
          { key: 'findings', label: 'Findings', width: 'xs', align: 'end' }
        ]}
        rows={hotspots.map((file) => ({
          key: file.path,
          cells: {
            file: file.path,
            evidence: formatMetrics(file) || 'none',
            maxCc: file.maxCc === null ? 'N/A' : file.maxCc,
            findings: file.findings
          }
        }))}
      />
    </Stack>
  )
}

function EvidenceDetails({ report, choice }: { report: SlopEvidence; choice: string }) {
  return (
    <>
      {report.families.map((family) => (
        <Box key={family.family} border background="card" radius="md" padding="sm" gap="xs">
          <Row align="center" gap="xs" wrap>
            <Text weight="semibold" size="sm">{familyNames[family.family]}</Text>
            {family.status !== 'complete' && (
              <Badge tone={family.status === 'incomplete' || family.status === 'unavailable' ? 'warning' : 'neutral'}>
                {family.status}
              </Badge>
            )}
          </Row>
          <Text size="xs">{family.summary}</Text>
          <Text muted size="xs">{familyExposure(family)}</Text>
          <Reasons reasons={family.reasons} />
        </Box>
      ))}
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

function changedButtonText(changed: SlopSummary): string {
  return isEmptyScope(changed) ? 'no changes' : formatEvidence(changed)
}

function ScopeControls({ overall, changed, choice, workingTreeClean, workspaceId }: {
  overall: SlopSummary | null
  changed: SlopSummary | null
  choice: 'project' | 'branch' | 'changed'
  workingTreeClean: boolean
  workspaceId: string
}) {
  return (
    <Row wrap align="center" gap="xs">
      <Button size="sm" variant={choice === 'project' ? 'solid' : 'outline'} onPress={() => set(scope, 'project')}>
        {overall === null ? 'Project' : `Project (${formatEvidence(overall)})`}
      </Button>
      <Button size="sm" variant={choice === 'branch' ? 'solid' : 'outline'}
        onPress={() => { set(scope, 'branch'); return compareBranch(workspaceId) }}>
        Branch
      </Button>
      <Button size="sm" variant={choice === 'changed' ? 'solid' : 'outline'} onPress={() => set(scope, 'changed')}>
        {changed === null ? 'Changed' : `Changed (${changedButtonText(changed)})`}
      </Button>
      {workingTreeClean && <Badge>Working tree clean</Badge>}
    </Row>
  )
}

function ReportHeader({ report, changedOnly }: { report: SlopSummary; changedOnly: boolean }) {
  const headline = report.legacy
    ? `Legacy index: ${formatEvidence(report)}`
    : changedOnly && isEmptyScope(report) ? 'No changed files' : formatEvidence(report)
  return (
    <Card>
      <Stack gap="xs">
        {changedOnly && <Text muted size="xs">Changed files</Text>}
        <Text weight="semibold">{headline}</Text>
        {!report.legacy && <Text muted size="xs">{selectionSummary(report)}</Text>}
        {!report.legacy && <Reasons reasons={report.reasons} />}
      </Stack>
    </Card>
  )
}

export default function Slop({ worktree }: { worktree: WorktreeRow }) {
  const { slop: { overall, changed }, workspaceId } = worktree
  const choice = read(scope)
  const report = choice === 'changed' ? changed ?? overall : overall ?? changed
  const changedOnly = overall === null || (choice === 'changed' && changed !== null)
  return (
    <Stack gap="sm">
      <ScopeControls overall={overall} changed={changed} choice={choice}
        workspaceId={workspaceId} workingTreeClean={changed !== null && isEmptyScope(changed)} />
      {choice === 'branch' ? <BranchView workspaceId={workspaceId} /> : report === null
        ? <EmptyState icon="bar-chart-3" title="Sloppiness data unavailable" />
        : <>
          <ReportHeader report={report} changedOnly={changedOnly} />
          {!report.legacy && <EvidenceDetails report={report} choice={choice} />}
        </>}
    </Stack>
  )
}
