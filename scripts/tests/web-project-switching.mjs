// Run via web-project-switching.sh: real UI assets, no network or Pandaemon process.
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { openChromium } from './web-smoke-playwright.mjs';

const launch = new URL('http://127.0.0.1:1/'); // Requests are fulfilled in the browser, not sent.
const base = { revision: 1, column: 'Backlog', ordinary_content: { description: '', acceptance_checks: [] } };
const secondary = { ...base, id: 20, parent_id: null, title: 'Secondary', kind: 'implementation', total_children: 0, paused: true };
const primary = { ...base, id: 1, parent_id: null, title: 'Primary', kind: 'project' };
const request = { ...base, id: 2, parent_id: 1, title: 'Primary request' };
const review = { ...base, id: 21, parent_id: 20, title: 'Secondary review', column: 'Ideas', paused: true,
  spec_operation: { kind: 'InitialBoard', approved: false, repository_evidence: 'supplied_unverified' } };
const cards = [secondary, primary, request];
const assets = new Map(await Promise.all([['/', 'index.html', 'text/html'], ['/app.js', 'app.js', 'text/javascript'],
  ['/style.css', 'style.css', 'text/css']].map(async ([path, file, contentType]) =>
  [path, { contentType, body: await readFile(new URL(`./web/${file}`, import.meta.url)) }])));
const reads = [], writes = [], unexpected = [];
let returnedProject = 20;
const releaseAdd = Promise.withResolvers();
const result = () => ({ ok: true, repository_evidence: 'supplied_unverified', review_token: { synthetic: true },
  operation: { project_id: returnedProject, kind: 'InitialBoard', card: review,
    proposal: { spec: { source: 'secondary/spec.md', digest: 'fixture' }, repo: { repository: 'synthetic' }, rows: [] } } });
const browser = await openChromium({ chromeBinary: process.argv[2], launch, requireThat: assert.ok, onLocalRequest: async route => {
  const { pathname } = new URL(route.request().url());
  const method = route.request().method();
  if (method === 'GET') {
    if (assets.has(pathname)) return route.fulfill(assets.get(pathname));
    reads.push(pathname);
    if (pathname === '/api/board') return route.fulfill({ json: { cards, truncated: 0, total_cards: cards.length } });
    if (pathname === '/api/spec-operations/21') return route.fulfill({ json: result() });
    const card = cards.find(item => pathname === `/api/history/${item.id}`);
    if (card) return route.fulfill({ json: { card, revisions: [] } });
  } else if (method === 'POST' && pathname === '/api/spec-operations' && !cards.includes(review)) {
    writes.push(route.request().postDataJSON());
    cards.push(review);
    return route.fulfill({ json: result() });
  }
  if (method === 'POST' && pathname === '/api/cards') {
    const payload = route.request().postDataJSON();
    await releaseAdd.promise;
    cards.push({ ...base, parent_id: payload.parent, id: 3, title: payload.title });
    return route.fulfill({ json: { id: 3, revision: 1 } });
  }
  unexpected.push(`${method} ${pathname}`);
  return route.fulfill({ status: 404, json: { error: 'Unexpected fixture request' } });
} });
try {
  const page = await browser.newPage({ authenticate: false });
  const projects = page.getByRole('navigation', { name: 'Projects', exact: true });
  const primaryLink = projects.getByRole('link', { name: 'Primary', exact: true });
  const secondaryLink = projects.getByRole('link', { name: 'Secondary', exact: true });
  const board = title => page.getByRole('heading', { level: 1, name: title, exact: true }).waitFor();
  const editor = page.locator('#editor');
  const title = editor.locator('input[name=title]');
  const newRequest = page.getByRole('button', { name: 'New request', exact: true });
  await board('Primary');
  assert.equal(await primaryLink.getAttribute('href'), '#project=1');
  assert.equal(await secondaryLink.getAttribute('href'), '#project=20');
  await newRequest.click();
  await title.fill('Primary add draft');
  // Browser history/address-bar navigation can bypass the modal overlay.
  await page.evaluate(() => { location.hash = 'project=20'; });
  await board('Secondary');
  await editor.waitFor({ state: 'hidden' });
  assert.equal(await page.locator('.board-count').textContent(), '0 cards');
  assert.equal(await page.locator('.kanban .tile').count(), 0);
  await newRequest.click();
  assert.equal(await title.inputValue(), '');
  await title.fill('Secondary add draft');
  await editor.getByRole('button', { name: 'Close draft' }).click();
  await primaryLink.click();
  await newRequest.click();
  assert.equal(await title.inputValue(), 'Primary add draft');
  await editor.getByRole('button', { name: 'Close draft' }).click();
  const requestLink = page.getByRole('link', { name: 'Primary request', exact: true });
  assert.equal(await requestLink.getAttribute('href'), '#project=1&card=2');
  await requestLink.click();
  await page.getByRole('button', { name: 'Edit request' }).click();
  await title.fill('Primary edit draft');
  await page.evaluate(() => { location.hash = 'project=20&card=2'; });
  await page.getByText('This card is not on the selected board', { exact: false }).waitFor();
  await editor.waitFor({ state: 'hidden' });
  assert.equal(await page.locator('.inspector-top').count(), 0);
  await primaryLink.click();
  await requestLink.click();
  await page.getByRole('button', { name: 'Edit request' }).click();
  assert.equal(await title.inputValue(), 'Primary edit draft');
  await editor.getByRole('button', { name: 'Close draft' }).click();
  await page.evaluate(() => { location.hash = 'project=20&card=2'; });
  await page.getByText('This card is not on the selected board', { exact: false }).waitFor();
  const historyCount = reads.filter(path => path === '/api/history/2').length;
  await page.reload();
  await page.getByText('This card is not on the selected board', { exact: false }).waitFor();
  assert.equal(reads.filter(path => path === '/api/history/2').length, historyCount);
  await secondaryLink.click();
  await board('Secondary');
  const spec = page.locator('#spec-review');
  await page.getByRole('button', { name: 'New spec review' }).click();
  await spec.getByLabel('Preparing actor', { exact: false }).fill('Synthetic reviewer');
  await spec.getByLabel('Structured spec and observations', { exact: false }).fill(JSON.stringify({ project_id: 20, spec: {}, observations: {} }));
  await spec.getByRole('button', { name: 'Prepare review', exact: false }).click();
  await spec.getByText('Project #20 · Secondary · Review pending', { exact: true }).waitFor();
  assert.equal(writes.length, 1);
  assert.equal(writes[0].project_id, 20);
  await spec.getByRole('button', { name: 'Close', exact: true }).click();
  const reviewLink = page.getByRole('link', { name: 'Secondary review', exact: true });
  assert.equal(await reviewLink.getAttribute('href'), '#project=20&card=21');
  await reviewLink.click();
  await page.reload();
  await board('Secondary');
  await page.getByRole('button', { name: 'Open spec review' }).click();
  await spec.getByText('Project #20 · Secondary · Review pending', { exact: true }).waitFor();
  await spec.getByText('secondary/spec.md', { exact: true }).waitFor();
  returnedProject = 1;
  await spec.getByRole('button', { name: 'Reload stored review' }).click();
  await spec.getByText('The stored review is for a different project.', { exact: false }).waitFor();
  assert.equal(await spec.getByRole('button', { name: 'Approve this exact proposal' }).count(), 0);
  await spec.getByRole('button', { name: 'Close', exact: true }).click();
  await primaryLink.click();
  await newRequest.click();
  await title.fill('Pending primary request');
  await editor.locator('input[name=actor]').fill('Synthetic author');
  const [add] = await Promise.all([
    page.waitForRequest(req => req.method() === 'POST' && new URL(req.url()).pathname === '/api/cards'),
    editor.getByRole('button', { name: 'Create request' }).click(),
  ]);
  // The UI has started its save; pause the fixture response while switching.
  const payload = add.postDataJSON();
  assert.equal(payload.parent, 1);
  await page.evaluate(() => { location.hash = 'project=20'; });
  await board('Secondary');
  await newRequest.click();
  await title.fill('Independent secondary draft');
  releaseAdd.resolve();
  await page.locator('#status').getByText('Saved card #3', { exact: false }).waitFor();
  assert.equal(await title.inputValue(), 'Independent secondary draft');
  assert.equal(new URL(page.url()).hash, '#project=20');
  assert.equal(await page.getByRole('link', { name: 'Pending primary request' }).count(), 0);
  assert.deepEqual(unexpected, []);
  browser.checkRequests();
  console.log('PASS Chromium: two project roots, scoped links, empty project, independent drafts and project-bound spec review');
} finally {
  releaseAdd.resolve();
  await browser.close();
}
