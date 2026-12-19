// Run via web-card-actions.sh. Network is denied; every API response is synthetic.
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { openChromium } from './web-smoke-playwright.mjs';

const launch = new URL('http://127.0.0.1:1/');
const assets = new Map(await Promise.all([['/', 'index.html', 'text/html'], ['/app.js', 'app.js', 'text/javascript'],
  ['/style.css', 'style.css', 'text/css']].map(async ([path, file, contentType]) =>
  [path, { contentType, body: await readFile(new URL(`./web/${file}`, import.meta.url)) }])));
const card = (id, parent_id, title, extra = {}) => ({ id, parent_id, title, revision: 1, column: 'Ideas', pause: 'Inherit',
  ordinary_content: { description: 'A scoped description', acceptance_checks: ['One check'] }, ...extra });
const cards = new Map([
  card(1, null, 'Primary project'), card(2, 1, 'Primary Idea'), card(10, null, 'Project', { pause: 'Normal' }),
  card(20, 10, 'Draft'), card(21, 10, 'Draft'), card(22, 10, 'Protected review', { spec_operation: { kind: 'InitialBoard' } }),
  card(23, 10, 'Runtime job', { kind: 'verification' }), card(24, 10, 'Paused folder', { pause: 'Paused' }), card(25, 24, 'Nested Idea'),
  card(30, null, 'Separate project'), card(31, 30, 'Outside Idea'), card(40, 20, 'Existing child'),
].map(value => [value.id, value]));
const attempts = new Map();
const workWrites = [], moves = [], reads = [], unexpected = [];
const workState = id => {
  const { id: card_id, parent_id, title, revision, column, pause, ordinary_content } = cards.get(id);
  return { card: { id: card_id, parent_id, title, revision, column: column.toLowerCase(), pause: pause.toLowerCase(), ...ordinary_content },
    attempt: attempts.get(id) ?? null };
};
const sessions = new Map();
const chats = scope => sessions.get(scope) ?? { scope, version: 0, messages: [], proposal: null, created_id: null };
const answer = (id, extra = {}) => ({ target_id: id, revision: cards.get(id).revision, title: cards.get(id).title, ...extra });
const reached = Promise.withResolvers(), release = Promise.withResolvers();
const browser = await openChromium({ chromeBinary: process.argv[2], launch, requireThat: assert.ok, onLocalRequest: async route => {
  const request = route.request();
  const { pathname } = new URL(request.url());
  const method = request.method();
  if (method === 'GET' && assets.has(pathname)) return route.fulfill(assets.get(pathname));
  if (method === 'GET' && pathname === '/api/board') return route.fulfill({ json: { cards: [...cards.values()] } });
  const history = /^\/api\/history\/(\d+)$/.exec(pathname);
  if (method === 'GET' && cards.has(Number(history?.[1]))) return route.fulfill({ json: { card: cards.get(Number(history[1])) } });
  const action = /^\/api\/cards\/(\d+)\/(work|move)$/.exec(pathname);
  if (action && cards.has(Number(action[1]))) {
    const id = Number(action[1]);
    const value = cards.get(id);
    if (method === 'GET' && action[2] === 'work') { reads.push(id); return route.fulfill({ json: workState(id) }); }
    const payload = request.postDataJSON();
    if (method === 'POST' && action[2] === 'move') {
      moves.push({ id, ...payload });
      if (value.revision !== payload.revision) return route.fulfill({ status: 409, json: { error: 'Stale revision' } });
      cards.set(id, { ...value, revision: value.revision + 1, column: payload.column });
      return route.fulfill({ json: workState(id) });
    }
    if (method === 'POST' && action[2] === 'work') {
      workWrites.push({ id, ...payload });
      if (value.revision !== payload.revision) return route.fulfill({ status: 409, json: { error: 'Stale revision' } });
      if (id === 31) return route.abort('connectionreset');
      if (id === 20) {
        reached.resolve();
        await release.promise;
        cards.set(id, { ...value, revision: value.revision + 2, column: 'Blocked' });
        cards.set(41, card(41, id, 'New Idea'));
        attempts.set(id, { id: 8, card_id: id, base_revision: value.revision, reserved_revision: value.revision + 1,
          expires_at: 100, status: 'finished', summary: '<img src="/unexpected"> Needs a decision.', children: [41], blocked: true });
        return route.fulfill({ json: workState(id) });
      }
    }
  }
  const chat = /^\/api\/chat\/(\d+)$/.exec(pathname);
  if (chat) {
    const scope = Number(chat[1]);
    const session = chats(scope);
    if (method === 'GET') return route.fulfill({ json: session });
    if (method === 'POST') {
      const { message, version } = request.postDataJSON();
      assert.equal(version, session.version);
      const targets = { outside: answer(31), stale: answer(20, { revision: 1 }), changed: answer(20, { title: 'Wrong title' }),
        nonidea: answer(20), exact: answer(21), child: answer(40), spec: answer(22) };
      const next = { ...session, version: version + 1,
        messages: [...session.messages, { role: 'user', text: message }, { role: 'assistant', text: `Response for ${message}` }] };
      sessions.set(scope, next);
      return route.fulfill({ json: { ...next, work_target: targets[message] } });
    }
  }
  unexpected.push(`${method} ${pathname}`);
  return route.fulfill({ status: 404, json: {} });
} });
try {
  const page = await browser.newPage({ routeHash: '#project=10', authenticate: false });
  const tile = id => page.locator(`.tile:has([data-card="${id}"])`);
  const dialog = page.getByRole('dialog');
  const menu = id => tile(id).locator('summary');
  const start = id => tile(id).getByRole('button', { name: 'Start Work', exact: true });
  const approve = dialog.getByRole('button', { name: 'Approve and Start Work' });
  const override = dialog.getByRole('checkbox', { name: /Allow this single Astra run/ });
  const confirmMove = dialog.getByRole('button', { name: 'Confirm move' });
  const close = () => dialog.getByRole('button', { name: /^(Close|Cancel)$/ }).click();
  const change = async hash => { await page.evaluate(value => { location.hash = value; }, hash); };
  await tile(20).waitFor();
  assert.deepEqual(reads, [], 'No work status is fetched merely for showing the board');
  for (const id of [22, 23]) {
    assert.equal(await menu(id).count(), 0);
    assert.equal(await start(id).count(), 0);
    assert.equal(await tile(id).getAttribute('draggable'), null);
  }

  await menu(20).press('Enter');
  assert.deepEqual(await tile(20).locator('.move-choices button').allTextContents(), ['Backlog', 'Ready', 'Blocked']);
  await page.keyboard.press('Escape');
  assert.equal(await tile(20).locator('details[open]').count(), 0);
  await menu(20).press('Space');
  await tile(20).getByRole('button', { name: 'Ready', exact: true }).press('Enter');
  await dialog.getByText('Ideas → Ready').waitFor();
  assert.equal(await confirmMove.isDisabled(), true);
  await dialog.getByRole('textbox', { name: /^Actor/ }).fill('Sera');
  await confirmMove.press('Enter');
  await page.locator('.lane-ready').getByRole('link', { name: 'Draft', exact: true }).waitFor();
  assert.deepEqual(moves, [{ id: 20, revision: 1, actor: 'Sera', column: 'ready' }]);
  await dialog.waitFor({ state: 'hidden' });
  await page.locator('a[data-card="20"]:focus').waitFor();
  assert.equal(await start(20).count(), 0);

  // Real Chromium pointer drag; an invalid target must not open a move dialog.
  const drag = selector => tile(20).dragTo(page.locator(selector), { sourcePosition: { x: 8, y: 10 }, targetPosition: { x: 20, y: 40 } });
  await drag('.lane-done');
  assert.equal(await dialog.count(), 0);
  await drag('.lane-ideas');
  await dialog.getByText('Ready → Ideas').waitFor();
  await confirmMove.click();
  await start(20).waitFor();
  await dialog.waitFor({ state: 'hidden' });
  assert.deepEqual(moves[1], { id: 20, revision: 2, actor: 'Sera', column: 'ideas' });

  // GET on review prevents approving a stale snapshot. No work runs on a GET or escape.
  cards.set(10, { ...cards.get(10), pause: 'Paused' });
  cards.set(20, { ...cards.get(20), revision: 4 });
  await start(20).click();
  await dialog.getByText(/card changed or is no longer in scope/i).waitFor();
  assert.equal(await approve.count(), 0);
  await close();
  await page.getByRole('button', { name: 'Refresh board' }).click();
  await page.getByText('Board refreshed.', { exact: true }).waitFor();
  await menu(20).press('Enter');
  assert.deepEqual(await tile(20).locator('.move-choices button').allTextContents(), ['Backlog', 'Blocked']);
  await page.keyboard.press('Escape');

  const panel = page.locator('#board-chat');
  const review = panel.getByRole('button', { name: 'Review Start Work' });
  const chat = async message => {
    await panel.getByRole('textbox', { name: /^Message/ }).fill(message);
    await panel.getByRole('button', { name: 'Send message' }).click();
    await panel.getByText(`Response for ${message}`, { exact: true }).waitFor();
  };
  await page.getByRole('button', { name: 'Chat with board agent' }).click();
  for (const message of ['outside', 'stale', 'changed', 'spec']) {
    await chat(message);
    assert.equal(await review.count(), 0);
  }
  await chat('exact');
  await review.waitFor();
  await panel.getByText('#21 · Draft · Revision 1', { exact: true }).waitFor();
  assert.deepEqual(workWrites, []);
  await review.click();
  await dialog.getByText('Card #21 · Revision 1', { exact: true }).waitFor();
  await override.waitFor();
  await page.keyboard.press('Escape');
  await dialog.waitFor({ state: 'hidden' });
  await panel.locator('.chat-work-review:focus').waitFor();
  await panel.getByRole('button', { name: 'Refresh conversation' }).click();
  await panel.getByRole('button', { name: 'Send message' }).waitFor();
  assert.equal(await review.count(), 0);

  await change('#project=10&card=20');
  await page.getByRole('button', { name: 'Chat with card agent' }).click();
  await chat('child');
  await review.click();
  await dialog.getByText('Card #40 · Revision 1', { exact: true }).waitFor();
  await override.waitFor();
  await close();
  await page.locator('.inspector').getByRole('button', { name: 'Start Work', exact: true }).click();
  await dialog.getByText(/one Astra run.*up to 12 child Ideas.*does not launch repository workers/).waitFor();
  await dialog.getByText('A scoped description', { exact: true }).waitFor();
  assert.equal(await approve.isDisabled(), true);
  await override.check();
  await approve.click();
  await reached.promise;
  await dialog.getByText('Astra is working…').waitFor();
  assert.equal(await approve.count(), 0);
  await page.keyboard.press('Escape');
  assert.equal(await dialog.isVisible(), true);
  release.resolve();
  await dialog.getByText('Run finished · Blocked', { exact: true }).waitFor();
  assert.equal(await dialog.locator('img').count(), 0);
  await dialog.getByText('<img src="/unexpected"> Needs a decision.', { exact: true }).waitFor();
  assert.deepEqual(workWrites, [{ id: 20, revision: 4, actor: 'Sera', allow_paused: true }]);
  await close();
  await page.locator('.inspector').getByRole('button', { name: 'View work result' }).click();
  await dialog.getByRole('link', { name: 'New Idea (#41)' }).click();
  await page.locator('.inspector').getByRole('heading', { name: 'New Idea' }).waitFor();
  assert.equal(await dialog.count(), 0);

  await change('#project=24');
  await start(25).click();
  await dialog.getByText(/cannot override a nested pause/).waitFor();
  assert.equal(await approve.count(), 0);
  await close();
  await menu(25).click();
  await tile(25).getByRole('button', { name: 'Backlog' }).click();
  cards.set(25, { ...cards.get(25), revision: 2 });
  await confirmMove.click();
  await dialog.getByText(/stale revision.*not retried/i).waitFor();
  assert.equal(await confirmMove.count(), 0);
  assert.deepEqual(moves[2], { id: 25, revision: 1, actor: 'Sera', column: 'backlog' });
  assert.equal(moves.length, 3);
  await close();
  await change('#project=1');
  await tile(2).waitFor();
  assert.equal(await start(2).count(), 0);
  assert.equal(await menu(2).count(), 0);
  await change('#project=all');
  await tile(1).waitFor();
  assert.equal(await start(10).count(), 0);
  assert.equal(await menu(10).count(), 0);

  await change('#project=30');
  await start(31).click();
  await approve.waitFor();
  assert.equal(await override.count(), 0);
  await approve.click();
  await dialog.getByText(/outcome is unknown.*not retried/i).waitFor();
  await dialog.getByRole('button', { name: 'Recheck work status' }).click();
  await dialog.getByText('No work result yet.').waitFor();
  assert.equal(await approve.count(), 0);
  await close();
  await start(31).click();
  await dialog.getByText(/will not resubmit/).waitFor();
  assert.equal(await approve.count(), 0);
  assert.deepEqual(workWrites[1], { id: 31, revision: 1, actor: 'Sera', allow_paused: false });
  assert.equal(workWrites.length, 2);
  assert.deepEqual(unexpected, []);
  console.log('Synthetic Chromium card actions passed');
} finally { await browser.close(); }
