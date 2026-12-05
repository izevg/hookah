import { atom, Badge, Box, Button, Card, Code, Collapsible, EmptyState, Heading, Progress, read, Row, set, Stack, Table, Text } from 'orca'
import type { WorktreeRow } from '../protocol'

const scope = atom<'project' | 'changed'>('project')
const DIMENSIONS: Record<string, string> = {
  complexity: 'Complexity & Erosion',
  complexityerosion: 'Complexity & Erosion',
  complexityanderosion: 'Complexity & Erosion',
  duplication: 'Duplication',
  aihygiene: 'AI Hygiene',
  safetyescapes: 'Safety Escapes'
}

export default function Slop({ slop: { overall, changed } }: { slop: WorktreeRow['slop'] }) {
  const choice = read(scope)
  const report = choice === 'changed' ? changed ?? overall : overall ?? changed
  if (report === null) {
    return <EmptyState icon="bar-chart-3" title="Sloppiness data unavailable"
      description="Upgrade hookah to 0.6+ to view sloppiness metrics." />
  }
  return (
    <Stack gap="sm">
      {((overall !== null && changed !== null) || changed?.filesCount === 0) && (
        <Row wrap align="center" gap="xs">
          {overall !== null && changed !== null && (
            <>
              <Button size="sm" variant={choice === 'project' ? 'solid' : 'outline'} onPress={() => set(scope, 'project')}>
                {`Project (${overall.index})`}
              </Button>
              <Button size="sm" variant={choice === 'changed' ? 'solid' : 'outline'} onPress={() => set(scope, 'changed')}>
                {`Changed (${changed.index})`}
              </Button>
            </>
          )}
          {changed?.filesCount === 0 && <Badge>Working tree clean (0/100)</Badge>}
        </Row>
      )}
      <Card>
        <Stack gap="xs">
          <Row align="center" gap="xs" wrap>
            <Text weight="semibold">{`Index: ${report.index}/100 (lower is better)`}</Text>
            {report.partial && <Badge tone="warning">partial</Badge>}
          </Row>
          <Progress label="Sloppiness index" labelHidden value={report.index} />
        </Stack>
      </Card>
      {report.dimensions.map(({ dimension, points, normalized, summary, degraded }) => {
        const label = DIMENSIONS[dimension.toLowerCase().replace(/[^a-z]/g, '')] ?? dimension
        return (
          <Box key={dimension} border background="card" radius="md" padding="sm" gap="xs">
            <Row justify="between" gap="xs" align="center" wrap>
              <Text weight="semibold" size="sm">{label}</Text>
              <Text size="xs">{`${points} pts \u00b7 ${normalized}%`}</Text>
              {degraded && <Badge tone="warning">degraded</Badge>}
            </Row>
            <Progress label={label} labelHidden value={normalized} />
            {summary !== '' && <Text muted size="xs">{summary}</Text>}
          </Box>
        )
      })}
      {report.topFiles.length > 0 && (
        <Stack gap="xs">
          <Heading level={3}>Hotspots</Heading>
          <Table label="Hotspot files" maxHeight="md"
            columns={[
              { key: 'file', label: 'File' },
              { key: 'score', label: 'Score', width: 'xs', align: 'end' },
              { key: 'maxCc', label: 'Max CC', width: 'xs', align: 'end', hideBelow: 'sm' },
              { key: 'issues', label: 'Issues', width: 'xs', align: 'end' }
            ]}
            rows={report.topFiles.map(({ path, score, maxCc, findings }) => ({
              key: path, cells: { file: path, score, maxCc, issues: findings }
            }))}
          />
        </Stack>
      )}
      {report.findings.length > 0 && (
        <Collapsible key={choice} title={`Findings (${report.findings.length})`} defaultOpen={false}>
          <Code block>{report.findings.join('\n')}</Code>
        </Collapsible>
      )}
    </Stack>
  )
}
