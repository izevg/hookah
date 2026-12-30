import { Box, Stack, Text } from 'orca'

type RingTone = 'neutral' | 'accent' | 'success' | 'warning' | 'danger'
type Band = 'none' | 'muted' | RingTone
type Span = { band: Band; cells: number }

const size = 9
const pixel = 5
const center = (size - 1) / 2
const turn = Math.PI * 2
const points = Array.from({ length: size }, (_, index) => index - center)

function bandAt(x: number, y: number, fraction: number, tone: RingTone): Band {
  const radius = Math.hypot(x, y)
  if (radius < 2.75 || radius > 4.5) return 'none'
  const angle = (Math.atan2(x, -y) + turn) % turn
  return angle < fraction * turn ? tone : 'muted'
}

function rowSpans(y: number, fraction: number, tone: RingTone): Span[] {
  const spans: Span[] = []
  for (const x of points) {
    const band = bandAt(x, y, fraction, tone)
    const previous = spans.at(-1)
    if (previous?.band === band) previous.cells++
    else spans.push({ band, cells: 1 })
  }
  return spans
}

function pixelBorder(band: Band): RingTone | boolean {
  if (band === 'none') return false
  return band === 'muted' ? true : band
}

export function RateRing({ fraction, tone = 'accent' }: { fraction: number | null; tone?: RingTone }) {
  if (fraction === null) return <Text size="xs" muted>N/A</Text>
  return (
    <Stack gap="xs" align="center">
      <Box width={size * pixel} height={size * pixel} gap="none">
        {points.map((y) => (
          <Box key={y} direction="row" height={pixel} gap="none">
            {rowSpans(y, fraction, tone).map(({ band, cells }, index) => (
              <Box key={index} width={cells * pixel} height={pixel} background={band} border={pixelBorder(band)} />
            ))}
          </Box>
        ))}
      </Box>
      <Text size="xs" weight="semibold" tone={tone}>{`${(fraction * 100).toFixed(1)}%`}</Text>
    </Stack>
  )
}
