const branchRefLimit = 8;

function branchRefButtons(data, entry) {
  const search = entry.refQuery.toLowerCase();
  const matches = entry.refs.filter(name => name.toLowerCase().includes(search));
  if (!matches.length) return [empty('No matching branches. Enter another name or use a Git ref directly.')];
  const options = matches.slice(0, branchRefLimit).map(name => {
    const choose = button(name, () => {
      entry.ref = name;
      entry.picker = false;
      renderComparison(data.root);
      byId('base-ref')?.focus();
    }, 'ref-option mono');
    choose.dataset.focus = 'branch-ref-' + name;
    return el('li', '', choose);
  });
  return [el('ul', 'ref-list', ...options), matches.length > branchRefLimit
    ? el('p', 'caption', 'Showing ' + branchRefLimit + ' of ' + matches.length + ' matches. Type to narrow the list.') : ''];
}

function branchRefResults(data, entry) {
  const results = el('div', 'ref-results');
  results.id = 'branch-ref-results';
  results.hidden = !entry.picker;
  if (!entry.picker) return results;
  results.setAttribute('role', 'group');
  results.setAttribute('aria-label', 'Matching Git branches');
  if (entry.refError) {
    const retry = button('Retry branches', () => loadBranchRefs(data));
    retry.dataset.focus = 'retry-branches';
    results.append(empty('Could not list branches. Retry or enter a Git ref directly.'), retry);
  } else if (entry.refs == null) {
    const status = empty('Loading Git branches…');
    status.setAttribute('role', 'status');
    results.append(status);
  } else {
    results.append(...branchRefButtons(data, entry));
  }
  return results;
}

async function loadBranchRefs(data) {
  const entry = comparisonFor(data);
  if (entry.refsPending) return;
  entry.refsPending = true;
  entry.refError = false;
  const query = state.worktree === null ? '' : '?' + new URLSearchParams({ worktree: state.worktree });
  renderComparison(data.root);
  try {
    const { refs } = await request('/api/slop/refs' + query);
    entry.refs = refs;
  } catch {
    entry.refError = true;
  } finally {
    entry.refsPending = false;
    renderComparison(data.root);
  }
}

function togglePicker(data, entry) {
  entry.picker = !entry.picker;
  entry.refQuery = '';
  if (entry.picker && entry.refs == null && !entry.refError) loadBranchRefs(data);
  else renderComparison(data.root);
  if (entry.picker) {
    byId('base-ref')?.focus();
    byId('base-ref')?.select();
  }
}

function branchPicker(data, entry, base, submit) {
  const baseLabel = el('label', 'field-label', 'Base ref');
  baseLabel.htmlFor = base.id;
  const browse = button(entry.picker ? 'Hide branches' : 'Browse branches', () => togglePicker(data, entry), 'button');
  browse.id = 'browse-branches';
  browse.setAttribute('aria-expanded', entry.picker);
  browse.setAttribute('aria-controls', 'branch-ref-results');
  const field = el('div', 'base-field', el('div', 'base-labels', baseLabel, browse), base);
  const results = branchRefResults(data, entry);
  base.addEventListener('input', () => {
    entry.ref = base.value;
    entry.refQuery = base.value;
    submit.disabled = !entry.ref.trim();
    if (entry.picker) results.replaceChildren(...branchRefResults(data, entry).childNodes);
  });
  base.addEventListener('keydown', event => {
    if (!entry.picker) return;
    const first = results.querySelector('.ref-option');
    if (event.key === 'ArrowDown' && first) {
      event.preventDefault();
      first.focus();
    }
    if (event.key === 'Escape') {
      event.preventDefault();
      togglePicker(data, entry);
    }
  });
  results.addEventListener('keydown', event => navigateRefs(event, results, data, entry));
  return [field, results];
}

function navigateRefs(event, results, data, entry) {
  const options = [...results.querySelectorAll('.ref-option')];
  const index = options.indexOf(document.activeElement);
  if (event.key === 'ArrowDown') options[index + 1]?.focus();
  else if (event.key === 'ArrowUp') (options[index - 1] ?? byId('base-ref'))?.focus();
  else if (event.key === 'Escape') {
    togglePicker(data, entry);
    byId('base-ref')?.focus();
  } else return;
  event.preventDefault();
}
