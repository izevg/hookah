import type { OrcaWorkerApi } from 'orca/worker'
import { setupScope, type Hookah } from '../hookah'

export function userSetupCommand(harness: string): string {
  return `\`hookah setup ${harness} --scope user\``
}

function launchNoticeBody(harness: string, scope: 'project' | 'user', name: string): string {
  return scope === 'user'
    ? `Run ${userSetupCommand(harness)} in a terminal.`
    : `Run "hookah: set up hooks for this worktree" in ${name}, or \`hookah setup ${harness}\` in a terminal.`
}

export function createLaunchSetup(orca: OrcaWorkerApi) {
  const told = new Set<string>()
  return async (client: Hookah, w: { path: string; name: string }, harness: string, mode: 'suggest' | 'auto') => {
    const detection = (await client.detect(w.path)).find((x) => x.harness === harness)
    const scope = detection === undefined ? null : setupScope(detection)
    if (scope === null) return
    const key = `${w.path}|${harness}`
    if (mode === 'auto' && scope === 'project') {
      await client.setup(w.path, harness)
      told.add(key)
      void orca.host.call('notifications.show', {
        title: `hookah: set up for ${harness}`,
        body: `Wrote the ${harness} project config in ${w.name}. Review it before you commit.`
      })
      return
    }
    if (told.has(key)) return
    told.add(key)
    void orca.host.call('notifications.show', {
      title: `hookah is not set up for ${harness}`,
      body: launchNoticeBody(harness, scope, w.name)
    })
  }
}
