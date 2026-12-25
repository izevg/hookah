import {
  atom, Badge, Button, Callout, Code, Heading, Input, List, ListItem, plugin, read, Row, Select, set, Spinner, Stack, Text,
  type Atom
} from 'orca'
import type { AgentHookRow, PluginSettings, WorktreeRow } from '../protocol'
import { parseRemoteHostMapping } from '../remote/ssh'
import { parseWslMapping } from '../wsl/bridge'

type Feedback = { ok: boolean; message: string }

const settings = atom<PluginSettings | null>(null)
const settingsError = atom<string | null>(null)
const saving = atom(false)
const saveFeedback = atom<Feedback | null>(null)
const pathDraft = atom<string | null>(null)
const timeoutDraft = atom<string | null>(null)
const timeoutError = atom<string | null>(null)
const wslDraft = atom<string | null>(null)
const wslError = atom<string | null>(null)
const remoteHostsDraft = atom<string | null>(null)
const remoteHostsError = atom<string | null>(null)
const settingUp = atom<string | null>(null)
const setupFeedback = atom<(Feedback & { workspaceId: string }) | null>(null)
let latestRead = 0

const options = [
  { value: 'suggest', label: 'Suggest' },
  { value: 'auto', label: 'Set up automatically' },
  { value: 'off', label: 'Off' }
]

function message(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}

function clearSavedDrafts(patch: Partial<PluginSettings>): void {
  if (patch.hookahPath !== undefined) set(pathDraft, null)
  if (patch.checkTimeoutSeconds !== undefined) set(timeoutDraft, null)
  if (patch.wslDistro !== undefined) set(wslDraft, null)
  if (patch.remoteHosts !== undefined) set(remoteHostsDraft, null)
}

export async function refreshSettings(): Promise<void> {
  const request = ++latestRead
  try {
    const values = await plugin.request('hookah.settings.get')
    if (request === latestRead) {
      set(settings, values)
      set(settingsError, null)
    }
  } catch (e) {
    if (request === latestRead) set(settingsError, message(e))
  }
}

async function save(patch: Partial<PluginSettings>): Promise<void> {
  if (read(saving)) return
  set(saving, true)
  set(saveFeedback, null)
  try {
    const answer = await plugin.request('hookah.settings.set', patch)
    latestRead++
    set(settings, answer.settings)
    set(settingsError, null)
    if (answer.error === null) clearSavedDrafts(patch)
    set(saveFeedback, { ok: answer.error === null, message: answer.error ?? 'Settings saved.' })
  } catch (e) {
    set(saveFeedback, { ok: false, message: message(e) })
  } finally {
    set(saving, false)
  }
}

function saveTimeout(raw: string): void {
  const seconds = Number(raw)
  if (!/^\d+$/.test(raw.trim()) || !Number.isInteger(seconds) || seconds < 10 || seconds > 1800) {
    set(timeoutError, 'Enter a whole number from 10 to 1800.')
    return
  }
  set(timeoutError, null)
  void save({ checkTimeoutSeconds: seconds })
}

function saveWslDistro(raw: string): void {
  const parsed = parseWslMapping(raw)
  if (parsed.error !== null) {
    set(wslError, parsed.error)
    return
  }
  set(wslError, null)
  void save({ wslDistro: raw.trim() })
}

function saveRemoteHosts(raw: string): void {
  const parsed = parseRemoteHostMapping(raw)
  if (parsed.error !== null) {
    set(remoteHostsError, parsed.error)
    return
  }
  set(remoteHostsError, null)
  void save({ remoteHosts: raw.trim() })
}

async function setupHooks(workspaceId: string, refresh: () => Promise<void>): Promise<void> {
  set(settingUp, workspaceId)
  set(setupFeedback, null)
  try {
    const answer = await plugin.request('hookah.setup', { workspaceId })
    set(setupFeedback, { workspaceId, ...answer })
  } catch (e) {
    set(setupFeedback, { workspaceId, ok: false, message: message(e) })
  } finally {
    set(settingUp, null)
    void refresh()
  }
}

function scopeLabel(scope: AgentHookRow['scope']): string {
  if (scope === null) return 'Configured'
  return scope === 'project' ? 'Project hooks missing' : 'User hooks required'
}

function AgentList({ agents, unavailable, hasWorktree }: {
  agents: AgentHookRow[]
  unavailable: boolean
  hasWorktree: boolean
}) {
  if (agents.length === 0) {
    return (
      <Text muted size="xs">
        {unavailable || !hasWorktree ? 'Agent hook status unavailable.' : 'No installed agents detected.'}
      </Text>
    )
  }
  return (
    <List label="Installed agents">
      {agents.map(({ harness, scope }) => (
        <ListItem key={harness} title={harness}>
          <Badge tone={scope === null ? 'success' : 'warning'}>{scopeLabel(scope)}</Badge>
        </ListItem>
      ))}
    </List>
  )
}

function SetupAction({ worktree, unavailable, needsProjectHooks, pending, refresh }: {
  worktree: WorktreeRow | null
  unavailable: boolean
  needsProjectHooks: boolean
  pending: string | null
  refresh: () => Promise<void>
}) {
  if (worktree === null || !needsProjectHooks) return null
  return (
    <Row gap="xs">
      <Button size="sm" variant="solid" disabled={unavailable || pending !== null}
        onPress={() => setupHooks(worktree.workspaceId, refresh)}>
        {pending === worktree.workspaceId ? 'Setting up\u2026' : 'Setup project hooks'}
      </Button>
    </Row>
  )
}

function AgentHooks({ worktree, unavailable, refresh }: {
  worktree: WorktreeRow | null
  unavailable: boolean
  refresh: () => Promise<void>
}) {
  const pending = read(settingUp)
  const report = read(setupFeedback)
  const agents = worktree?.agentHooks ?? []
  const needsProjectHooks = agents.some((agent) => agent.scope === 'project')
  const commands = agents.filter((agent) => agent.scope === 'user')
    .map(({ harness }) => `hookah setup ${harness} --scope user`)
  const showReport = report !== null && report.workspaceId === worktree?.workspaceId
  return (
    <Stack gap="xs">
      <Heading level={3}>Agent hooks</Heading>
      <AgentList agents={agents} unavailable={unavailable} hasWorktree={worktree !== null} />
      <SetupAction worktree={worktree} unavailable={unavailable} needsProjectHooks={needsProjectHooks}
        pending={pending} refresh={refresh} />
      {commands.length > 0 && <Code block>{commands.join('\n')}</Code>}
      {showReport && <Callout tone={report.ok ? 'success' : 'warning'}><Code block>{report.message}</Code></Callout>}
    </Stack>
  )
}

function ValidatedTextField({ label, placeholder, buttonLabel, saved, busy, draftAtom, errorAtom, onSave, compareTrimmed = true }: {
  label: string
  placeholder?: string
  buttonLabel: string
  saved: string
  busy: boolean
  draftAtom: Atom<string | null>
  errorAtom: Atom<string | null>
  onSave: (value: string) => void
  compareTrimmed?: boolean
}) {
  const value = read(draftAtom) ?? saved
  const invalid = read(errorAtom)
  const unchanged = compareTrimmed ? value.trim() === saved : value === saved
  return (
    <Stack gap="xs">
      <Input label={label} value={value} disabled={busy} placeholder={placeholder}
        invalid={invalid !== null} onChange={(next) => {
          set(draftAtom, next)
          set(errorAtom, null)
        }} onSubmit={onSave} />
      <Row gap="xs">
        <Button size="sm" variant="outline" disabled={busy || unchanged}
          onPress={() => onSave(value)}>{buttonLabel}</Button>
      </Row>
      {invalid !== null && <Callout tone="warning">{invalid}</Callout>}
    </Stack>
  )
}

function PluginSettingsForm() {
  const values = read(settings)
  const error = read(settingsError)
  if (error !== null) return <Callout tone="warning" title="Could not load settings">{error}</Callout>
  if (values === null) return <Spinner label="Reading plugin settings" />

  const busy = read(saving)
  const feedback = read(saveFeedback)
  const path = read(pathDraft) ?? values.hookahPath
  return (
    <Stack gap="sm">
      <Select label="Hooks for hosted agents" value={values.setup} options={options} disabled={busy}
        onChange={(setup) => {
          if (setup === 'suggest' || setup === 'auto' || setup === 'off') void save({ setup })
        }} />
      <Stack gap="xs">
        <Input label="hookah command" value={path} disabled={busy} onChange={(value) => set(pathDraft, value)}
          onSubmit={(value) => save({ hookahPath: value })} />
        <Row gap="xs">
          <Button size="sm" variant="outline" disabled={busy || path === values.hookahPath}
            onPress={() => save({ hookahPath: path })}>Save command</Button>
        </Row>
      </Stack>
      <ValidatedTextField label="Check timeout (seconds)" buttonLabel="Save timeout"
        saved={String(values.checkTimeoutSeconds)} busy={busy} draftAtom={timeoutDraft}
        errorAtom={timeoutError} onSave={saveTimeout} compareTrimmed={false} />
      <ValidatedTextField label="WSL distribution (paired server)" placeholder="Ubuntu or hostId=Ubuntu"
        buttonLabel="Save WSL distribution" saved={values.wslDistro} busy={busy}
        draftAtom={wslDraft} errorAtom={wslError} onSave={saveWslDistro} />
      <ValidatedTextField label="Remote hosts (SSH mapping)" placeholder="ssh:mybox=dev@mybox.internal"
        buttonLabel="Save remote hosts" saved={values.remoteHosts} busy={busy}
        draftAtom={remoteHostsDraft} errorAtom={remoteHostsError} onSave={saveRemoteHosts} />
      {feedback !== null && <Callout tone={feedback.ok ? 'success' : 'warning'}>{feedback.message}</Callout>}
    </Stack>
  )
}

export default function Settings({ worktree, unavailable, refresh }: {
  worktree: WorktreeRow | null
  unavailable: boolean
  refresh: () => Promise<void>
}) {
  const hints = new Map<string, { name: string; command: string }>()
  for (const { health } of worktree?.projects ?? []) {
    for (const { name, state, hint } of health) {
      if (state === 'missing' && hint) hints.set(`${name}: ${hint}`, { name, command: hint })
    }
  }
  return (
    <Stack gap="md">
      <AgentHooks worktree={worktree} unavailable={unavailable} refresh={refresh} />
      {hints.size > 0 && (
        <Stack gap="xs">
          <Heading level={3}>Missing tools</Heading>
          {[...hints].map(([key, { name, command }]) => (
            <Stack key={key} gap="xs">
              <Text muted size="xs">{name}</Text>
              <Code block>{command}</Code>
            </Stack>
          ))}
        </Stack>
      )}
      <Stack gap="xs">
        <Heading level={3}>Plugin settings</Heading>
        <PluginSettingsForm />
      </Stack>
    </Stack>
  )
}
