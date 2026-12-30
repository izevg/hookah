import { assert, type mount } from 'orca/testing'
import { parseSlop } from '../../src/hookah'
import type { WorktreeList, WorktreeRow } from '../../src/protocol'
import { slopFile, slopJson } from './hookah'

const projectEvidence = parseSlop(slopJson('/repo/feat', 42, {
  files: [slopFile('src/hot.rs', 42, { duplicated_lines: 24, review_sites: 2, findings: 1, sloc: 200, max_cc: 13 })],
  findings: ['src/hot.rs:10: repeated block'],
  partial: true
}))
const changedEvidence = parseSlop(slopJson('/repo/feat', 12, { changedOnly: true }))

export const row = (over: Partial<WorktreeRow> = {}): WorktreeRow => ({
  workspaceId: 'w1', name: 'feat', branch: 'feature/feat', path: '/repo/feat',
  overall: 'fail', problems: 2, atMs: 1000, running: false, statusError: null, checkError: null,
  projects: [{
    root: '/repo/feat/src',
    status: { phase: 'stop', standing: 'fail', problems: 2, detail: null, atMs: 1000, lines: ['a.rs:1: x'] },
    toolchain: {
      project: '/repo/feat/src', ecosystem: 'rust', cache: 'hit',
      tools: [{ kind: 'lint', name: 'clippy' }],
      missing: [{ kind: 'mutation', name: 'cargo-mutants', hint: 'cargo install cargo-mutants' }]
    },
    health: [
      { kind: 'lint', name: 'clippy', state: 'fail', count: 2, hint: null },
      { kind: 'mutation', name: 'cargo-mutants', state: 'missing', count: 0, hint: 'cargo install cargo-mutants' }
    ]
  }],
  agentHooks: [{ harness: 'claude', scope: null }, { harness: 'codex', scope: 'project' }],
  slop: { overall: projectEvidence, changed: changedEvidence },
  ...over
})

export const unchecked = (workspaceId: string, name: string): WorktreeRow => row({
  workspaceId, name, branch: name, path: `/repo/${name}`,
  overall: null, problems: 0, atMs: null, projects: [],
  agentHooks: [], slop: { overall: null, changed: null }
})

export function listing(worktrees: WorktreeRow[], focusedWorkspaceId = 'w1'): WorktreeList {
  return { worktrees, focusedWorkspaceId, projectId: 'p', error: null, unsupportedWorkspace: null }
}

type View = Awaited<ReturnType<typeof mount>>

export async function verifyRender(view: View) {
  assert.deepEqual(view.errors, [])
  assert.deepEqual(view.warnings, [])
  assert.deepEqual(view.refusals, [])
  await view.unmount()
}

export const tabs = { type: 'Tabs', label: 'Sections' }
