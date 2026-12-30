import { atom, Box, Button, Callout, Input, List, ListItem, plugin, read, Row, set, Spinner, Text } from 'orca'
import { compareBranch, comparison, updateDraft, type Comparison, type ComparisonTarget } from '../state'

type RefPicker = {
  key: string
  workspaceId: string
  hostId: string | null
  session: number
  open: boolean
  loading: boolean
  query: string
  refs: string[]
  error: string | null
}

const picker = atom<RefPicker | null>(null)
const maxRefs = 8
let latestRequest = 0

function matchesComparison(entry: RefPicker | null, state: Comparison | null): entry is RefPicker {
  return entry !== null && state !== null
    && entry.key === state.key && entry.session === state.session
}

function compactError(error: unknown): string {
  const message = error instanceof Error ? error.message : String(error)
  return message.replace(/\s+/g, ' ').trim().slice(0, 160) || 'Could not list Git branches.'
}

async function loadRefs(target: ComparisonTarget, session: number, query = '') {
  const request = ++latestRequest
  const previous = read(picker)
  const existing = previous?.key === target.key && previous.session === session ? previous.refs : []
  set(picker, {
    key: target.key, workspaceId: target.workspaceId, hostId: target.hostId, session,
    open: true, loading: true, query, refs: existing, error: null
  })
  const result = await plugin.request('hookah.slop.refs', { workspaceId: target.workspaceId, hostId: target.hostId })
    .catch((error: unknown) => ({ refs: [], error: compactError(error) }))
  const current = read(picker)
  if (request === latestRequest && current?.key === target.key && current.session === session) {
    set(picker, {
      ...current,
      refs: result.refs,
      error: result.error === null ? null : compactError(result.error),
      loading: false
    })
  }
}

export function resetRefs(): void {
  latestRequest++
  set(picker, null)
}

export function invalidateRefs(key: string | null): void {
  const current = read(picker)
  if (current === null) return
  if (!matchesComparison(current, read(comparison))) {
    set(picker, null)
    return
  }
  if (key !== null && current.key !== key) return
  if (current.open) {
    void loadRefs({ key: current.key, workspaceId: current.workspaceId, hostId: current.hostId }, current.session, current.query)
  } else set(picker, null)
}

function togglePicker(target: ComparisonTarget, session: number, current: RefPicker | null) {
  if (current === null || !current.open) return loadRefs(target, session, '')
  set(picker, { ...current, open: false, query: '' })
}

function RefOptions({ current }: { current: RefPicker }) {
  if (current.loading) return <Spinner label="Loading Git branches" />
  if (current.error !== null) return <>
    <Callout tone="warning" title="Could not list branches">{`${current.error} Retry or enter a Git ref directly.`}</Callout>
    <Button size="sm" variant="outline"
      onPress={() => loadRefs({ key: current.key, workspaceId: current.workspaceId, hostId: current.hostId }, current.session, current.query)}>
      Retry branches
    </Button>
  </>
  const query = current.query.toLowerCase()
  const matches = current.refs.filter((ref) => ref.toLowerCase().includes(query))
  if (matches.length === 0) return <Text muted size="xs">No matching branches. Enter another name or a Git ref.</Text>
  return <>
    <Box scroll="y" maxHeight={160}>
      <List label="Matching Git branches">
        {matches.slice(0, maxRefs).map((ref) => (
          <ListItem key={ref} title={ref} onPress={() => {
            updateDraft(current.key, ref)
            set(picker, { ...current, open: false })
          }} />
        ))}
      </List>
    </Box>
    {matches.length > maxRefs && <Text muted size="xs">{`Showing ${maxRefs} of ${matches.length} matches. Type to narrow.`}</Text>}
  </>
}

function PickerActions({ state, current, apply, reset }: {
  state: Comparison
  current: RefPicker | null
  apply: () => void | Promise<void>
  reset: () => void | Promise<void>
}) {
  const target = { key: state.key, workspaceId: state.workspaceId, hostId: state.hostId }
  return (
    <Row gap="xs" wrap>
      <Button size="sm" disabled={state.busy || state.draft.trim() === ''} onPress={apply}>Apply</Button>
      <Button size="sm" variant="outline" disabled={state.busy} onPress={() => togglePicker(target, state.session, current)}>
        {current?.open ? 'Hide branches' : 'Browse branches'}
      </Button>
      {state.response?.baseOverride != null && <Button size="sm" variant="ghost" disabled={state.busy}
        onPress={reset}>Reset</Button>}
    </Row>
  )
}

export function BaseControls({ state }: { state: Comparison }) {
  const { key, workspaceId, hostId, response, busy, draft } = state
  const target = { key, workspaceId, hostId }
  const detected = response?.detectedBase ?? null
  const entry = read(picker)
  const current = matchesComparison(entry, state) ? entry : null
  const apply = (value = draft) => {
    if (value.trim() === '') return
    if (current !== null) set(picker, { ...current, open: false, query: '' })
    return compareBranch(target, { baseOverride: value })
  }
  const reset = () => {
    if (current !== null) set(picker, { ...current, open: false, query: '' })
    return compareBranch(target, { baseOverride: null })
  }
  const update = (value: string) => {
    updateDraft(key, value)
    if (current?.open) set(picker, { ...current, query: value })
  }
  return (
    <>
      <Input label="Base ref override" value={draft} placeholder={detected ?? 'origin/main'}
        disabled={busy} onChange={update} onSubmit={apply} />
      <PickerActions state={state} current={current} apply={() => apply()} reset={reset} />
      {current?.open && <RefOptions current={current} />}
    </>
  )
}
