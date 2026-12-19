'use strict';

// Consume the launch credential before building links or issuing requests.
const tokenKey = 'pandaemon.web.token';
const actorKey = 'pandaemon.web.actor';
const hosted = document.documentElement.hasAttribute('data-panda-hosted');
const hostedTokenKey = 'pandaemon.web.hosted.token';
let hostedRenewal;
let token;
function consumeCredential() {
  const params = new URLSearchParams(location.hash.slice(1));
  if (!params.has('token')) return;
  if (!hosted) token = params.get('token');
  params.delete('token');
  history.replaceState(null, '', location.pathname + location.search + (params.size ? `#${params}` : ''));
  if (hosted) return; // Hosted never accepts a URL credential.
  try {
    if (sessionStorage.getItem(tokenKey) !== token) sessionStorage.removeItem(actorKey);
    sessionStorage.setItem(tokenKey, token);
  } catch { /* In-memory fallback. */ }
}
consumeCredential();
if (token === undefined) {
  try { token = sessionStorage.getItem(hosted ? hostedTokenKey : tokenKey); } catch { /* Storage is optional. */ }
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
const editable = card => !card.spec_operation && validId(card.revision) && typeof card.ordinary_content?.description === 'string' &&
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
  if (hosted && !token) await recoverHosted();
  const used = token;
  let response = await webFetch(path, method, payload, used);
  if (hosted && response.status === 401) {
    if (token === used) setHostedToken(null);
    if (!token) await recoverHosted();
    // Never retry POST/PATCH (including chat). An interrupted request may have committed.
    if (method !== 'GET') throw new Error('Browser session renewed. Check the current state before submitting again.');
    response = await webFetch(path, method, payload, token);
  }
  return readResponse(response);
}

function webFetch(path, method, payload, credential) {
  const headers = { Accept: 'application/json' };
  if (credential) headers.Authorization = `Bearer ${credential}`;
  if (payload !== undefined) headers['Content-Type'] = 'application/json';
  return fetch(path, {
    method, headers, body: payload === undefined ? undefined : JSON.stringify(payload),
    credentials: hosted ? 'omit' : 'same-origin', cache: 'no-store', redirect: 'error',
  });
}

async function readResponse(response) {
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
  ? (hosted ? 'Browser session is not authorized. Reload to reconnect.' : 'This session is not authorized. Reopen the browser launch link to connect.') : error.message;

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
let editingDraft;
let projects, view, status, refresh, editor, specReviewDialog;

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
const isContainer = card => card.parent_id === null || card.kind === 'project' || children.has(card.id) || card.total_children > 0;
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
  const defaultProject = (roots.find(card => card.id === 1 && card.parent_id === null) ?? roots.find(isContainer) ?? roots[0])?.id ?? null;
  const cardBoard = selected?.parent_id === null ? selected.id : cards.has(selected?.parent_id) ? selected.parent_id : 'all';
  const project = params.get('project') === 'all' ? 'all' : projectId ?? (selectedId == null ? defaultProject : cardBoard);
  // A scoped detail link is for this board or one of its immediate children.
  // Don't fetch history (or offer editing/review) for a mismatched ID pair.
  const outOfScope = selectedId != null && (project === 'all'
    ? cards.has(selected?.parent_id)
    : !cards.has(project) || !selected || (selected.id !== project && selected.parent_id !== project));
  return { project, selectedId: outOfScope ? null : selectedId, selected: outOfScope ? null : selected, outOfScope };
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
  for (const [id, text] of [['all', 'Top level'], ...roots.map(card => [card.id, card.title])]) {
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
// Menus and drag/drop share the exact same move path and revision guard.
const moveColumns = lanes.filter(([, key]) => !['in_progress', 'done'].includes(key));
let draggedCard, cardAction;
const actionWrites = new Map();
const uncertainWork = new Map();
const ordinaryCard = card => {
  if (!card || card.spec_operation || !validId(card.parent_id) || !editable(card) || (card.kind && card.kind !== 'card')) return false;
  const lineage = ancestry(card);
  const [root] = lineage;
  return root?.id !== 1 && root?.parent_id === null && !lineage.some(node => node.spec_operation ||
    (node.kind && node.kind !== 'card' && !(node === root && node.kind === 'project')));
};
const movableCard = card => !readOnly && ordinaryCard(card) && moveColumns.some(([, key]) => key === column(card));
const startableCard = card => !readOnly && ordinaryCard(card) && column(card) === 'ideas';
const isPaused = card => card?.paused === true || String(card?.pause).toLowerCase() === 'paused';
const moveOptions = card => movableCard(card) ? moveColumns.filter(([, key]) => key !== column(card) &&
  (key !== 'ready' || !ancestry(card).some(isPaused))) : [];
const routeIncludes = (route, card) => !route.outOfScope && (route.selectedId === card.id ||
  (route.project === 'all' ? !cards.has(card.parent_id) : route.project === card.parent_id));
function cardActions(card, details = false) {
  const actions = el('div', 'card-actions');
  const options = moveOptions(card);
  if (options.length) {
    const summary = el('summary', 'button quiet', 'Move to');
    summary.setAttribute('aria-label', `Move to another column: ${card.title}`);
    const choices = el('div', 'move-choices', ...options.map(([label, key]) => button(label, () => {
      menu.open = false;
      summary.focus();
      requestMove(card, key);
    })));
    const menu = el('details', 'move-menu', summary, choices);
    menu.addEventListener('keydown', event => {
      if (event.key === 'Escape' && menu.open) {
        event.preventDefault();
        menu.open = false;
        summary.focus();
      }
    });
    actions.append(menu);
  }
  if (startableCard(card)) actions.append(button('Start Work', () => openCardAction(card, 'work'), 'primary'));
  if (details && ordinaryCard(card)) actions.append(button('View work result', () => openCardAction(card, 'result')));
  return actions.childElementCount ? actions : null;
}
function clearDrag() {
  draggedCard = undefined;
  for (const lane of view.querySelectorAll('.lane.drop-target, .lane.drop-active')) lane.classList.remove('drop-target', 'drop-active');
}
function setupDrag(tile, card) {
  if (!moveOptions(card).length) return;
  tile.draggable = true;
  tile.addEventListener('dragstart', event => {
    if (event.target !== tile || !event.dataTransfer || actionWrites.has(card.id) || !routeIncludes(readRoute(), card)) {
      event.preventDefault();
      return;
    }
    draggedCard = card;
    event.dataTransfer.setData('text/plain', `Card #${card.id}: ${card.title}`);
    event.dataTransfer.effectAllowed = 'move';
    for (const [, key] of moveOptions(card)) view.querySelector(`.lane-${key}`)?.classList.add('drop-target');
  });
  tile.addEventListener('dragend', clearDrag);
}
function setupDrop(lane, key) {
  const accepts = () => draggedCard && routeIncludes(readRoute(), draggedCard) &&
    moveOptions(draggedCard).some(([, target]) => target === key);
  lane.addEventListener('dragover', event => {
    if (!accepts()) return;
    event.preventDefault();
    event.dataTransfer.dropEffect = 'move';
    lane.classList.add('drop-active');
  });
  lane.addEventListener('dragleave', event => {
    if (!lane.contains(event.relatedTarget)) lane.classList.remove('drop-active');
  });
  lane.addEventListener('drop', event => {
    if (!accepts()) return;
    event.preventDefault();
    const card = draggedCard;
    clearDrag();
    requestMove(card, key);
  });
}

function workResponse(value, id) {
  const card = value?.card;
  const attempt = value?.attempt;
  if (card?.id !== id || !validId(card.parent_id) || !validId(card.revision) || typeof card.title !== 'string' ||
      typeof card.description !== 'string' || !Array.isArray(card.acceptance_checks) ||
      card.acceptance_checks.some(check => typeof check !== 'string') || !lanes.some(([, key]) => key === column(card)) ||
      !['inherit', 'paused', 'normal', 'high'].includes(card.pause) ||
      (attempt !== null && (attempt?.card_id !== id || !['running', 'finished', 'expired', 'interrupted'].includes(attempt.status) ||
        (attempt.summary !== null && typeof attempt.summary !== 'string') ||
        !Array.isArray(attempt.children) || attempt.children.length > 12 || attempt.children.some(child => !validId(child) || child === id) ||
        (attempt.blocked !== null && typeof attempt.blocked !== 'boolean')))) throw new Error('Invalid card work response.');
  return value;
}
function workMatches(card, result) {
  const current = result?.card;
  return current && current.revision === card.revision && current.parent_id === card.parent_id &&
    current.title === card.title && column(current) === 'ideas';
}
function workPause(card, result) {
  const scope = ancestry(card);
  const [root] = scope;
  return { root: isPaused(root), nested: isPaused(result.card) || scope.slice(1, -1).some(isPaused) };
}
function workAvailable(card, result) {
  return workMatches(card, result) && result.attempt?.status !== 'running' && !workPause(card, result).nested;
}
function workResult(card, { attempt }) {
  const heading = el('h3', '', 'Latest Astra run');
  const result = el('section', 'work-result', heading);
  if (!attempt) {
    result.append(el('p', 'subtle', 'No work result yet.'));
    return result;
  }
  result.append(el('p', '', ({ running: 'Astra run in progress.', finished: attempt.blocked ? 'Run finished · Blocked' : 'Run finished',
    expired: 'Run expired. No result was saved.', interrupted: 'Run interrupted. No result was saved.' })[attempt.status]));
  if (attempt.summary) result.append(el('p', 'prose', attempt.summary));
  if (attempt.children.length) result.append(el('h3', '', 'Child Ideas created'), el('ul', 'acceptance', ...attempt.children.map(id => {
    const child = cards.get(id);
    return el('li', '', routeLink(child?.parent_id === card.id ? `${child.title} (#${id})` : `Idea #${id}`, card.id, id));
  })));
  return result;
}
function actionCurrent(action) {
  const route = readRoute();
  return cardAction === action && action.dialog.open && route.project === action.route.project &&
    route.selectedId === action.route.selectedId && !route.outOfScope;
}
function actionIncludes(route, card, chatScope) {
  if (chatScope === undefined) return routeIncludes(route, card);
  return boardChatScope(route)?.id === chatScope && (card.id === chatScope || card.parent_id === chatScope);
}
function actionFresh(action) {
  const card = cards.get(action.card.id);
  return actionCurrent(action) && card && actionIncludes(action.route, card, action.chatScope) && card.revision === action.card.revision &&
    card.title === action.card.title && column(card) === column(action.card) && (action.kind === 'move'
      ? moveOptions(card).some(([, key]) => key === action.destination) : startableCard(card));
}
function requestMove(card, destination) {
  openCardAction(card, 'move', destination);
}
function openCardAction(card, kind, destination, chatScope) {
  const route = readRoute();
  if (cardAction?.dialog.open || !actionIncludes(route, card, chatScope) || !ordinaryCard(card)) return;
  const dialog = el('dialog', 'card-action-dialog');
  dialog.setAttribute('aria-labelledby', 'card-action-title');
  const action = { card, kind, destination, route, chatScope, dialog, trigger: document.activeElement, attribution: actor };
  cardAction = action;
  dialog.addEventListener('cancel', event => { if (action.writing) event.preventDefault(); });
  dialog.addEventListener('close', () => {
    if (cardAction === action) cardAction = undefined;
    dialog.remove();
    if (document.activeElement !== document.body && document.activeElement !== dialog) return;
    const tile = view.querySelector(`[data-card="${card.id}"]`);
    (action.trigger?.isConnected && action.trigger !== document.body ? action.trigger :
      (readRoute().selectedId === card.id ? view.querySelector('#detail-title') : tile) ?? view.querySelector('h1') ?? refresh).focus();
  });
  document.body.append(dialog);
  renderCardAction(action);
  dialog.showModal();
  dialog.querySelector('h2').focus();
  if (kind !== 'move') loadWork(action);
}
function renderCardAction(action) {
  const { card, kind, dialog, destination, loading, writing, error, result, closedWrite } = action;
  const moving = kind === 'move';
  const reviewing = kind === 'work';
  const title = el('h2', '', moving ? 'Move card' : reviewing ? 'Review Start Work' : 'Work result');
  title.id = 'card-action-title';
  title.tabIndex = -1;
  const focusWasInside = dialog.contains(document.activeElement);

  const close = button(closedWrite || kind === 'result' ? 'Close' : 'Cancel', () => dialog.close());
  close.disabled = Boolean(writing);
  const footer = el('div', 'editor-actions', close);
  const state = live('p', 'action-state', loading ? 'Checking work status…' : writing ?
    (moving ? 'Moving card…' : 'Astra is working…') : error ?? '');
  state.classList.toggle('notice', Boolean(error));

  const uncertain = uncertainWork.get(card.id) === card.revision;
  const canWrite = !loading && !writing && !closedWrite && !error && !actionWrites.has(card.id) &&
    (moving || (reviewing && result && !uncertain && workAvailable(card, result)));
  const body = el(canWrite ? 'form' : 'div', 'editor-form action-body', state,
    result && !moving && workResult(card, result));
  if (canWrite) {
    const isPaused = reviewing && workPause(card, result).root;
    let allow;
    if (moving) body.append(el('p', '', `${columnName(card)} → ${moveColumns.find(([, key]) => key === destination)?.[0]}`));
    else {
      const detail = result.card;
      body.append(el('p', '', 'This sends the scoped card context to OpenAI for one Astra run. Astra may create up to 12 child Ideas. This does not launch repository workers or change the project’s pause setting.'),
        el('p', 'subtle', 'Review the card before sending. Do not send passwords, API keys, or other secrets.'),
        detail.description && el('p', 'prose', detail.description),
        detail.acceptance_checks.length && el('ol', 'acceptance', ...detail.acceptance_checks.map(check => el('li', 'prose', check))));
      if (isPaused) {
        allow = el('input');
        allow.type = 'checkbox';
        body.append(el('label', 'action-override notice', allow, 'Allow this single Astra run while the project is paused. Keep the project paused.'));
      }
    }
    const [input, label] = specActor('Actor', 'Name to record with this action (up to 128 UTF-8 bytes).', action.attribution);
    const issue = live('p', 'chat-validation');
    const submit = el('button', 'button primary', moving ? 'Confirm move' : 'Approve and Start Work');
    submit.type = 'submit';
    const update = () => {
      issue.textContent = chatInputError(input.value, 128);
      submit.disabled = !input.value.trim() || Boolean(issue.textContent) || (isPaused && !allow.checked);
    };
    input.addEventListener('input', () => { action.attribution = input.value; update(); });
    allow?.addEventListener('change', update);
    update();
    footer.append(submit);
    body.append(label, issue);
    body.addEventListener('submit', event => {
      event.preventDefault();
      if (!submit.disabled) submitCardAction(action, input.value.trim(), Boolean(allow?.checked));
    });
  } else if (!moving && !loading && !writing) {
    if (reviewing && uncertain) body.append(el('p', 'notice', 'The last start was not confirmed. Check work status; this browser will not resubmit that approval.'));
    if (reviewing && !closedWrite && !error && result && workPause(card, result).nested) {
      body.append(el('p', 'notice', 'This card or a nested board is paused. Start Work cannot override a nested pause.'));
    }
    footer.prepend(button('Recheck work status', () => loadWork(action)));
  }
  body.append(footer);

  dialog.replaceChildren(el('header', 'editor-heading', el('p', 'eyebrow', `Card #${card.id} · Revision ${card.revision}`), title,
    el('p', 'prose', card.title)), body);
  if (focusWasInside) title.focus();
}
async function loadWork(action) {
  if (!actionCurrent(action) || action.loading || action.writing) return;
  action.loading = true;
  action.error = '';
  action.result = undefined;
  renderCardAction(action);
  try {
    action.result = workResponse(await api(`/api/cards/${action.card.id}/work`), action.card.id);
    if (action.kind === 'work' && !action.closedWrite && (!actionFresh(action) || !workMatches(action.card, action.result))) {
      action.error = 'The card changed or is no longer in scope. Reload the board and open a new review.';
    }
  } catch (error) {
    action.error = missingEndpoint(error) ? 'Work status is unavailable on this server.' : `Could not check work status. ${errorText(error)}`;
  } finally {
    action.loading = false;
    if (actionCurrent(action)) renderCardAction(action);
  }
}
async function submitCardAction(action, name, allowPaused) {
  const { card, kind, destination } = action;
  const moving = kind === 'move';
  if (action.writing || action.closedWrite || actionWrites.has(card.id)) return;
  if (!actionFresh(action) || (!moving && (!workAvailable(card, action.result) ||
      uncertainWork.get(card.id) === card.revision || Boolean(workPause(card, action.result).root) !== allowPaused))) {
    action.closedWrite = true;
    action.error = 'The card changed or is no longer in scope. Reload the board and review again.';
    if (actionCurrent(action)) renderCardAction(action);
    return;
  }
  action.writing = action.closedWrite = true;
  actionWrites.set(card.id, action);
  if (!moving) action.result = undefined;
  renderCardAction(action);
  try {
    const result = await api(`/api/cards/${card.id}/${moving ? 'move' : 'work'}`, 'POST', {
      revision: card.revision, actor: name, ...(moving ? { column: destination } : { allow_paused: allowPaused }),
    });
    const response = workResponse(result, card.id);
    if (moving && column(response.card) !== destination) throw new Error('Move result did not match the destination.');
    if (!moving) {
      if (response.attempt?.status !== 'finished' || !['ideas', 'blocked'].includes(column(response.card))) {
        throw new Error('Work completion was not confirmed.');
      }
      action.result = response;
    }
    if (actionWrites.get(card.id) !== action) return;
    rememberActor(name);
    const refreshed = await refreshBoard(moving ? `Moved card #${card.id}.` : `Updated work status for card #${card.id}.`);
    if (actionCurrent(action)) {
      if (!refreshed) action.error = 'The action returned a result, but the board was not refreshed. Refresh the board to see the latest state.';
      else if (moving) action.dialog.close();
    }
  } catch (error) {
    if (actionWrites.get(card.id) !== action) return;
    const stale = error.status === 409;
    const rejected = [400, 401, 403, 404, 405, 422, 501].includes(error.status);
    if (!moving && !stale && !rejected) uncertainWork.set(card.id, card.revision);
    action.error = stale ? `${errorText(error)} The action was not retried. Review the refreshed board before trying again.` :
      rejected ? `The server rejected the action. ${errorText(error)}` :
        `The outcome is unknown. The request was not retried. ${moving ? 'Check the refreshed board.' : 'Recheck work status before taking another action.'}`;
    await refreshBoard();
  } finally {
    if (actionWrites.get(card.id) === action) actionWrites.delete(card.id);
    action.writing = false;
    if (actionCurrent(action)) renderCardAction(action);
  }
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
  if (card.spec_operation) labels.append(el('span', 'pill', specOperationStatus(card.spec_operation)));
  if (labels.childElementCount) tile.append(labels);
  if (isContainer(card)) {
    const progress = Number.isInteger(card.completed_children) && Number.isInteger(card.total_children) && card.total_children > 0
      ? `${card.completed_children} of ${card.total_children} complete` : null;
    const go = routeLink('Open child board →', card.id, null, 'child-link');
    go.setAttribute('aria-label', `Open child board for ${card.title}`);
    tile.append(el('div', 'tile-footer', progress && el('span', 'tile-meta', progress), go));
  }
  const actions = cardActions(card);
  if (actions) tile.append(actions);
  setupDrag(tile, card);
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
    const laneNode = el('section', `lane ${known ? `lane-${key}` : ''}`, title, body);
    if (known) setupDrop(laneNode, key);
    section.append(laneNode);
  }
  return section;
}
function render(focus = false) {
  if (!snapshot) return;
  const route = readRoute();
  clearDrag();
  const { project: id, selectedId, selected } = route;
  const project = cards.get(id);
  const scope = id === 'all' ? [...roots, ...detached] : children.get(id) ?? [];
  const laneOffset = lastRoute?.project === id ? view.querySelector('.kanban')?.scrollLeft : 0;
  renderProjects(id);
  const heading = el('h1', '', project?.title ?? (id === 'all' || id == null ? 'Top level' : `Project #${id}`));
  heading.tabIndex = -1;
  const toolbar = el('div', 'board-tools');
  const chat = boardChatScope(route);
  if (openBoardChat?.id !== chat?.id) closeBoardChat();
  if (chat) toolbar.append(boardChatAction(chat));
  if (project) {
    toolbar.append(routeLink('Project details', id, id, 'button quiet'));
    if (!readOnly && !project.spec_operation) toolbar.append(button('New request', () => openEditor(project, true), 'primary'));
    if (project.parent_id == null && !project.spec_operation) toolbar.append(button('New spec review', () => openSpecCreate(project)));
  }
  const count = `${scope.length} ${scope.length === 1 ? 'card' : 'cards'}`;
  const header = el('header', 'board-header', project ? breadcrumbs(project) : el('p', 'eyebrow', 'Workspace board'),
    el('div', 'board-title-row', el('div', '', heading, el('p', 'subtle board-count', count)), toolbar));
  const content = el('div', 'board-body');
  const omitted = snapshot.truncated ?? (snapshot.total_cards ? snapshot.total_cards - cards.size : 0);
  if (omitted > 0) content.append(el('p', 'notice', `Partial board: ${omitted} ${omitted === 1 ? 'card was' : 'cards were'} omitted by the server. Counts in the columns include only visible cards.`));
  if (readOnly) content.append(el('p', 'notice read-only-notice', 'This server does not support browser authoring. You can still browse the board and inspect available history.'));
  view.replaceChildren(header, content);
  if (openBoardChat) content.append(openBoardChat.panel);
  if (route.outOfScope) content.append(el('p', 'notice', 'This card is not on the selected board in the current snapshot. Open its own board to see its details.'));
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

const boardChats = new Map();
let openBoardChat;

function boardChatScope(route) {
  if (route.outOfScope || (route.selectedId != null && !route.selected)) return null;
  const card = route.selected ?? cards.get(route.project);
  if (card) {
    const type = route.selected ? 'card' : 'board';
    return { id: card.id, type, label: `${route.selected ? 'Card' : 'Board'}: ${card.title} (#${card.id})`, discussionOnly: Boolean(card.spec_operation) };
  }
  return route.project === 'all' || route.project == null ? { id: 0, label: 'Top level' } : null;
}
function closeBoardChat() {
  openBoardChat?.panel.remove();
  openBoardChat = undefined;
}
function resetBoardChat() {
  closeBoardChat();
  boardChats.clear();
}
function boardChatAction(scope) {
  const label = scope.id === 0 ? 'Chat with top-level agent' : `Chat with ${scope.type} agent`;
  const control = button(label, () => {
    if (boardChatScope(readRoute())?.id !== scope.id) return;
    if (openBoardChat?.id === scope.id) {
      closeBoardChat();
      control.setAttribute('aria-expanded', 'false');
      return;
    }
    const session = boardChats.get(scope.id) ?? { id: scope.id, draft: '', attribution: actor };
    boardChats.set(scope.id, session);
    const panel = el('section', 'board-chat');
    panel.id = 'board-chat';
    panel.setAttribute('aria-labelledby', 'board-chat-title');
    openBoardChat = { ...scope, panel };
    control.setAttribute('aria-expanded', 'true');
    view.querySelector('.board-body').prepend(panel);
    if (!session.pending && !session.data && !session.error) runBoardChat(session, 'load');
    else paintBoardChat(session);
    panel.querySelector('h2').focus();
  });
  control.setAttribute('aria-expanded', String(openBoardChat?.id === scope.id));
  control.setAttribute('aria-controls', 'board-chat');
  if (openBoardChat?.id === scope.id) {
    const previous = openBoardChat;
    openBoardChat = { ...scope, panel: previous.panel };
    const session = boardChats.get(scope.id);
    if (scope.label !== previous.label || scope.discussionOnly !== previous.discussionOnly || scope.type !== previous.type || session?.workTarget) paintBoardChat(session);
  }
  return control;
}
function chatResponse(value, id) {
  const kind = id === 0 ? 'project' : 'idea';
  const proposal = value?.proposal;
  if (value?.scope !== id || !Number.isSafeInteger(value.version) || value.version < 0 ||
      !Array.isArray(value.messages) || value.messages.some(message =>
        !['user', 'assistant'].includes(message?.role) || typeof message.text !== 'string') ||
      (proposal !== null && (proposal?.kind !== kind || typeof proposal.title !== 'string' ||
        typeof proposal.description !== 'string' || !Array.isArray(proposal.acceptance_checks) ||
        proposal.acceptance_checks.some(check => typeof check !== 'string'))) ||
      (value.created_id !== null && !validId(value.created_id))) throw new Error('Invalid conversation response');
  return value;
}
// Use only the ephemeral structured handoff, never assistant prose or a title lookup.
function chatWorkCard(session) {
  const target = session.workTarget;
  const route = readRoute();
  const scope = boardChatScope(route);
  if (!target || !scope || scope.id !== session.id || scope.discussionOnly || !scope.id || scope.type !== session.workScope) return null;
  const card = cards.get(target.target_id);
  if (!startableCard(card) || card.revision !== target.revision || card.title !== target.title) return null;
  return card.id === scope.id || card.parent_id === scope.id ? card : null;
}
const chatEncoder = new TextEncoder();
function chatInputError(raw, maxBytes) {
  if (/[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/.test(raw)) return 'Remove unsupported control characters.';
  if (chatEncoder.encode(raw).length > maxBytes) return `This exceeds the ${maxBytes}-byte limit.`;
  return '';
}
async function runBoardChat(session, action, payload) {
  const { id, data } = session;
  if (session.pending || boardChats.get(id) !== session || boardChatScope(readRoute())?.id !== id) return;
  if (action !== 'load' && (!data || session.error || payload.version !== data.version)) return;
  const path = `/api/chat/${id}`;
  session.pending = action;
  const workScope = boardChatScope(readRoute())?.type;
  session.workTarget = undefined;
  session.error = '';
  paintBoardChat(session, '.chat-status');
  try {
    const response = chatResponse(await (action === 'load' ? api(path) :
      api(action === 'confirm' ? `${path}/confirm` : path, 'POST', payload)), id);
    if (response.version < (data?.version ?? 0) || (action !== 'load' && response.version === data.version) ||
        (action === 'confirm' && (!response.created_id || response.proposal))) throw new Error('Stale or incomplete conversation response');
    if (session.uncertain && response.version > session.uncertain.version) {
      const draft = session.draft.trim();
      if (session.uncertain.messages.has(draft) && response.messages.findLast(message => message.role === 'user')?.text === draft) session.draft = '';
      session.uncertain = undefined;
    }
    session.data = response;
    if (action === 'send') session.draft = '';
    const target = response.work_target;
    if (action === 'send' && !response.proposal && !response.created_id && validId(target?.target_id) &&
        validId(target.revision) && typeof target.title === 'string') {
      session.workTarget = target;
      session.workScope = workScope;
    }
  } catch (error) {
    if (action === 'load') {
      session.error = unauthorized(error) ? 'This session is not authorized to load the conversation.' :
        'Could not load the conversation. Refresh it before sending or confirming.';
    } else if (error.status === 409) {
      session.error = 'The conversation changed. Refresh it and review the latest state before taking another action.';
    } else if ([400, 401, 403, 404, 405, 413, 422].includes(error.status)) {
      session.error = `The server rejected this action (HTTP ${error.status}). Refresh the conversation before taking another action.`;
    } else {
      session.uncertain ??= { version: data.version, messages: new Set() };
      if (action === 'send') session.uncertain.messages.add(payload.message);
      session.error = 'The outcome is unknown. This request was not retried. Refresh the conversation to check what was saved.';
    }
  } finally {
    session.pending = undefined;
    paintBoardChat(session, session.error ? '.chat-refresh' : action === 'send' && session.data?.proposal ? '.chat-review-title' :
      action === 'confirm' ? '.chat-result' : session.workTarget ? '.chat-work-review' : 'textarea');
  }
}
function paintBoardChat(session, focusSelector) {
  const { id, data, pending, error, uncertain } = session;
  if (openBoardChat?.id !== id || boardChats.get(id) !== session || boardChatScope(readRoute())?.id !== id) return;
  const { panel, label, discussionOnly } = openBoardChat;
  const hadFocus = panel.contains(document.activeElement);
  const heading = el('h2', '', `Agent chat · ${label}`);
  heading.id = 'board-chat-title';
  heading.tabIndex = -1;
  const refreshChat = button('Refresh conversation', () => runBoardChat(session, 'load'), 'quiet chat-refresh');
  refreshChat.disabled = Boolean(pending);
  const state = live('p', 'chat-status', pending ? ({ load: 'Loading conversation…', send: 'Sending message…', confirm: 'Confirming proposal…' })[pending] :
    error || (uncertain ? 'The previous write is still unverified. The same action cannot be repeated at this version.' : ''));
  state.tabIndex = -1;
  state.classList.toggle('notice', Boolean(error || (!pending && uncertain)));
  const context = id === 0 ? 'top-level workspace titles and IDs' :
    'this scope’s title, description, acceptance checks, column, and immediate child summaries';
  const text = el('p', 'subtle', `Sending shares your message, the last 20 turns of this scoped conversation, and ${context} with OpenAI. Do not enter passwords, API keys, or other secrets. Chat does not pass credentials or execute commands. ${discussionOnly ? 'Spec-operation chats are discussion only.' : 'Chat never starts work; a suggestion requires a separate review and approval.'}`);
  panel.replaceChildren(el('div', 'detail-toolbar', heading, refreshChat), text, state);
  if (!data) {
    if (hadFocus && focusSelector) (panel.querySelector(focusSelector) ?? heading).focus();
    return;
  }
  if (data.messages.length) {
    const history = el('ol', 'chat-transcript', ...data.messages.map(message => el('li', '',
      el('strong', '', message.role === 'user' ? 'You' : 'Agent'), el('p', 'prose', message.text))));
    history.setAttribute('aria-label', 'Conversation messages');
    panel.append(history);
    history.scrollTop = history.scrollHeight;
  } else panel.append(el('p', 'subtle', 'No messages yet.'));
  if (data.created_id !== null) {
    const result = routeLink(id === 0 ? `Open paused project #${data.created_id}` : `Open Idea #${data.created_id}`,
      id === 0 ? data.created_id : id, id === 0 ? null : data.created_id, 'chat-result');
    result.addEventListener('click', event => {
      if (!event.defaultPrevented && !event.metaKey && !event.ctrlKey && !event.shiftKey && !event.altKey && !cards.has(data.created_id)) refreshBoard();
    });
    panel.append(el('p', 'chat-receipt', 'Created: ', result));
  }
  if (session.workTarget) {
    const target = chatWorkCard(session);
    const review = button('Review Start Work', () => {
      const current = chatWorkCard(session);
      if (current) openCardAction(current, 'work', undefined, session.id);
      else paintBoardChat(session, '.chat-work-review');
    }, 'primary chat-work-review');
    panel.append(el('div', 'chat-proposal', el('h3', '', 'Suggested Start Work'), target
      ? el('p', 'prose', `#${target.id} · ${target.title} · Revision ${target.revision}`)
      : el('p', 'notice', 'The suggested card is not current and in scope. Refresh the board and ask again.'),
    target && !pending && !error && review));
  }
  const disabled = Boolean(pending || error);
  const textarea = el('textarea');
  textarea.rows = 3;
  textarea.value = session.draft;
  textarea.disabled = Boolean(pending);
  const send = el('button', 'button primary', 'Send message');
  send.type = 'submit';
  const messageError = live('p', 'chat-validation');
  const messageReady = () => !disabled && session.draft.trim() &&
    !chatInputError(session.draft, 8192) && !uncertain?.messages.has(session.draft.trim());
  const updateSend = () => {
    messageError.textContent = chatInputError(session.draft, 8192);
    send.disabled = !messageReady();
  };
  updateSend();
  textarea.addEventListener('input', () => { session.draft = textarea.value; updateSend(); });
  const proposal = discussionOnly ? null : data.proposal;
  const form = el('form', 'chat-composer', editControl('Message', textarea,
    proposal ? 'Sending another message replaces this proposal.' : 'Up to 8192 UTF-8 bytes.'), messageError, send);
  form.addEventListener('submit', event => {
    event.preventDefault();
    if (messageReady()) runBoardChat(session, 'send', { message: session.draft.trim(), version: data.version });
  });
  panel.append(form);
  if (proposal) {
    const project = proposal.kind === 'project';
    const title = el('h3', 'chat-review-title', project ? 'Review proposed paused project' : 'Review proposed child Idea');
    title.tabIndex = -1;
    const name = el('input');
    name.type = 'text';
    name.value = session.attribution;
    name.disabled = Boolean(pending);
    const confirm = button(project ? 'Confirm and create paused project' : 'Confirm and add Idea', () => {
      if (!confirm.disabled) runBoardChat(session, 'confirm', { version: data.version, actor: session.attribution.trim() });
    }, 'primary');
    const actorError = live('p', 'chat-validation');
    const updateConfirm = () => {
      const issue = chatInputError(session.attribution, 128);
      actorError.textContent = issue;
      confirm.disabled = disabled || !session.attribution.trim() || Boolean(issue || uncertain);
    };
    updateConfirm();
    name.addEventListener('input', () => { session.attribution = name.value; updateConfirm(); });
    panel.append(el('div', 'chat-proposal', title, el('p', 'subtle', project ? 'Creates a new paused board at Top level.' : `Adds to Ideas under #${id}.`),
      el('h4', 'prose', proposal.title), el('p', 'prose', proposal.description || '(No description)'),
      el('h4', '', 'Acceptance checks'), proposal.acceptance_checks.length ? el('ol', 'acceptance',
        ...proposal.acceptance_checks.map(check => el('li', 'prose', check))) : el('p', 'subtle', 'No acceptance checks.'),
      editControl('Confirming actor', name, 'Name to record with this change (up to 128 UTF-8 bytes).'), actorError, confirm));
  }
  if (hadFocus && focusSelector) (panel.querySelector(focusSelector) ?? heading).focus();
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
    const actions = cardActions(card, true);
    if (actions) tools.append(actions);
    const detail = fields(card);
    panel.append(el('div', 'detail-toolbar', info, tools));
    if (card.waiting?.reason) panel.append(el('p', 'notice prose', `Waiting: ${card.waiting.reason}`));
    if (array(card.reasons).length) panel.append(el('ul', 'notes', ...card.reasons.map(reason => el('li', '', String(reason)))));
    if (detail.description) panel.append(el('h3', '', 'Description'), el('p', 'prose', detail.description));
    if (detail.acceptance_checks.length) panel.append(el('h3', '', 'Acceptance checks'),
      el('ol', 'acceptance', ...detail.acceptance_checks.map(check => el('li', 'prose', check || '(Blank check)'))));
    if (!detail.description && !detail.acceptance_checks.length) panel.append(el('p', 'subtle', 'No request description or acceptance checks.'));
    if (typeof card.description === 'string' && card.description) panel.append(el('h3', '', 'Runtime description'), el('p', 'prose', card.description));
    if (card.spec_operation) panel.append(specOperationPanel(card.id, card.spec_operation));
    else if (!readOnly && !editable(card)) panel.append(el('p', 'subtle', 'This snapshot does not include editable request fields and a revision.'));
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
    if (data.card?.spec_operation && !cards.get(id)?.spec_operation) {
      result.append(specOperationPanel(id, data.card.spec_operation));
    }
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
  if (card.spec_operation || cards.get(card.id)?.spec_operation) return;
  const key = `${create ? 'new' : 'edit'}-${card.id}`;
  let draft = drafts.get(key);
  if (!draft) {
    const base = create ? { title: '', description: '', acceptance_checks: [] } : fields(card);
    draft = { key, create, id: card.id, base, values: { ...base, acceptance_checks: [...base.acceptance_checks] },
      revision: card.revision, column: 'backlog', actor, label: card.title, message: '' };
    drafts.set(key, draft);
  }
  if (!create && card.revision !== draft.revision && !draft.uncertain && !draft.saving) {
    draft.conflict = true;
    draft.current = editable(card) && card.revision > draft.revision ? card : null;
    draft.message = 'This card has changed since the draft started. Your draft is intact.';
  }
  editingDraft = draft;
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
  submit.disabled = Boolean(draft.conflict || draft.uncertain || readOnly || draft.saving);
  dataFields.disabled = close.disabled = discard.disabled = Boolean(draft.saving);
  form.append(dataFields, message, conflict, el('div', 'editor-actions', discard, close, submit));
  form.addEventListener('submit', async event => {
    event.preventDefault();
    if (submit.disabled || editingDraft !== draft || !editor.open) return;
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
    draft.saving = true;
    const saveRoute = readRoute();
    const isActive = () => editor.open && editingDraft === draft;
    draft.message = message.textContent = 'Saving…';
    try {
      const receipt = await api(draft.create ? '/api/cards' : `/api/cards/${draft.id}`, draft.create ? 'POST' : 'PATCH', payload);
      if (saveToken !== token) return;
      if (!validId(receipt.id) || !validId(receipt.revision) ||
        (!draft.create && (receipt.id !== draft.id || receipt.revision <= draft.revision))) {
        throw new Error('The server returned an invalid save receipt.');
      }
      rememberActor(draft.actor);
      drafts.delete(draft.key);
      const active = isActive();
      if (active) editor.close();
      const current = readRoute();
      if (active && draft.create && current.project === saveRoute.project && current.selectedId === saveRoute.selectedId) {
        const hash = new URLSearchParams({ project: String(draft.id), card: String(receipt.id) });
        history.pushState(null, '', `#${hash}`);
      }
      // Reload rather than synthesizing cards with incomplete runtime metadata.
      if (!await refreshBoard(`Saved card #${receipt.id} · revision ${receipt.revision}.`, active)) {
        if (saveToken !== token) return;
        const refreshNotice = status.textContent;
        render(active && !editor.open);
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
      draft.saving = false;
      if (isActive()) {
        renderEditor(draft);
        const focusTarget = editor.querySelector('.conflict button') ?? editor.querySelector('.editor-message');
        focusTarget.tabIndex = focusTarget.matches('button') ? 0 : -1;
        focusTarget.focus();
      }
    } finally { draft.saving = false; }
  });
  editor.replaceChildren(heading, form);
}

const specEndpoint = '/api/spec-operations';
const specEvidence = 'supplied_unverified';
const specLimit = 128000;
let specDialogEpoch = 0;
const specKinds = { InitialBoard: 'Initial board', UpdateFromSpec: 'Update from spec' };
const evidenceWarning = 'Supplied repository evidence is UNVERIFIED. This workflow compares structured inputs; it does not inspect the repository, verify citations, or run tests.';
const specKind = kind => Object.hasOwn(specKinds, kind) ? specKinds[kind] : 'Spec operation';
const specOperationStatus = meta => `${specKind(meta.kind)} · ${meta.approved ? 'Approved' : 'Review pending'}`;
const record = value => value !== null && typeof value === 'object' && !Array.isArray(value);
function specError(error) {
  const message = errorText(error);
  return message.length > 500 ? `${message.slice(0, 500)}…` : message;
}
function specOperationPanel(id, meta) {
  return el('section', 'spec-summary', el('h3', '', specOperationStatus(meta)),
    el('p', 'subtle', 'Protected review card · Supplied repository evidence is UNVERIFIED.'),
    button('Open spec review', () => openSpecReview(id, cards.get(id)?.parent_id ?? meta.project_id), 'primary'));
}
function specHeader(title, subtitle) {
  const heading = el('h2', '', title);
  heading.id = 'spec-review-title';
  heading.tabIndex = -1;
  specReviewDialog.replaceChildren(el('header', 'editor-heading', el('p', 'eyebrow', 'Spec operations'), heading,
    subtitle && el('p', 'subtle', subtitle)));
  if (!specReviewDialog.open) {
    specDialogEpoch++;
    specReviewDialog.showModal();
  }
  heading.focus();
  specReviewDialog.scrollTop = 0;
}
function specClose() {
  return button('Close', () => specReviewDialog.close());
}
function specActor(label, hint, name = actor) {
  const input = el('input');
  input.value = name;
  input.autocomplete = 'off';
  input.required = true;
  return [input, editControl(label, input, hint)];
}
function rememberActor(name) {
  actor = name;
  try { sessionStorage.setItem(actorKey, actor); } catch { /* In-memory fallback. */ }
}
function specSession() {
  const credential = token;
  const epoch = specDialogEpoch;
  const project = readRoute().project;
  return () => credential === token && epoch === specDialogEpoch && specReviewDialog.open && project === readRoute().project;
}
function openSpecCreate(project) {
  specHeader('New spec review', `Project: ${project.title} · #${project.id}`);
  const active = specSession();
  const form = el('form', 'editor-form');
  const data = el('fieldset', 'editor-fields');
  const kind = el('select', '', ...Object.entries(specKinds).map(([key, label]) => {
    const option = el('option', '', label);
    option.value = key;
    return option;
  }));
  const [actorInput, actorField] = specActor('Preparing actor', 'Name recorded on the review card.');
  const file = el('input');
  file.type = 'file';
  file.accept = '.json,application/json';
  const json = el('textarea');
  json.rows = 12;
  json.required = true;
  json.spellcheck = false;
  const exampleRef = { source: 'example-spec', digest: 'example-revision' };
  const example = { spec: { reference: exampleRef, requirements: [
    ['scope-id', { kind: 'Scope', parent: null, title: 'Example scope', content: { description: '', acceptance_checks: [] } }],
    ['leaf-id', { kind: 'Leaf', parent: 'scope-id', title: 'Example requirement', content: { description: 'Describe the request.', acceptance_checks: ['One observable outcome'] } }],
  ] }, observations: { spec: exampleRef, repo: { repository: 'example-repository', commit: '0123456789abcdef0123456789abcdef01234567' }, requirements: {} } };
  const message = live('p', 'editor-message', '');
  const close = specClose();
  const submit = el('button', 'button primary', 'Prepare review');
  submit.type = 'submit';
  let importing = false;
  let attempted = false;
  file.addEventListener('change', async () => {
    const picked = file.files[0];
    if (!picked) return;
    importing = json.disabled = file.disabled = submit.disabled = true;
    try {
      if (picked.size > specLimit) throw new Error('Choose a JSON file no larger than 128,000 bytes.');
      const text = await picked.text();
      parseSpecInput(text);
      if (!active() || !form.isConnected) return;
      json.value = text;
      message.textContent = 'File loaded into the text box. Nothing was sent. Inspect it before preparing the review.';
    } catch (error) {
      message.textContent = `File not loaded: ${specError(error)}`;
    } finally {
      file.value = '';
      importing = json.disabled = file.disabled = false;
      submit.disabled = attempted;
    }
  });
  data.append(editControl('Review type', kind, 'Initial board requires no accepted baseline for this spec source. Update from spec compares with its last approved baseline.'),
    actorField, editControl('Import a local JSON file (optional)', file, 'Only the file you pick is read. Successful import replaces the text below; it does not submit the form.'),
    editControl('Structured spec and observations (JSON)', json, 'Paste an object with spec and observations, or import output from panda spec-intake prepare. Any included project_id and kind must match this project and review type. Missing assessments remain Unknown.'),
    disclosure('Example input structure', el('pre', '', JSON.stringify(example, null, 2))));
  form.append(el('p', 'notice', evidenceWarning), data, message, el('div', 'editor-actions', close, submit));
  form.addEventListener('submit', async event => {
    event.preventDefault();
    if (!active() || !form.isConnected || importing || attempted) return;
    if (!actorInput.value.trim()) { message.textContent = 'Enter the preparing actor.'; actorInput.focus(); return; }
    let payload;
    try {
      const input = parseSpecInput(json.value);
      if (Object.hasOwn(input, 'project_id') && input.project_id !== project.id) {
        throw new Error(`The supplied project_id does not match this project (#${project.id}). Open the intended project before preparing the review.`);
      }
      if (Object.hasOwn(input, 'kind') && input.kind !== kind.value) {
        throw new Error(`The supplied kind does not match the selected review type (${kind.value}). Select the matching review type before preparing the review.`);
      }
      const { spec, observations } = input;
      payload = { actor: actorInput.value, project_id: project.id, kind: kind.value, spec, observations };
      // The HTTP server enforces this limit on its compact, forwarded payload.
      if (new TextEncoder().encode(JSON.stringify({ op: 'spec-operation-prepare-v1', ...payload })).length > specLimit) {
        throw new Error('The encoded request exceeds 128,000 bytes. Reduce the size of the supplied input.');
      }
    } catch (error) { message.textContent = specError(error); json.focus(); return; }
    attempted = data.disabled = submit.disabled = close.disabled = true;
    specReviewDialog.dataset.busy = 'true';
    message.textContent = 'Preparing a review, not applying board changes…';
    try {
      const response = await api(specEndpoint, 'POST', payload);
      if (!active()) return;
      const prepared = response.operation;
      if (prepared?.project_id !== project.id || prepared.kind !== payload.kind) throw new Error('The server did not return the requested review.');
      renderSpecReview(response, prepared.card?.id, project.id, payload.actor);
      rememberActor(payload.actor);
      refreshBoard(`Prepared spec review #${prepared.card.id}. No requirement cards were changed.`);
    } catch (error) {
      if (!active()) return;
      // An interrupted or malformed response may hide a successful prepare.
      if (error instanceof ApiError && error.status >= 400 && error.status < 500) {
        attempted = submit.disabled = false;
        message.textContent = `Could not confirm preparation. ${specError(error)} Check the project board before resubmitting.`;
      } else {
        message.textContent = `Preparation could not be confirmed. Check the project board for a new review card before resubmitting. ${specError(error)}`;
      }
    } finally {
      if (active()) {
        delete specReviewDialog.dataset.busy;
        data.disabled = close.disabled = false;
      }
    }
  });
  specReviewDialog.append(form);
}
function parseSpecInput(text) {
  let value;
  try { value = JSON.parse(text); } catch { throw new Error('Enter valid JSON.'); }
  if (!record(value?.spec) || !record(value?.observations)) throw new Error('Provide a JSON object containing both spec and observations objects.');
  return value;
}
function renderSpecLoadError(text, retry) {
  specReviewDialog.append(el('div', 'editor-form', live('p', 'notice', text),
    el('div', 'editor-actions', retry, specClose())));
}
async function openSpecReview(id, projectId) {
  if (!validId(id)) return;
  specHeader(`Spec review #${id}`, 'Loading the stored proposal…');
  specReviewDialog.append(el('div', 'editor-form', live('p', 'subtle', 'Loading…'), el('div', 'editor-actions', specClose())));
  const loading = specReviewDialog.lastChild;
  const active = specSession();
  try {
    const response = await api(`${specEndpoint}/${id}`);
    if (active() && loading.isConnected) renderSpecReview(response, id, projectId);
  } catch (error) {
    if (!active() || !loading.isConnected) return;
    specHeader(`Spec review #${id}`);
    renderSpecLoadError(`Could not load the proposal. ${specError(error)}`, button('Retry load', () => openSpecReview(id, projectId)));
  }
}
function reviewFacts(facts) {
  const list = el('dl', 'review-facts');
  for (const [label, value] of facts) list.append(el('dt', '', label), el('dd', 'prose', value));
  return list;
}
const specText = value => typeof value === 'string' ? value || '(empty)' : JSON.stringify(value) ?? '(not supplied)';
const specParentText = value => value == null ? 'Project root' : `Requirement ${specText(value)}`;
function boardParentText(value) {
  if (value === 'Root') return 'Project root';
  if (value?.Requirement !== undefined) return `Requirement ${value.Requirement}`;
  if (value?.UnmanagedCard !== undefined) return `Unmanaged card #${value.UnmanagedCard}`;
  return specText(value);
}
function renderChecksValue(checks) {
  return checks.length ? el('ol', 'review-checks', ...checks.map(check => el('li', 'prose', specText(check)))) : '(no checks)';
}
function evidenceText(link) {
  if (link?.File) {
    const { path, lines } = link.File;
    return `File: ${path}${lines ? ` · lines ${lines[0]}–${lines[1]}` : ''}`;
  }
  if (link?.Test) return `Test: ${link.Test.locator} · reported outcome: ${link.Test.outcome}`;
  if (link?.Work) return `Related work: card #${link.Work.card_id} · revision ${link.Work.revision}`;
  return specText(link);
}
function specFields(fields) {
  return reviewFacts([['Kind', specText(fields.kind)], ['Parent', specParentText(fields.parent)], ['Title', specText(fields.title)],
    ['Description', specText(fields.content?.description)], ['Acceptance checks', renderChecksValue(array(fields.content?.acceptance_checks))]]);
}
const diffFields = [ ['kind', 'Kind'], ['parent', 'Parent'], ['title', 'Title'], ['description', 'Description'], ['acceptance_checks', 'Acceptance checks'] ];
const reviewReasons = { RelatedWork: 'Related existing work', NoAcceptedRequirement: 'No accepted requirement', MissingBoundCard: 'Bound card is missing', MissingBinding: 'No accepted binding' };
function proposalRow(row) {
  const fields = row.desired ?? row.accepted;
  const action = row.action;
  let summary, blocked = false;
  const changes = reviewList('review-diffs');
  if (action === 'Create') summary = 'Create card';
  else if (action === 'Keep') summary = 'Keep card as is';
  else if (action === 'RetainRemoved') summary = 'Removed from spec — retain existing card and binding';
  else if (action?.Review) {
    summary = `Needs resolution: ${Object.hasOwn(reviewReasons, action.Review) ? reviewReasons[action.Review] : specText(action.Review)}`;
    blocked = true;
  } else if (record(action?.Reconcile)) {
    summary = 'Reconcile card';
    for (const [key, name] of diffFields) {
      const diff = action.Reconcile[key];
      if (diff === 'Keep') continue;
      const values = diff?.Conflict ?? diff?.Set;
      if (!record(values)) throw new Error('Unsupported field diff.');
      const conflict = !!diff.Conflict;
      blocked ||= conflict;
      const format = key === 'parent' ? boardParentText : key === 'acceptance_checks' ? value => renderChecksValue(array(value)) : specText;
      changes.append(el('li', conflict ? 'review-conflict' : '', el('h5', '', `${name}${conflict ? ' conflict' : key === 'parent' ? ' move' : ' change'}`), reviewFacts([
        ...(conflict ? [['Accepted baseline', format(values.accepted)]] : []), ['Current board', format(values.current)], ['Proposed', format(values.proposed)],
      ])));
    }
    if (blocked) summary = 'Reconcile card — unresolved conflict';
  } else throw new Error('Unsupported proposal action.');
  const change = row.change?.Changed;
  const changeText = change ? `${[change.moved && 'moved', change.edited && 'edited'].filter(Boolean).join(' and ') || 'changed'}` : specText(row.change);
  const assessment = row.assessment;
  const evidence = array(assessment?.evidence);
  const coverage = assessment?.coverage ?? 'Unknown';
  const section = el('article', 'review-row', el('h4', '', fields?.title || row.id),
    el('p', 'subtle', `${row.id} · ${fields?.kind ?? 'Requirement'} · Spec change: ${changeText}`),
    el('p', blocked ? 'notice' : 'review-action', summary),
    reviewFacts([[row.desired ? 'Proposed parent' : 'Last accepted parent', specParentText(fields?.parent)],
      ['Board binding', row.binding ? `#${row.binding.card_id}${row.binding.current ? ` · revision ${row.binding.current.revision}` : ' · current card unavailable'}` : 'None'],
      ['Reported coverage', coverage === 'Unknown' ? 'Unknown — not a gap' : specText(coverage)]]));
  if (changes.childElementCount) section.append(changes);
  if (row.desired) {
    const desired = disclosure('Proposed spec fields', specFields(row.desired));
    if (action === 'Create') desired.open = true;
    section.append(desired);
  }
  if (row.accepted) section.append(disclosure('Last accepted spec fields', specFields(row.accepted)));
  if (evidence.length) {
    const links = el('ul', 'review-evidence', ...evidence.map(entry => el('li', '', el('strong', '', evidenceText(entry.link)),
      entry.note && el('p', 'prose', specText(entry.note)))));
    const details = disclosure(`Supplied evidence (${evidence.length}) · UNVERIFIED`, links);
    details.open = true;
    section.append(details);
  } else section.append(el('p', 'subtle', 'No evidence supplied.'));
  return { section, blocked };
}
function reviewList(style) {
  const list = el('ul', style);
  // Safari can drop list semantics when the visual markers are removed.
  list.setAttribute('role', 'list');
  return list;
}
function proposalTree(proposal) {
  if (!Array.isArray(proposal.rows)) throw new Error('The proposal did not return typed rows.');
  const tree = reviewList('review-tree');
  const removed = reviewList('review-removed');
  const nodes = new Map();
  let blockers = 0;
  for (const row of proposal.rows) {
    if (typeof row?.id !== 'string' || nodes.has(row.id) || (!row.desired && !row.accepted)) throw new Error('Invalid proposal row.');
    const { section, blocked } = proposalRow(row);
    if (blocked) blockers++;
    nodes.set(row.id, { row, node: el('li', '', section) });
  }
  for (const { row, node } of nodes.values()) {
    if (!row.desired) { removed.append(node); continue; }
    if (row.desired.parent == null) { tree.append(node); continue; }
    const parent = nodes.get(row.desired.parent);
    if (!parent?.row.desired || parent.node === node || node.contains(parent.node)) throw new Error('Invalid proposed nesting.');
    if (!parent.children) { parent.children = reviewList('review-tree'); parent.node.append(parent.children); }
    parent.children.append(node);
  }
  return { tree, removed, blockers };
}
function renderSpecReview(response, id, projectId, actorDefault) {
  const operation = response?.operation;
  const proposal = operation?.proposal;
  const reviewToken = response?.review_token;
  if (response?.ok !== true || response.repository_evidence !== specEvidence || !validId(id) || operation?.card?.id !== id ||
      !validId(operation.project_id) || !Object.hasOwn(specKinds, operation.kind) || !record(proposal) ||
      (!operation.approval && reviewToken == null)) throw new Error('The server did not return a usable spec review.');
  if (validId(projectId) && operation.project_id !== projectId) throw new Error('The stored review is for a different project.');
  const { tree, removed, blockers } = proposalTree(proposal);
  const approved = operation.approval;
  const body = el('div', 'editor-form spec-proposal', el('p', 'notice', evidenceWarning),
    reviewFacts([['Spec source', specText(proposal.spec?.source)], ['Spec digest', specText(proposal.spec?.digest)],
      ['Repository', specText(proposal.repo?.repository)], ['Commit', specText(proposal.repo?.commit)],
      ...(proposal.operation?.UpdateBoard?.accepted ? [['Accepted spec digest', specText(proposal.operation.UpdateBoard.accepted.digest)]] : [])]),
    el('h3', '', 'Proposed hierarchy'), tree.childElementCount ? tree : el('p', 'subtle', 'No proposed requirements.'));
  if (removed.childElementCount) body.append(el('h3', '', 'Removed requirements'), removed);
  body.append(disclosure('Typed proposal JSON', el('pre', '', JSON.stringify(proposal, null, 2))));
  const tokenDisclosure = !approved && disclosure('Review token for this proposal', el('pre', '', JSON.stringify(reviewToken, null, 2)));
  if (tokenDisclosure) body.append(tokenDisclosure);
  const footer = el('section', 'review-footer');
  const actions = el('div', 'editor-actions');
  const close = specClose();
  const reload = button('Reload stored review', () => openSpecReview(id, operation.project_id));
  const message = live('p', 'editor-message', '');
  if (approved) footer.append(approvalPanel(approved));
  else if (blockers) footer.append(el('p', 'notice', `Approval is blocked: ${blockers} ${blockers === 1 ? 'requirement needs' : 'requirements need'} resolution. Resolve the underlying inputs or board conflicts and prepare a new review.`));
  else {
    const [input, actorField] = specActor('Approving actor', 'Name recorded with the approval.', actorDefault);
    const displayed = specSession();
    const approve = button('Approve this exact proposal', async () => {
      if (!displayed() || !body.isConnected || approve.disabled) return;
      if (!input.value.trim()) { message.textContent = 'Enter the approving actor.'; input.focus(); return; }
      const approveAs = input.value;
      const active = displayed;
      approve.disabled = input.disabled = close.disabled = reload.disabled = true;
      specReviewDialog.dataset.busy = 'true';
      message.textContent = 'Submitting explicit approval…';
      try {
        const response = await api(`${specEndpoint}/${id}/approve`, 'POST', { review_token: reviewToken, actor: approveAs });
        if (!active()) return;
        if (response.ok !== true || response.repository_evidence !== specEvidence || response.approval?.operation_id !== id) {
          throw new Error('The server did not return a matching approval receipt.');
        }
        rememberActor(approveAs);
        tokenDisclosure.remove();
        specReviewDialog.querySelector('header .subtle').textContent = `Project #${operation.project_id} · Approved`;
        footer.replaceChildren(approvalPanel(response.approval), el('div', 'editor-actions', close));
        specReviewDialog.querySelector('.review-receipt h3').focus();
        refreshBoard(`Approved spec review #${id}. Supplied evidence remains UNVERIFIED.`);
      } catch (error) {
        if (!active()) return;
        message.textContent = `Approval was not confirmed. ${specError(error)} Reload the stored review to check its status. If the proposal is stale, prepare a new review and inspect its changes.`;
        reload.disabled = false;
        reload.focus();
      } finally {
        if (active()) {
          close.disabled = reload.disabled = false;
          delete specReviewDialog.dataset.busy;
        }
      }
    }, 'primary');
    footer.append(el('h3', '', 'Explicit approval'),
      el('p', '', 'Approval applies the displayed proposal to the board. It does not verify evidence, complete work, or approve a newer proposal.'), actorField);
    actions.append(approve);
  }
  actions.prepend(close, reload);
  footer.append(message, actions);
  body.append(footer);
  const project = cards.get(operation.project_id);
  specHeader(`${specKind(operation.kind)} review #${id}`, `Project #${operation.project_id}${project ? ` · ${project.title}` : ''} · ${approved ? 'Approved' : 'Review pending'}`);
  specReviewDialog.append(body);
}
function approvalPanel(approval) {
  const heading = el('h3', '', 'Approval recorded');
  heading.tabIndex = -1;
  const summary = map => Object.entries(map ?? {}).map(([key, value]) => `${key} → #${value}`).join('\n') || 'None';
  const section = el('section', 'review-receipt', heading, reviewFacts([['Actor', specText(approval.attribution?.actor)],
    ['Created cards', summary(approval.created)], ['Updated cards', summary(approval.updated)]]));
  section.setAttribute('role', 'status');
  return section;
}

function boot() {
  projects = document.getElementById('projects');
  view = document.getElementById('view');
  status = document.getElementById('status');
  refresh = document.getElementById('refresh');
  editor = document.getElementById('editor');
  specReviewDialog = document.getElementById('spec-review');
  specReviewDialog.addEventListener('cancel', event => { if (specReviewDialog.dataset.busy) event.preventDefault(); });
  specReviewDialog.addEventListener('close', () => {
    if (specReviewDialog.open) return;
    specReviewDialog.replaceChildren();
    if (document.activeElement === document.body) (view.querySelector('h2, h1') ?? refresh).focus();
  });
  refresh.addEventListener('click', () => refreshBoard('Board refreshed.'));
  editor.addEventListener('cancel', event => { if (editingDraft?.saving) event.preventDefault(); });
  editor.addEventListener('close', () => {
    if (editor.open) return;
    editingDraft = undefined;
    if (readOnly && !view.querySelector('.read-only-notice')) render(true);
  });
  document.querySelector('.skip').addEventListener('click', event => {
    event.preventDefault();
    document.getElementById('workspace').focus();
  });
  window.addEventListener('hashchange', () => {
    const previousToken = token;
    consumeCredential();
    const nextRoute = readRoute();
    const routeChanged = lastRoute?.project !== nextRoute.project || lastRoute?.selectedId !== nextRoute.selectedId;
    if (token !== previousToken || (specReviewDialog.open && routeChanged)) {
      ++specDialogEpoch;
      delete specReviewDialog.dataset.busy;
      if (specReviewDialog.open) specReviewDialog.close();
      specReviewDialog.replaceChildren();
    }
    if (token !== previousToken || routeChanged || nextRoute.outOfScope) cardAction?.dialog.close();
    if (token !== previousToken) {
      actionWrites.clear();
      uncertainWork.clear();
    }
    if (token !== previousToken || (editor.open && routeChanged)) {
      if (editor.open) editor.close();
      editingDraft = undefined;
      editor.replaceChildren();
    }
    if (token !== previousToken) {
      snapshot = undefined;
      cards.clear();
      drafts.clear();
      resetBoardChat();
      actor = '';
      readOnly = false;
      lastRoute = undefined;
      view.replaceChildren();
      projects.replaceChildren();
      refreshBoard(undefined, true);
    } else render(true);
  });
  refreshBoard();
}
// Store only the nonextractable signing key and public material in IndexedDB.
// Do not fall back to exportable keys, cookies, localStorage, or URL credentials.
const proofDomain = 'pandaemon.web.proof.v1:';
const hex = bytes => Array.from(new Uint8Array(bytes), b => b.toString(16).padStart(2, '0')).join('');
const authPost = async (name, payload) => readResponse(await webFetch(`/api/auth/${name}`, 'POST', payload));

function setHostedToken(value) {
  token = value;
  try {
    if (value) sessionStorage.setItem(hostedTokenKey, value);
    else sessionStorage.removeItem(hostedTokenKey);
  } catch { /* Session remains memory-only if storage is unavailable. */ }
}

function openDeviceDb() {
  return new Promise((resolve, reject) => {
    const request = indexedDB.open('pandaemon.web.devices', 1);
    request.onupgradeneeded = () => request.result.createObjectStore('devices');
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(new Error('Browser device storage is unavailable.'));
    request.onblocked = () => reject(new Error('Close other Pandaemon tabs, then retry.'));
  });
}

async function deviceTransaction(candidate) {
  const db = await openDeviceDb();
  try {
    return await new Promise((resolve, reject) => {
      // Read and insert in one transaction so concurrent tabs keep the same key.
      const tx = db.transaction('devices', candidate ? 'readwrite' : 'readonly');
      const store = tx.objectStore('devices');
      const read = store.get('default');
      let device;
      read.onsuccess = () => {
        device = read.result;
        if (!device && candidate) {
          store.add(candidate, 'default');
          device = candidate;
        }
      };
      tx.oncomplete = () => resolve(device);
      tx.onabort = () => reject(new Error('Browser could not save or read its device key.'));
    });
  } finally { db.close(); }
}

async function pairingDevice() {
  const existing = await deviceTransaction();
  if (existing) return existing;
  const keys = await crypto.subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, false, ['sign', 'verify']);
  const publicKey = await crypto.subtle.exportKey('raw', keys.publicKey);
  return deviceTransaction({
    id: hex(await crypto.subtle.digest('SHA-256', publicKey)),
    publicKey: hex(publicKey), privateKey: keys.privateKey,
  });
}

async function finishHosted(device, challenge) {
  if (!/^[0-9a-f]{64}$/.test(challenge?.challenge)) throw new Error('Invalid browser challenge.');
  const signature = await crypto.subtle.sign({ name: 'ECDSA', hash: 'SHA-256' }, device.privateKey,
    new TextEncoder().encode(proofDomain + challenge.challenge));
  const response = await authPost('finish', { challenge: challenge.challenge, signature: hex(signature) });
  if (!/^[0-9a-f]{64}$/.test(response?.token)) throw new Error('Invalid browser session response.');
  setHostedToken(response.token);
}

async function resumeHosted() {
  const device = await deviceTransaction();
  if (!device) throw new ApiError('Browser is not enrolled.', 401);
  await finishHosted(device, await authPost('start', { device: device.id }));
}

async function recoverHosted() {
  if (!hostedRenewal) hostedRenewal = resumeHosted().finally(() => { hostedRenewal = undefined; });
  try { await hostedRenewal; }
  catch (error) {
    // A revoked device must go back through the explicit pairing screen. Discard
    // board data from this tab rather than keeping it visible under that screen.
    if (unauthorized(error)) location.reload();
    throw error;
  }
}

async function startWeb() {
  if (!hosted || token) { boot(); return; }
  const message = live('p', 'notice', 'Checking for a remembered browser…');
  const code = el('p', '');
  const start = button('Get pairing code', begin);
  const approve = button('Show macOS approval', confirm);
  const reconnect = button('Check remembered browser', connect);
  const actions = el('p', '');
  const dialog = el('dialog', '', el('h2', '', 'Connect to Pandaemon'), message, code, actions);
  dialog.setAttribute('aria-label', 'Connect to Pandaemon');
  dialog.addEventListener('cancel', event => event.preventDefault());
  document.body.append(dialog);
  dialog.showModal();
  let pending, device;

  function controls(stage, text) {
    actions.replaceChildren(...(stage === 'ready' ? [start, ' ', reconnect] : stage === 'confirm' ? [approve] : []));
    if (stage !== 'confirm' && stage !== 'waiting') code.replaceChildren();
    message.textContent = text;
  }
  function connected() { dialog.close(); dialog.remove(); boot(); }
  async function connect() {
    pending = undefined;
    controls('busy', 'Checking for a remembered browser…');
    try { await resumeHosted(); connected(); }
    catch (error) {
      controls('ready', unauthorized(error) ? 'This browser is not enrolled. Pair it using macOS approval.' : error.message);
    }
  }
  async function begin() {
    pending = undefined;
    controls('busy', 'Preparing a browser pairing code…');
    try {
      device = await pairingDevice();
      pending = await authPost('start', { device: device.id, public_key: device.publicKey });
      if (!/^[0-9A-F]{5}-[0-9A-F]{5}$/.test(pending?.code)) throw new Error('Invalid browser pairing code.');
      code.replaceChildren(el('strong', '', pending.code));
      controls('confirm', 'Open the macOS approval dialog. Approve only if the code matches exactly.');
    } catch (error) { controls('ready', error.message); }
  }
  async function confirm() {
    if (!pending) return;
    const request = pending;
    pending = undefined;
    controls('waiting', 'Waiting for macOS approval. Deny any dialog with a different code.');
    try { await finishHosted(device, request); connected(); }
    catch (error) { controls('ready', error.message); }
  }
  await connect();
}

document.addEventListener('DOMContentLoaded', startWeb, { once: true });
