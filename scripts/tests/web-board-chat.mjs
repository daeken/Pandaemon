// Run via web-board-chat.sh. All HTTP, including the chat API, is synthetic.
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { openChromium } from './web-smoke-playwright.mjs';

const launch = new URL('http://127.0.0.1:1/');
const assets = new Map(await Promise.all([['/', 'index.html', 'text/html'], ['/app.js', 'app.js', 'text/javascript'],
  ['/style.css', 'style.css', 'text/css']].map(async ([path, file, contentType]) =>
  [path, { contentType, body: await readFile(new URL(`./web/${file}`, import.meta.url)) }])));
const card = (id, parent_id, title, extra = {}) => ({ id, parent_id, title, revision: 1, column: 'Ideas',
  ordinary_content: { description: '', acceptance_checks: [] }, ...extra });
const cards = [];
const readChats = [], posts = [], unexpected = [];
const sessions = new Map();
const get = scope => sessions.get(scope) ?? { scope, version: 0, messages: [], proposal: null, created_id: null };
const literal = '<img src="/not-an-asset" alt="markup"> **plain** [no link](https://example.invalid)';
const confirmStarted = Promise.withResolvers(), releaseConfirm = Promise.withResolvers();
const browser = await openChromium({ chromeBinary: process.argv[2], launch, requireThat: assert.ok, onLocalRequest: async route => {
  const request = route.request();
  const { pathname } = new URL(request.url());
  const method = request.method();
  if (method === 'GET' && assets.has(pathname)) return route.fulfill(assets.get(pathname));
  if (method === 'GET' && pathname === '/api/board') return route.fulfill({ json: { cards, truncated: 0 } });
  const historic = cards.find(entry => pathname === `/api/history/${entry.id}`);
  if (method === 'GET' && historic) return route.fulfill({ json: { card: historic, revisions: [] } });
  const chat = /^\/api\/chat\/(0|10|20|22)(\/confirm)?$/.exec(pathname);
  if (chat) {
    const scope = Number(chat[1]);
    const session = get(scope);
    if (method === 'GET' && !chat[2]) { readChats.push(scope); return route.fulfill({ json: session }); }
    if (method === 'POST') {
      const payload = request.postDataJSON();
      posts.push({ pathname, payload });
      if (payload.version !== session.version) return route.fulfill({ status: 409, json: {} });
      if (chat[2] && session.proposal) {
        if (scope === 20) {
          confirmStarted.resolve();
          await releaseConfirm.promise;
          return route.abort('connectionreset'); // The client cannot know whether this wrote anything.
        }
        const created_id = scope === 0 ? 10 : 21;
        cards.push(card(created_id, scope || null, session.proposal.title, { paused: scope === 0 }));
        if (scope === 0) cards.push(card(20, 10, 'Plan'), card(22, 10, 'Spec review', { spec_operation: { kind: 'InitialBoard' } }));
        sessions.set(scope, { ...session, version: session.version + 1, proposal: null, created_id });
      } else if (!chat[2]) {
        const messages = [...session.messages, { role: 'user', text: payload.message }, { role: 'assistant', text: literal }];
        const proposal = scope === 22 ? null : { kind: scope === 0 ? 'project' : 'idea', title: scope === 0 ? `Project ${payload.message}` : 'Child proposal',
          description: literal, acceptance_checks: ['First check', literal] };
        sessions.set(scope, { ...session, version: session.version + 1, messages, proposal, created_id: null });
      } else { unexpected.push(`${method} ${pathname}`); return route.fulfill({ status: 400, json: {} }); }
      return route.fulfill({ json: get(scope) });
    }
  }
  unexpected.push(`${method} ${pathname}`);
  return route.fulfill({ status: 404, json: {} });
} });
try {
  const page = await browser.newPage({ routeHash: '#project=all', authenticate: false });
  const panel = page.locator('#board-chat');
  const open = name => page.getByRole('button', { name: `Chat with ${name} agent`, exact: true }).click();
  const message = panel.getByRole('textbox', { name: /^Message/ });
  const actor = panel.getByRole('textbox', { name: /^Confirming actor/ });
  const send = panel.getByRole('button', { name: 'Send message' });
  const refresh = panel.getByRole('button', { name: 'Refresh conversation' });
  const confirmProject = panel.getByRole('button', { name: 'Confirm and create paused project' });
  const confirmIdea = panel.getByRole('button', { name: 'Confirm and add Idea' });
  const change = async hash => { await page.evaluate(value => { location.hash = value; }, hash); };
  await page.getByText('No cards are available yet.').waitFor();
  assert.deepEqual(readChats, []);
  await open('top-level');
  await panel.getByText(/titles and IDs with OpenAI/).waitFor();
  await message.fill('💚'.repeat(2049));
  await panel.getByText(/8192-byte limit/).waitFor();
  assert.equal(await send.isDisabled(), true);
  await message.fill('old');
  await send.click();
  await panel.getByRole('heading', { name: 'Project old' }).waitFor();
  await message.fill('new');
  await send.click();
  await panel.getByRole('heading', { name: 'Project new' }).waitFor();
  assert.equal(await panel.getByRole('heading', { name: 'Project old' }).count(), 0);
  assert.equal(posts.length, 2, 'The proposal must not write a board item before confirmation');
  assert.equal(await panel.locator('img, a, strong:has-text("plain")').count(), 0);
  assert.equal(await panel.getByText(literal, { exact: true }).count(), 4);
  await actor.fill('💚'.repeat(33));
  await panel.getByText(/128-byte limit/).waitFor();
  assert.equal(await confirmProject.isDisabled(), true);
  await actor.fill('Reviewer');
  await confirmProject.click();
  assert.deepEqual(posts.slice(0, 3), [
    { pathname: '/api/chat/0', payload: { message: 'old', version: 0 } },
    { pathname: '/api/chat/0', payload: { message: 'new', version: 1 } },
    { pathname: '/api/chat/0/confirm', payload: { version: 2, actor: 'Reviewer' } },
  ]);
  const result = panel.getByRole('link', { name: 'Open paused project #10' });
  assert.equal(await result.getAttribute('href'), '#project=10');
  await result.click();
  await page.getByRole('heading', { name: 'Project new', level: 1 }).waitFor();
  await panel.waitFor({ state: 'hidden' });
  await open('board');
  await panel.getByText(/immediate child summaries with OpenAI/).waitFor();
  await message.fill('Board draft');
  await page.getByRole('link', { name: 'Plan', exact: true }).click();
  await open('card');
  await panel.getByRole('heading', { name: 'Agent chat · Card: Plan (#20)' }).waitFor();
  await message.waitFor();
  assert.equal(await message.inputValue(), '');
  await message.fill('Create a child');
  await send.click();
  await panel.getByRole('heading', { name: 'Review proposed child Idea' }).waitFor();
  await actor.fill('Scope reviewer');
  await confirmIdea.click();
  await confirmStarted.promise;
  await panel.getByText('Confirming proposal…').waitFor();
  await change('project=10');
  await open('board');
  assert.equal(await message.inputValue(), 'Board draft');
  await message.fill('Board child');
  await send.click();
  await panel.getByRole('heading', { name: 'Review proposed child Idea' }).waitFor();
  releaseConfirm.resolve();
  assert.equal(await panel.getByText(/outcome is unknown/).count(), 0);
  await actor.fill('Board reviewer');
  await confirmIdea.click();
  const idea = panel.getByRole('link', { name: 'Open Idea #21' });
  assert.equal(await idea.getAttribute('href'), '#project=10&card=21');
  await idea.click();
  await page.getByRole('heading', { name: 'Child proposal', exact: true }).waitFor();
  await change('project=10&card=20');
  await open('card');
  await panel.getByText(/outcome is unknown/).waitFor();
  await refresh.click();
  await panel.getByText(/still unverified/).waitFor();
  assert.equal(await confirmIdea.isDisabled(), true);
  assert.equal(posts.filter(post => post.pathname === '/api/chat/20/confirm').length, 1);
  await change('project=10&card=22');
  await open('card');
  await panel.getByText(/Spec-operation chats are discussion only/).waitFor();
  await message.fill('Discuss the review');
  await send.click();
  await panel.getByText(literal, { exact: true }).waitFor();
  assert.equal(await confirmIdea.count(), 0);
  // Conversation and receipt are provided by the server, not browser storage.
  await change('project=all');
  await page.reload();
  await open('top-level');
  await panel.getByRole('link', { name: 'Open paused project #10' }).waitFor();
  assert.equal(await panel.getByText('new', { exact: true }).count(), 1);
  assert.deepEqual(unexpected, []);
  assert.deepEqual([...new Set(readChats)], [0, 10, 20, 22]);
  browser.checkRequests();
  console.log('Offline board chat: scope, plain text, checked previews, receipts, and navigation isolation verified.');
} finally {
  releaseConfirm.resolve();
  await browser.close();
}
