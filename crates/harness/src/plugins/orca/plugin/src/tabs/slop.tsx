import { atom, Badge, Box, Button, Card, Code, Collapsible, EmptyState, Heading, read, Row, set, Stack, Table, Text } from 'orca'
import type { EvidenceFamily, SlopEvidence, WorktreeRow } from '../protocol'
import { debt, formatEvidence, isCleanEvidence } from '../slop/evidence'

const scope = atom<'project' | 'changed'>('project')
const familyNames = {
  structural: 'Structural',
  duplication: 'Duplication',
  review: 'Review'
}

function familyExposure({ family, context }: EvidenceFamily): string {
  switch (family) {
    case 'structural': return `${context.functions} functions across ${context.files} files`
    case 'duplication': return `${context.eligible_lines} eligible lines`
    case 'review': return `${context.sloc} source lines`
  }
}

function Reasons({ reasons }: { reasons: string[] }) {
  return <>{[...new Set(reasons)].map((reason) => <Text key={reason} size="xs">{reason}</Text>)}</>
}

function EvidenceDetails({ report, choice }: { report: SlopEvidence; choice: string }) {
  const hotspots = report.topFiles.filter((file) => debt(file) > 0 || file.findings > 0)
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
      {hotspots.length > 0 && (
        <Stack gap="xs">
          <Heading level={3}>{hotspots[0].isTest ? 'Test hotspots' : 'Hotspots'}</Heading>
          <Table label="Hotspot files" maxHeight="md"
            columns={[
              { key: 'file', label: 'File' },
              { key: 'debt', label: 'Debt', width: 'xs', align: 'end' },
              { key: 'maxCc', label: 'Max CC', width: 'xs', align: 'end', hideBelow: 'sm' },
              { key: 'findings', label: 'Findings', width: 'xs', align: 'end' }
            ]}
            rows={hotspots.map((file) => ({
              key: file.path, cells: { file: file.path, debt: debt(file), maxCc: file.maxCc, findings: file.findings }
            }))}
          />
        </Stack>
      )}
      {report.findings.length > 0 && (
        <Collapsible key={choice} title={`Findings (${report.findingsCount})`} defaultOpen={false}>
          <Code block>{report.findings.join('\n')}</Code>
        </Collapsible>
      )}
    </>
  )
}

export default function Slop({ slop: { overall, changed } }: { slop: WorktreeRow['slop'] }) {
  const choice = read(scope)
  const report = choice === 'changed' ? changed ?? overall : overall ?? changed
  if (report === null) return <EmptyState icon="bar-chart-3" title="Sloppiness data unavailable" />

  const workingTreeClean = changed?.filesCount === 0 && isCleanEvidence(changed)
  const both = overall !== null && changed !== null
  return (
    <Stack gap="sm">
      {(both || workingTreeClean) && (
        <Row wrap align="center" gap="xs">
          {both && (
            <>
              <Button size="sm" variant={choice === 'project' ? 'solid' : 'outline'} onPress={() => set(scope, 'project')}>
                {`Project (${formatEvidence(overall)})`}
              </Button>
              <Button size="sm" variant={choice === 'changed' ? 'solid' : 'outline'} onPress={() => set(scope, 'changed')}>
                {`Changed (${formatEvidence(changed)})`}
              </Button>
            </>
          )}
          {workingTreeClean && <Badge>Working tree clean</Badge>}
        </Row>
      )}
      <Card>
        <Stack gap="xs">
          {overall === null && <Text muted size="xs">Changed files</Text>}
          <Text weight="semibold">{report.legacy ? `Legacy index: ${formatEvidence(report)}` : formatEvidence(report)}</Text>
          {!report.legacy && <Reasons reasons={report.reasons} />}
        </Stack>
      </Card>
      {!report.legacy && <EvidenceDetails report={report} choice={choice} />}
    </Stack>
  )
}
