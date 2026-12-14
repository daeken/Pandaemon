'use strict';

// Consume the launch credential before building links or issuing requests.
const tokenKey = 'pandaemon.web.token';
const actorKey = 'pandaemon.web.actor';
let token;
function consumeCredential() {
  const params = new URLSearchParams(location.hash.slice(1));
  if (!params.has('token')) return;
  token = params.get('token');
  params.delete('token');
  history.replaceState(null, '', location.pathname + location.search + (params.size ? `#${params}` : ''));
  try {
    if (sessionStorage.getItem(tokenKey) !== token) sessionStorage.removeItem(actorKey);
    sessionStorage.setItem(tokenKey, token);
  } catch { /* In-memory fallback. */ }
}
consumeCredential();
if (token === undefined) {
  try { token = sessionStorage.getItem(tokenKey); } catch { /* Storage is optional. */ }
}

const lanes = [
  ['Ideas', 'ideas'], ['Backlog', 'backlog'], ['Ready', 'ready'],
  ['In progress', 'in_progress'], ['Blocked', 'blocked'], ['Done', 'done'],
];
const array = value => Array.isArray(value) ? value : [];
const validId = id => Number.isSafeInteger(id) && id > 0;
const idParam = value => /^\d+$/.test(value ?? '') && validId(Number(value)) ? Number(value) : null;
const column = card => {
  const name = String(card.column ?? 'Backlog').toLowerCase();
  return name === 'inprogress' ? 'in_progress' : name;
};
const columnName = card => lanes.find(([, key]) => key === column(card))?.[0] ?? card.column ?? 'Unknown';
const fields = card => ({
  title: card.title,
  description: card.ordinary_content?.description ?? '',
  acceptance_checks: array(card.ordinary_content?.acceptance_checks),
});
const editable = card => validId(card.revision) && typeof card.ordinary_content?.description === 'string' &&
  Array.isArray(card.ordinary_content?.acceptance_checks) && card.ordinary_content.acceptance_checks.every(v => typeof v === 'string');

function el(tag, className, ...children) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  node.append(...children.filter(child => child != null && child !== false));
  return node;
}
function button(text, action, style = 'quiet') {
  const node = el('button', `button ${style}`, text);
  node.type = 'button';
  node.addEventListener('click', action);
  return node;
}
function routeLink(text, project, card, className) {
  const params = new URLSearchParams();
  if (project != null) params.set('project', project);
  if (card != null) params.set('card', card);
  const node = el('a', className, text);
  node.href = `#${params}`;
  return node;
}
function live(tag, className, text) {
  const node = el(tag, className, text);
  node.setAttribute('role', 'status');
  return node;
}

class ApiError extends Error {
  constructor(message, status) { super(message); this.status = status; }
}
async function api(path, method = 'GET', payload) {
  const headers = { Accept: 'application/json' };
  if (token) headers.Authorization = `Bearer ${token}`;
  if (payload !== undefined) headers['Content-Type'] = 'application/json';
  const response = await fetch(path, {
    method, headers, body: payload === undefined ? undefined : JSON.stringify(payload),
    credentials: 'same-origin', cache: 'no-store', redirect: 'error',
  });
  const value = await response.json().catch(() => null);
  if (!response.ok) {
    throw new ApiError(typeof value?.error === 'string' ? value.error : `Request failed (HTTP ${response.status}).`, response.status);
  }
  if (value === null) throw new Error('The server did not return a JSON response.');
  return value;
}
const unauthorized = error => error.status === 401;
const missingEndpoint = error => [404, 405, 501].includes(error.status);
const errorText = error => unauthorized(error)
  ? 'This session is not authorized. Reopen the browser launch link to connect.' : error.message;

const drafts = new Map();
let actor = '';
try {
  if (token && sessionStorage.getItem(tokenKey) === token) actor = sessionStorage.getItem(actorKey) ?? '';
} catch { /* Storage is optional. */ }
let snapshot;
let cards = new Map();
let children = new Map();
let roots = [];
let detached = [];
let readOnly = false;
let boardRequest = 0;
let lastRoute;
let projects, view, status, refresh, editor;

function indexBoard(board) {
  if (!Array.isArray(board.cards) || board.cards.some(card => !validId(card?.id) || typeof card.title !== 'string')) {
    throw new Error('The server returned an invalid board.');
  }
  snapshot = board;
  cards = new Map(board.cards.map(card => [card.id, card]));
  children = new Map();
  roots = [];
  detached = [];
  for (const card of cards.values()) {
    if (card.parent_id == null) roots.push(card);
    else if (!cards.has(card.parent_id)) detached.push(card);
    else {
      if (!children.has(card.parent_id)) children.set(card.parent_id, []);
      children.get(card.parent_id).push(card);
    }
  }
}
const isContainer = card => card.kind === 'project' || children.has(card.id) || card.total_children > 0;
function ancestry(card) {
  const result = [];
  const seen = new Set();
  while (card && !seen.has(card.id)) {
    result.push(card);
    seen.add(card.id);
    card = cards.get(card.parent_id);
  }
  return result.reverse();
}
function readRoute() {
  const params = new URLSearchParams(location.hash.slice(1));
  const selectedId = idParam(params.get('card'));
  const selected = cards.get(selectedId);
  const projectId = idParam(params.get('project'));
  const defaultProject = (roots.find(isContainer) ?? roots[0])?.id ?? null;
  const project = params.get('project') === 'all' ? 'all' :
    projectId ?? (selected ? (cards.has(selected.parent_id) ? selected.parent_id : 'all') : defaultProject);
  return { project, selectedId, selected };
}
function setStatus(text, warning = false) {
  status.textContent = text;
  status.classList.toggle('warning', warning);
}
async function refreshBoard(message, focus = false) {
  const request = ++boardRequest;
  refresh.disabled = true;
  setStatus('Refreshing board…');
  try {
    const board = await api('/api/board');
    if (request !== boardRequest) return false;
    indexBoard(board);
    render(focus);
    setStatus(message ?? '');
    return true;
  } catch (error) {
    if (request === boardRequest) setStatus(`${snapshot ? 'Board not refreshed; showing the last snapshot. ' : 'Could not load the board. '}${errorText(error)}`, true);
    return false;
  } finally {
    if (request === boardRequest) refresh.disabled = false;
  }
}

function renderProjects(project) {
  const list = el('ul', 'project-list');
  const rootId = cards.has(project) ? ancestry(cards.get(project))[0]?.id : null;
  for (const [id, text] of [['all', 'Top level'], ...roots.filter(isContainer).map(card => [card.id, card.title])]) {
    const link = routeLink(text, id, null, 'project-link');
    if (project === id || rootId === id) {
      link.classList.add('current');
      if (project === id) link.setAttribute('aria-current', 'page');
    }
    list.append(el('li', '', link));
  }
  const count = snapshot.total_cards ?? cards.size + (snapshot.truncated ?? 0);
  projects.replaceChildren(el('p', 'eyebrow', 'Projects'), list,
    el('p', 'sidebar-note', `${count} ${count === 1 ? 'card' : 'cards'} on the board`));
}
function breadcrumbs(project) {
  const crumb = el('nav', 'crumbs', routeLink('Top level', 'all'));
  crumb.setAttribute('aria-label', 'Project path');
  const path = ancestry(project);
  for (const item of path.slice(0, -1)) {
    const separator = el('span', 'separator', '/');
    separator.setAttribute('aria-hidden', 'true');
    crumb.append(separator, routeLink(item.title, item.id));
  }
  return crumb;
}
function tile(card, project, selectedId) {
  const open = routeLink(card.title, project, card.id, 'tile-title');
  open.dataset.card = card.id;
  if (selectedId === card.id) open.setAttribute('aria-current', 'true');
  const caption = el('p', 'tile-meta', `#${card.id}`, card.kind && card.kind !== 'card' ? ` · ${card.kind}` : '');
  const tile = el('li', 'tile', caption, open);
  if (selectedId === card.id) tile.classList.add('selected');
  const labels = el('div', 'pills');
  if (card.paused || card.pause === 'Paused') labels.append(el('span', 'pill', 'Paused'));
  if (card.waiting?.reason) labels.append(el('span', 'pill', 'Waiting'));
  if (card.blocked_descendants > 0) labels.append(el('span', 'pill', `${card.blocked_descendants} blocked below`));
  if (card.verification_outcome) labels.append(el('span', 'pill', `Verification ${card.verification_outcome}`));
  if (labels.childElementCount) tile.append(labels);
  if (isContainer(card)) {
    const progress = Number.isInteger(card.completed_children) && Number.isInteger(card.total_children) && card.total_children > 0
      ? `${card.completed_children} of ${card.total_children} complete` : null;
    const go = routeLink('Open child board →', card.id, null, 'child-link');
    go.setAttribute('aria-label', `Open child board for ${card.title}`);
    tile.append(el('div', 'tile-footer', progress && el('span', 'tile-meta', progress), go));
  }
  return tile;
}
function kanban(scope, project, selectedId) {
  const section = el('div', 'kanban');
  section.tabIndex = 0;
  section.setAttribute('role', 'region');
  section.setAttribute('aria-label', 'Kanban columns');
  const laneByKey = new Map(lanes.map(([label, key]) => [key, { label, cards: [] }]));
  for (const card of scope) {
    const key = column(card);
    if (!laneByKey.has(key)) laneByKey.set(key, { label: columnName(card), cards: [] });
    laneByKey.get(key).cards.push(card);
  }
  for (const [key, lane] of laneByKey) {
    const known = lanes.some(([, id]) => id === key);
    const title = el('h2', 'lane-title', lane.label, el('span', 'lane-count', String(lane.cards.length)));
    const body = lane.cards.length ? el('ul', 'tiles', ...lane.cards.map(card => tile(card, project, selectedId))) : el('p', 'lane-empty', 'No cards');
    section.append(el('section', `lane ${known ? `lane-${key}` : ''}`, title, body));
  }
  return section;
}
function render(focus = false) {
  if (!snapshot) return;
  const route = readRoute();
  const { project: id, selectedId, selected } = route;
  const project = cards.get(id);
  const scope = id === 'all' ? [...roots, ...detached] : children.get(id) ?? [];
  const laneOffset = lastRoute?.project === id ? view.querySelector('.kanban')?.scrollLeft : 0;
  renderProjects(id);
  const heading = el('h1', '', project?.title ?? (id === 'all' || id == null ? 'Top level' : `Project #${id}`));
  heading.tabIndex = -1;
  const toolbar = el('div', 'board-tools');
  if (project) {
    toolbar.append(routeLink('Project details', id, id, 'button quiet'));
    if (!readOnly) toolbar.append(button('New request', () => openEditor(project, true), 'primary'));
  }
  const count = `${scope.length} ${scope.length === 1 ? 'card' : 'cards'}`;
  const header = el('header', 'board-header', project ? breadcrumbs(project) : el('p', 'eyebrow', 'Workspace board'),
    el('div', 'board-title-row', el('div', '', heading, el('p', 'subtle board-count', count)), toolbar));
  const content = el('div', 'board-body');
  const omitted = snapshot.truncated ?? (snapshot.total_cards ? snapshot.total_cards - cards.size : 0);
  if (omitted > 0) content.append(el('p', 'notice', `Partial board: ${omitted} ${omitted === 1 ? 'card was' : 'cards were'} omitted by the server. Counts in the columns include only visible cards.`));
  if (readOnly) content.append(el('p', 'notice read-only-notice', 'This server does not support browser authoring. You can still browse the board and inspect available history.'));
  view.replaceChildren(header, content);
  let detailHeading;
  if (selectedId != null) {
    const detail = inspector(route);
    content.append(detail);
    detailHeading = detail.querySelector('h2');
  }
  if (id != null && id !== 'all' && !project) content.append(el('p', 'notice', 'This project is not present in the current board snapshot.'));
  else if (!cards.size) content.append(el('p', 'empty-board', 'No cards are available yet.'));
  else {
    if (id === 'all' && detached.length) content.append(el('p', 'notice', 'Some cards are shown here because their parents were not returned.'));
    const board = kanban(scope, id, selectedId);
    content.append(board);
    if (laneOffset) board.scrollLeft = laneOffset;
  }
  if (focus) {
    const returnTile = lastRoute?.project === id && selectedId == null && lastRoute.selectedId != null
      ? view.querySelector(`[data-card="${lastRoute.selectedId}"]`) : null;
    (detailHeading ?? returnTile ?? heading).focus();
  }
  lastRoute = route;
}

function inspector({ project, selectedId, selected: card }) {
  const heading = el('h2', '', card?.title ?? `Card #${selectedId}`);
  heading.tabIndex = -1;
  const top = el('div', 'inspector-top', el('div', '', el('p', 'eyebrow', `Card #${selectedId}`), heading),
    routeLink('Close details', project, null, 'button quiet'));
  const panel = el('section', 'inspector', top);
  const nameId = 'detail-title';
  heading.id = nameId;
  panel.setAttribute('aria-labelledby', nameId);
  if (!card) {
    panel.append(el('p', 'notice', 'This card is not present in the current board snapshot. Its history may still be available.'));
  } else {
    const info = el('div', 'detail-meta', el('span', 'pill', columnName(card)),
      card.pause && el('span', 'pill', `Priority: ${card.pause}`),
      card.revision != null && el('span', 'pill', `Revision ${card.revision}`));
    if (card.verification_outcome) info.append(el('span', 'pill', `Verification ${card.verification_outcome}`));
    const tools = el('div', 'board-tools');
    if (isContainer(card) && project !== card.id) tools.append(routeLink('Open child board', card.id, null, 'button quiet'));
    if (!readOnly && editable(card)) tools.append(button('Edit request', () => openEditor(card, false), 'primary'));
    const parent = cards.get(card.parent_id);
    if (parent && parent.id !== project) tools.append(routeLink('Open parent board', parent.id, card.id, 'button quiet'));
    const detail = fields(card);
    panel.append(el('div', 'detail-toolbar', info, tools));
    if (card.waiting?.reason) panel.append(el('p', 'notice prose', `Waiting: ${card.waiting.reason}`));
    if (array(card.reasons).length) panel.append(el('ul', 'notes', ...card.reasons.map(reason => el('li', '', String(reason)))));
    if (detail.description) panel.append(el('h3', '', 'Description'), el('p', 'prose', detail.description));
    if (detail.acceptance_checks.length) panel.append(el('h3', '', 'Acceptance checks'),
      el('ol', 'acceptance', ...detail.acceptance_checks.map(check => el('li', 'prose', check || '(Blank check)'))));
    if (!detail.description && !detail.acceptance_checks.length) panel.append(el('p', 'subtle', 'No request description or acceptance checks.'));
    if (typeof card.description === 'string' && card.description) panel.append(el('h3', '', 'Runtime description'), el('p', 'prose', card.description));
    if (!readOnly && !editable(card)) panel.append(el('p', 'subtle', 'This snapshot does not include editable request fields and a revision.'));
  }
  const historyBody = el('div', 'history-body');
  const load = button('Load history', () => loadHistory(selectedId, historyBody, load));
  const historySection = el('section', 'history', el('div', 'detail-toolbar', el('h3', '', 'History'), load), historyBody);
  panel.append(historySection);
  // A direct card link also opens its latest history. The button allows a retry.
  loadHistory(selectedId, historyBody, load);
  return panel;
}

const historyGroups = [
  ['events', 'Activity', event => {
    const input = event?.input ?? event;
    const payload = input?.payload;
    return [[String(input?.kind ?? 'Event').replaceAll('_', ' '), input?.actor],
      payload?.question ?? payload?.answer ?? payload?.summary ?? payload?.text ?? payload?.message];
  }],
  ['revisions', 'Revisions', entry => [
    [`Revision ${entry?.card?.revision ?? '?'}`, entry?.card?.title, entry?.attribution?.actor, entry?.card?.column], entry?.attribution?.reason,
  ]],
  ['attempts', 'Attempts', attempt => [[`Attempt ${attempt?.generation ?? '?'}`, attempt?.worker, attempt?.ended ? 'Ended' : 'Active']]],
  ['products', 'Outputs', productSummary],
  ['input_products', 'Input provenance', productSummary],
  ['dependencies', 'Dependencies', item => [[item?.kind ?? 'Dependency']]],
];
function productSummary(product) {
  return [[product?.name ?? 'Product', product?.kind, product?.creator, `Revision ${product?.revision ?? '?'}`], product?.payload];
}
function disclosure(title, body, style = '') {
  return el('details', style, el('summary', '', title), body);
}
function jsonText(value) {
  // Generate full JSON only on demand (the disclosure may never be opened).
  const pre = el('pre');
  const details = disclosure('Full JSON', pre, 'json');
  function populate() {
    if (!details.open) return;
    pre.textContent = JSON.stringify(value, null, 2);
    details.removeEventListener('toggle', populate);
  }
  details.addEventListener('toggle', populate);
  return details;
}
async function loadHistory(id, target, control) {
  control.disabled = true;
  target.replaceChildren(live('p', 'subtle', 'Loading history…'));
  try {
    const data = await api(`/api/history/${id}`);
    const result = document.createDocumentFragment();
    const omitted = Object.values(data.truncated ?? {}).reduce((total, count) => total + (Number.isSafeInteger(count) && count > 0 ? count : 0), 0);
    if (omitted) result.append(el('p', 'notice', `${omitted} older ${omitted === 1 ? 'record was' : 'records were'} omitted by the server.`));
    let empty = true;
    for (const [key, label, summarize] of historyGroups) {
      const records = array(data[key]);
      if (!records.length) continue;
      empty = false;
      const list = el('ol', 'history-list');
      for (const record of records.slice().reverse()) {
        const [parts, preview] = summarize(record);
        const title = parts.filter(part => part != null && part !== '').map(String).join(' · ');
        list.append(el('li', '', el('p', 'history-title', title),
          typeof preview === 'string' && preview && el('p', 'prose preview', preview.length > 700 ? `${preview.slice(0, 700)}…` : preview),
          jsonText(record)));
      }
      result.append(disclosure(`${label} (${records.length})`, list, 'history-group'));
    }
    if (empty) result.append(el('p', 'subtle', 'No history records returned.'));
    result.append(jsonText(data));
    target.replaceChildren(result);
    control.textContent = 'Refresh history';
  } catch (error) {
    target.replaceChildren(live('p', 'notice', missingEndpoint(error)
      ? 'History is unavailable for this card or on this server.' : errorText(error)));
    control.textContent = 'Retry history';
  } finally { control.disabled = false; }
}

function editControl(label, input, hint) {
  return el('label', 'field', el('span', 'field-label', label), input, hint && el('span', 'hint', hint));
}
const equalField = (a, b) => Array.isArray(a) ? a.length === b.length && a.every((value, index) => value === b[index]) : a === b;
function changedFields(draft) {
  return Object.fromEntries(Object.entries(draft.values).filter(([key, value]) => !equalField(value, draft.base[key])));
}
function openEditor(card, create) {
  const key = `${create ? 'new' : 'edit'}-${card.id}`;
  let draft = drafts.get(key);
  if (!draft) {
    const base = create ? { title: '', description: '', acceptance_checks: [] } : fields(card);
    draft = { key, create, id: card.id, base, values: { ...base, acceptance_checks: [...base.acceptance_checks] },
      revision: card.revision, column: 'backlog', actor, label: card.title, message: '' };
    drafts.set(key, draft);
  }
  if (!create && card.revision !== draft.revision && !draft.uncertain) {
    draft.conflict = true;
    draft.current = editable(card) && card.revision > draft.revision ? card : null;
    draft.message = 'This card has changed since the draft started. Your draft is intact.';
  }
  renderEditor(draft);
  editor.showModal();
  editor.querySelector('input[name="title"]').focus();
}
function renderEditor(draft) {
  const title = el('h2', '', draft.create ? 'New request' : 'Edit request');
  title.id = 'editor-title';
  const heading = el('div', 'editor-heading', el('p', 'eyebrow', draft.create ? 'Create card' : `Card #${draft.id}`), title,
    el('p', 'subtle', draft.create ? `Under ${draft.label} · #${draft.id}` : `Draft based on revision ${draft.revision}`));
  const form = el('form', 'editor-form');
  const dataFields = el('fieldset', 'editor-fields');
  function bind(node, name, value, change, required = false) {
    node.name = name;
    node.value = value;
    node.required = required;
    node.addEventListener('input', () => change(node.value));
    return node;
  }
  const titleInput = bind(el('input'), 'title', draft.values.title, value => { draft.values.title = value; }, true);
  const actorInput = bind(el('input'), 'actor', draft.actor, value => { draft.actor = value; }, true);
  actorInput.autocomplete = 'off';
  const description = bind(el('textarea'), 'description', draft.values.description, value => { draft.values.description = value; });
  description.rows = 6;
  dataFields.append(editControl('Title', titleInput), editControl('Actor', actorInput, 'Name recorded with this change.'));
  if (draft.create) {
    const options = [['backlog', 'Backlog'], ['ideas', 'Ideas']].map(([value, name]) => {
      const option = el('option', '', name);
      option.value = value;
      return option;
    });
    const select = bind(el('select', '', ...options), 'column', draft.column, value => { draft.column = value; });
    dataFields.append(editControl('Column', select));
  }
  dataFields.append(editControl('Description', description, 'Optional. Line breaks are preserved.'));
  const rows = el('ol', 'check-rows');
  const add = button('Add check', () => {
    draft.values.acceptance_checks.push('');
    renderChecks(draft.values.acceptance_checks.length - 1);
  });
  function renderChecks(focusIndex, focusAction) {
    const checks = draft.values.acceptance_checks;
    rows.replaceChildren(...checks.map((value, index) => {
      const input = bind(el('textarea'), `check-${index + 1}`, value, value => { checks[index] = value; });
      input.rows = 2;
      const up = moveButton('↑', 'up', -1);
      const down = moveButton('↓', 'down', 1);
      function moveButton(glyph, direction, offset) {
        const next = index + offset;
        const control = button(glyph, () => {
          [checks[index], checks[next]] = [checks[next], checks[index]];
          renderChecks(next, direction);
        });
        control.disabled = next < 0 || next >= checks.length;
        control.dataset.move = direction;
        control.setAttribute('aria-label', `Move check ${index + 1} ${direction}`);
        return control;
      }
      const remove = button('Remove', () => {
        checks.splice(index, 1);
        renderChecks(Math.min(index, checks.length - 1));
      });
      remove.setAttribute('aria-label', `Remove check ${index + 1}`);
      return el('li', 'check-row', editControl(`Check ${index + 1}`, input), el('div', 'check-tools', up, down, remove));
    }));
    if (focusIndex != null) {
      const row = rows.children[focusIndex];
      (focusAction && row?.querySelector(`[data-move="${focusAction}"]:not(:disabled)`) || row?.querySelector('textarea') || add).focus();
    }
  }
  renderChecks();
  dataFields.append(el('fieldset', 'checks', el('legend', 'field-label', 'Acceptance checks'),
    el('p', 'hint', 'Optional. Add one observable outcome per check, in the order you want them reviewed.'), rows, add));
  const message = live('p', 'editor-message', draft.message);
  const conflict = el('div', 'conflict');
  if (draft.conflict) {
    const compare = button('Load latest revision', async () => {
      compare.disabled = true;
      message.textContent = 'Reading current revision…';
      try {
        const data = await api(`/api/history/${draft.id}`);
        if (!editable(data.card ?? {}) || data.card.id !== draft.id || data.card.revision <= draft.revision) {
          throw new Error('The server did not return a newer editable revision.');
        }
        draft.current = data.card;
        draft.message = 'Compare the current values below with your draft before continuing.';
        if (form.isConnected) { renderEditor(draft); editor.querySelector('.revision-review')?.focus(); }
      } catch (error) {
        draft.message = `Could not load the current revision. ${errorText(error)}`;
        message.textContent = draft.message;
      } finally { compare.disabled = false; }
    });
    conflict.append(compare);
    if (draft.current) {
      const current = fields(draft.current);
      const review = el('section', 'revision-review', el('h3', '', `Current revision ${draft.current.revision}`),
        el('p', '', current.title), el('p', 'prose', current.description || 'No description.'),
        current.acceptance_checks.length ? el('ol', 'acceptance', ...current.acceptance_checks.map(check => el('li', 'prose', check || '(Blank check)'))) : el('p', '', 'No acceptance checks.'));
      review.tabIndex = -1;
      conflict.append(review, button('Keep my changes on this revision', () => {
        draft.values = { ...current, acceptance_checks: [...current.acceptance_checks], ...changedFields(draft) };
        draft.base = current;
        draft.revision = draft.current.revision;
        draft.current = null;
        draft.conflict = false;
        draft.message = 'Draft updated. Review your changes and save when ready.';
        renderEditor(draft);
        editor.querySelector('input[name="title"]').focus();
      }));
    }
  }
  const close = button('Close draft', () => editor.close());
  const discard = button('Discard draft', () => { drafts.delete(draft.key); editor.close(); });
  const submit = el('button', 'button primary', draft.create ? 'Create request' : 'Save changes');
  submit.type = 'submit';
  submit.disabled = Boolean(draft.conflict || draft.uncertain || readOnly);
  form.append(dataFields, message, conflict, el('div', 'editor-actions', discard, close, submit));
  form.addEventListener('submit', async event => {
    event.preventDefault();
    if (submit.disabled) return;
    if (!draft.values.title.trim() || !draft.actor.trim()) {
      message.textContent = 'Enter a title and an actor name.';
      (!draft.values.title.trim() ? titleInput : actorInput).focus();
      return;
    }
    const payload = draft.create ? {
      parent: draft.id, actor: draft.actor, column: draft.column, title: draft.values.title,
      ...(draft.values.description ? { description: draft.values.description } : {}),
      ...(draft.values.acceptance_checks.length ? { acceptance_checks: draft.values.acceptance_checks } : {}),
    } : { expected_revision: draft.revision, actor: draft.actor, ...changedFields(draft) };
    if (!draft.create && Object.keys(payload).length === 2) {
      message.textContent = 'No changes to save.';
      return;
    }
    dataFields.disabled = submit.disabled = close.disabled = discard.disabled = true;
    const saveToken = token;
    editor.dataset.saving = 'true';
    message.textContent = 'Saving…';
    try {
      const receipt = await api(draft.create ? '/api/cards' : `/api/cards/${draft.id}`, draft.create ? 'POST' : 'PATCH', payload);
      if (saveToken !== token) return;
      if (!validId(receipt.id) || !validId(receipt.revision) ||
        (!draft.create && (receipt.id !== draft.id || receipt.revision <= draft.revision))) {
        throw new Error('The server returned an invalid save receipt.');
      }
      actor = draft.actor;
      try { sessionStorage.setItem(actorKey, actor); } catch { /* In-memory fallback. */ }
      drafts.delete(draft.key);
      editor.close();
      if (draft.create) {
        const hash = new URLSearchParams({ project: String(draft.id), card: String(receipt.id) });
        history.pushState(null, '', `#${hash}`);
      }
      // Reload rather than synthesizing cards with incomplete runtime metadata.
      if (!await refreshBoard(`Saved card #${receipt.id} · revision ${receipt.revision}.`, true)) {
        if (saveToken !== token) return;
        const refreshNotice = status.textContent;
        render(true);
        setStatus(`Saved card #${receipt.id} · revision ${receipt.revision}. ${refreshNotice}`, true);
      }
    } catch (error) {
      if (saveToken !== token) return;
      if (!draft.create && error.status === 409) {
        draft.conflict = true;
        draft.current = null;
        draft.message = 'Revision conflict: your draft is intact. Load the latest revision and review before saving again.';
      } else if (missingEndpoint(error) && error.message !== 'card not found') {
        readOnly = true;
        draft.message = 'Browser authoring is unavailable on this server. Your draft is intact; no fallback write was attempted.';
        // Keep the active draft controls available for copying until the dialog closes.
      } else if (!error.status || error.status >= 500) {
        draft.uncertain = true;
        draft.message = `The save could not be confirmed. Your draft is intact. Close the dialog and inspect the board before attempting another write. ${errorText(error)}`;
      } else {
        draft.message = errorText(error);
      }
      renderEditor(draft);
      const focusTarget = editor.querySelector('.conflict button') ?? editor.querySelector('.editor-message');
      focusTarget.tabIndex = focusTarget.matches('button') ? 0 : -1;
      focusTarget.focus();
    } finally { if (saveToken === token) delete editor.dataset.saving; }
  });
  editor.replaceChildren(heading, form);
}

function boot() {
  projects = document.getElementById('projects');
  view = document.getElementById('view');
  status = document.getElementById('status');
  refresh = document.getElementById('refresh');
  editor = document.getElementById('editor');
  refresh.addEventListener('click', () => refreshBoard('Board refreshed.'));
  editor.addEventListener('cancel', event => { if (editor.dataset.saving) event.preventDefault(); });
  editor.addEventListener('close', () => { if (readOnly && !view.querySelector('.read-only-notice')) render(true); });
  document.querySelector('.skip').addEventListener('click', event => {
    event.preventDefault();
    document.getElementById('workspace').focus();
  });
  window.addEventListener('hashchange', () => {
    const previousToken = token;
    consumeCredential();
    if (token !== previousToken) {
      snapshot = undefined;
      cards.clear();
      drafts.clear();
      actor = '';
      readOnly = false;
      delete editor.dataset.saving;
      if (editor.open) editor.close();
      editor.replaceChildren();
      lastRoute = undefined;
      view.replaceChildren();
      projects.replaceChildren();
      refreshBoard(undefined, true);
    } else render(true);
  });
  refreshBoard();
}
document.addEventListener('DOMContentLoaded', boot, { once: true });
