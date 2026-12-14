// Run via web-smoke.sh, not directly; the wrapper establishes process isolation.
import { spawn, execFile } from 'node:child_process';
import { createInterface } from 'node:readline';
import { createHash } from 'node:crypto';
import { createReadStream } from 'node:fs';
import { join } from 'node:path';
import { promisify } from 'node:util';
import { setTimeout as sleep } from 'node:timers/promises';
import { Chrome, SmokeError } from './web-smoke-chrome.mjs';

const [, , root, chromeBinary, mode, xctest, testBundle] = process.argv;
const home = join(root, 'board');
const bin = name => join(root, 'bin', name);
const run = promisify(execFile);
const actor = 'web-smoke/browser';
const editedActor = 'web-smoke/browser-edited';
const competingActor = 'web-smoke/cli';
const project = 'Disposable browser smoke';
let stage = 'startup';
let interrupted = false;
let supervisor, web, chrome;

function requireThat(ok, label) {
  if (!ok) throw new SmokeError(label); // Only call with a fixed, credential-free label.
}
async function until(label, test, limitMs = 12_000) {
  const deadline = Date.now() + limitMs;
  do {
    requireThat(!interrupted, 'Interrupted');
    const result = await test();
    if (result) return result;
    await sleep(70);
  } while (Date.now() < deadline);
  throw new SmokeError(`Timed out waiting for ${label}`);
}
async function cliOutput(action, ...args) {
  try {
    const { stdout } = await run(bin('panda'), ['--home', home, action, ...args.map(String)], {
      timeout: 12_000, maxBuffer: 2 * 1024 * 1024,
    });
    return stdout;
  } catch { throw new SmokeError(`Private CLI command failed: ${action}`); }
}
async function cli(action, ...args) {
  const output = await cliOutput(action, ...args);
  try { return JSON.parse(output); }
  catch { throw new SmokeError(`Invalid CLI reply: ${action}`); }
}
function start(name, args, stdout = 'ignore') {
  const child = spawn(bin(name), args, { detached: true, stdio: ['ignore', stdout, 'ignore'] });
  child.on('error', () => {}); // Readiness reports a sanitized failure.
  return child;
}
async function stop(child) {
  if (!child?.pid || child.exitCode !== null || child.signalCode !== null) return;
  const exited = new Promise(resolve => child.once('exit', resolve));
  child.kill('SIGTERM');
  const ended = await Promise.race([exited.then(() => true), sleep(2_000, false, { ref: false })]);
  if (!ended) {
    try { process.kill(-child.pid, 'SIGKILL'); } catch (error) { if (error.code !== 'ESRCH') throw error; }
    await exited;
  }
}
async function setup() {
  supervisor = start('panda-supervisor', ['--home', home, '--readiness-ms', '8000', '--probe-ms', '250', '--trial-ms', '12000']);
  await until('private supervisor', async () => (await cli('status')).supervisor_running);
  const hash = createHash('sha256');
  for await (const data of createReadStream(bin('panda-server'))) hash.update(data);
  // The real CLI imports a server only into this temporary supervisor's release store.
  const release = await cli('deploy', bin('panda-server'), '--id', 'browser-smoke', '--source', '0'.repeat(40), '--sha256', hash.digest('hex'));
  await until('private server confirmation', async () => {
    const status = await cli('status');
    return status.phase === 'running' && status.confirmed?.sha256 === release.release.sha256;
  }, 30_000);
  const initial = await cli('show');
  const paused = await cli('edit', '--revision', initial.revision, '--title', project, '--paused', 'true', '--actor', competingActor);
  requireThat(paused.id === 1 && paused.pause === 'Paused', 'Expected an explicitly paused disposable project');
  const child = await cli('add', 1, '--title', 'Seed idea', '--column', 'ideas', '--actor', competingActor);
  const nested = await cli('add', child.id, '--title', 'Nested fixture', '--column', 'backlog', '--actor', competingActor);
  return { child, nested };
}
async function launchLink() {
  web = start('panda', ['--home', home, 'web'], 'pipe');
  const lines = createInterface({ input: web.stdout, crlfDelay: Infinity });
  let first;
  lines.once('line', line => { first = line; });
  try {
    await until('private web startup line', () => {
      requireThat(web.exitCode === null && web.signalCode === null, 'Private panda web exited');
      return first !== undefined;
    });
    requireThat(/^http:\/\/127\.0\.0\.1:[1-9][0-9]{0,4}\/#token=[a-f0-9]{64}$/.test(first), 'Unexpected private panda web launch format');
    return new URL(first);
  } finally { lines.close(); }
}

// Stable HTML names/semantics and card IDs, not style or screenshot positions.
const titleField = 'dialog input[name="title"]';
const actorField = 'dialog input[name="actor"]';
const descriptionField = 'dialog textarea[name="description"]';
const checkField = n => `dialog textarea[name="check-${n}"]`;
const submit = 'dialog button[type="submit"]';
const fieldNames = new Map([[titleField, 'Title'], [actorField, /^Actor\b/], [descriptionField, /^Description\b/],
  [checkField(1), 'Check 1'], [checkField(2), 'Check 2']]);
const detailTitle = '#detail-title';
const tile = id => `a[data-card="${id}"]`;
const probe = '<b data-web-smoke-probe>literal & "quoted"</b>';
const added = { title: `Initial ${probe}`, description: `Description line one\n${probe}`, checks: [`Check ${probe}`, 'Check two'] };
const edited = { title: `Updated ${probe}`, description: `Updated line one\n${probe}\nLine three`, checks: ['Check two', `Revised ${probe}`] };
const winner = { title: 'Concurrent CLI winner', description: `Concurrent edit\n${probe}` };
const staleDraft = 'Browser draft made before the concurrent edit';
const sameList = (left, right) => JSON.stringify(left) === JSON.stringify(right);

async function preflightBridge(origin) {
  try {
    const response = await fetch(`${origin}/style.css`, { redirect: 'error', signal: AbortSignal.timeout(3_000) });
    const body = await response.text();
    requireThat(response.ok && response.headers.get('content-type')?.startsWith('text/css') && body.length > 0,
      'Unexpected response from private HTTP bridge');
  } catch {
    throw new SmokeError('Private HTTP bridge did not serve the unauthenticated stylesheet within three seconds');
  }
}
async function warmTab(origin) {
  stage = 'Chrome unauthenticated same-origin preflight (HTTP bridge ready)';
  const target = await chrome.tab(origin);
  await target.navigate(`${origin}/style.css`);
  await until('Chrome public stylesheet HTTP 200', () => target.statuses.includes(200));
  target.checkRequests();
  await target.restrictRequests();
  return target;
}

async function openCdpTab(launch) {
  const tab = await warmTab(launch.origin);
  await tab.navigate(launch.href);
  return { ...tab, click: (selector, name, _role, cdpText = name) => tab.click(selector, cdpText) };
}

async function exerciseChromium(launch, fixtures) {
  const { openChromium } = await import('./web-smoke-playwright.mjs');
  const browser = await openChromium({ chromeBinary, launch, requireThat });
  try {
    async function openTab() {
      const page = await browser.newPage();
      const statuses = [];
      page.on('response', response => {
        const url = new URL(response.url());
        if (url.origin === launch.origin && /^\/api\/cards\/\d+$/.test(url.pathname) && response.request().method() === 'PATCH') {
          statuses.push(response.status());
        }
      });
      return {
        statuses,
        evaluate: (fn, arg) => page.evaluate(fn, arg),
        click: (selector, name, role) => (role
          ? page.getByRole(role, { name, exact: true }).and(page.locator(selector))
          : page.locator(selector).filter({ hasText: name })).click(),
        fill: (selector, value) => page.getByRole('dialog').getByRole('textbox', { name: fieldNames.get(selector), exact: true }).fill(value),
        reload: () => page.reload(),
        checkRequests: browser.checkRequests,
      };
    }
    await exercise(launch, fixtures, openTab, 'Playwright Chromium');
    stage = 'browser credential and deep-link isolation';
    const routeHash = `#project=${fixtures.child.id}&card=${fixtures.nested.id}`;
    const independent = await browser.newPage({ routeHash, authenticate: false });
    try {
      await independent.getByText(/This session is not authorized/).waitFor();
      requireThat(await independent.evaluate(() =>
        !document.querySelector('#detail-title, .history-group') &&
        !sessionStorage.getItem('pandaemon.web.token') && !localStorage.getItem('pandaemon.web.token')),
      'An independent tab obtained board history or a credential without the launch link');
      // Authorize the same deep link locally, then verify only the route survives.
      await independent.evaluate(hash => { location.hash += `&${hash.slice(1)}`; }, launch.hash);
      await independent.getByRole('heading', { name: 'Nested fixture', exact: true }).waitFor();
      await independent.getByRole('button', { name: 'Refresh history', exact: true }).waitFor();
      requireThat(await independent.evaluate(hash => location.hash === hash && !location.search &&
        Boolean(sessionStorage.getItem('pandaemon.web.token')) && !localStorage.getItem('pandaemon.web.token'), routeHash),
      'Launch credential was not stripped from the deep link and confined to session storage');
      browser.checkRequests();
      console.log('PASS fresh no-opener tab: no board history without bearer; authenticated deep link strips launch fragment');
    } finally {
      await independent.close();
    }
    stage = 'Playwright Chromium cleanup';
  } finally {
    await browser.close();
  }
}

async function exerciseMacParity(launch, { child, nested }) {
  stage = 'Mac Store and authenticated HTTP parity';
  await new Promise((resolve, reject) => {
    const test = execFile(xctest, ['-XCTest',
      'PandaemonMacTests.WebBoardParityTests/testSameNestedBoardThroughStoreAndAuthenticatedWeb',
      join(root, testBundle)], {
      timeout: 75_000, killSignal: 'SIGKILL', maxBuffer: 512 * 1024,
      env: { ...process.env, PANDAEMON_MAC_WEB_PARITY: '1', PANDAEMON_HOME: home,
        PANDAEMON_CLI: bin('panda'), PANDAEMON_PARITY_PARENT: String(child.id),
        PANDAEMON_PARITY_CARD: String(nested.id) },
    }, (error, stdout, stderr) => {
      // Report only fixed phase names, source line numbers and exit status, never test or HTTP output.
      const output = `${stdout}\n${stderr}`;
      const phases = [...output.matchAll(/^PARITY ([a-z-]{1,32})$/gm)].map(match => match[1]);
      const lines = [...output.matchAll(/WebBoardParityTests\.swift:(\d{1,4}): error:/g)].map(match => Number(match[1]));
      if (error || phases.at(-1) !== 'complete') {
        const exit = typeof error?.code === 'number' ? error.code : error?.signal ?? 'unknown';
        reject(new SmokeError(`XCTest failed (exit ${exit}, phase ${phases.at(-1) ?? 'startup'}, source lines ${lines.join(',') || 'none'})`));
      } else resolve();
    });
    test.stdin.on('error', () => {}); // The sanitized XCTest result handles early exit.
    test.stdin.end(`${launch.href}\n`);
  });
  console.log('PASS production Mac Store and web API: nested board, status, exact history, both writers and stale rejection');

  stage = 'Playwright readback of Mac-edited nested card';
  const { openChromium } = await import('./web-smoke-playwright.mjs');
  const browser = await openChromium({ chromeBinary, launch, requireThat });
  try {
    const page = await browser.newPage();
    await page.getByRole('heading', { name: project, exact: true }).waitFor();
    stage = 'Playwright root project status';
    await page.getByRole('link', { name: 'Project details', exact: true }).click();
    await page.locator('.detail-meta').getByText('Priority: Paused', { exact: true }).waitFor();
    stage = 'Playwright nested lane and link';
    await page.getByRole('link', { name: 'Open child board for Seed idea', exact: true }).click();
    await page.getByRole('heading', { name: 'Seed idea', exact: true }).waitFor();
    const card = page.locator(`.lane-backlog ${tile(nested.id)}`);
    const hash = `#project=${child.id}&card=${nested.id}`;
    requireThat(await card.getAttribute('href') === hash, 'Unexpected stable nested card route');
    await card.and(page.getByRole('link', { name: 'Parity final title', exact: true })).click();
    await page.getByRole('heading', { name: 'Parity final title', exact: true }).waitFor();
    stage = 'Playwright nested link reload';
    await page.reload();
    await page.getByRole('heading', { name: 'Parity final title', exact: true }).waitFor();
    requireThat(page.url() === `${launch.origin}/${hash}`, 'Reload changed the stable nested card route');
    stage = 'Playwright nested breadcrumb';
    await page.locator('.crumbs').getByRole('link', { name: project, exact: true }).waitFor();
    stage = 'Playwright nested status and content';
    const detail = page.locator('.inspector');
    const labels = await detail.locator('.detail-meta .pill').allTextContents();
    requireThat(sameList(labels, ['Backlog', 'Priority: Paused', 'Revision 5']), 'Unexpected nested detail status or revision');
    const prose = await detail.evaluate(panel => [...panel.children].filter(node => node.matches('p.prose')).map(node => node.textContent));
    requireThat(prose.includes('Mac retained draft\n <literal> '), 'Browser did not render exact saved Mac prose');
    requireThat(sameList(await detail.locator('.acceptance > li').allTextContents(), ['Web winner']), 'Browser did not render the preserved web check');
    stage = 'Playwright nested history';
    await detail.locator('.history summary').filter({ hasText: /^Revisions \(5\)$/ }).click();
    const revisionTitles = await detail.locator('.history details[open] .history-title').allTextContents();
    requireThat(sameList(revisionTitles, [
      'Revision 5 · Parity final title · Sera · Backlog',
      'Revision 4 · Parity final title · parity/web · Backlog',
      'Revision 3 · Parity web title · Sera · Backlog',
      'Revision 2 · Parity web title · parity/web · Backlog',
      'Revision 1 · Nested fixture · web-smoke/cli · Backlog',
    ]), 'Browser did not render the same revision history in newest-first order');
    browser.checkRequests();
  } finally { await browser.close(); }
  console.log('PASS same-server Chromium readback: stable nested link and reload, status, final content and revision attribution');
}

async function exercise(launch, { child, nested }, openTab, version) {
  const tab = await openTab();
  const waitText = (selector, value, label) => until(label, () => tab.evaluate(([s, v]) => document.querySelector(s)?.textContent === v, [selector, value]));
  const visible = selector => tab.evaluate(s => Boolean(document.querySelector(s)?.getClientRects().length), selector);
  const action = (scope, text, role = 'button') => tab.click(`${scope} ${role === 'link' ? 'a' : 'button'}`, text, role);
  const save = name => tab.click(submit, name, 'button');
  const link = (selector, name) => tab.click(selector, name, 'link');
  const href = selector => tab.evaluate(s => document.querySelector(s)?.href, selector);
  const actorMatches = (target, value) => target.evaluate(([selector, expected]) => {
    const input = document.querySelector(selector);
    return input?.value === expected && !input.matches(':disabled') && !input.readOnly;
  }, [actorField, value]);
  const cardState = async id => (await cli('history', id)).card;
  const matchesFields = (row, fields) => row.title === fields.title && row.ordinary_content?.description === fields.description && sameList(row.ordinary_content?.acceptance_checks, fields.checks);
  async function checkDetail(fields) {
    await waitText(detailTitle, fields.title, 'card detail title');
    const matches = await tab.evaluate(({ title, description, checks }) => {
      const panel = document.querySelector('.inspector');
      const actual = [...panel.querySelectorAll('.acceptance > li')].map(node => node.textContent);
      return panel.querySelector('#detail-title').textContent === title &&
        [...panel.children].some(node => node.matches('p.prose') && node.textContent === description) &&
        JSON.stringify(actual) === JSON.stringify(checks) && !document.querySelector('[data-web-smoke-probe]');
    }, fields);
    requireThat(matches, 'Card text was changed, rendered as markup, or checks were not ordered');
  }
  const safeLocation = async (target = tab) => {
    const safe = await target.evaluate(secret => !location.href.includes(secret) &&
      ![...document.links].some(a => a.href.includes(secret)), launch.hash.slice('#token='.length));
    requireThat(safe, 'Launch credential remained in the address or a rendered link');
  };

  stage = 'project, column, nested navigation';
  await waitText('#view h1', project, 'initial board');
  await safeLocation();
  await link('#projects a[href="#project=all"]', 'Top level');
  await waitText('#view h1', 'Top level', 'top level');
  await link('#projects a[href="#project=1"]', project);
  await waitText('#view h1', project, 'project selection');
  requireThat(await visible(`.lane-ideas ${tile(child.id)}`) && await visible('.lane-backlog'), 'Ideas and Backlog columns did not render');
  const childLink = `a.child-link[href="#project=${child.id}"]`;
  requireThat(await href(childLink) === `${launch.origin}/#project=${child.id}`, 'Child board link does not encode the stable project ID');
  await tab.click(childLink, 'Open child board for Seed idea', 'link', 'Open child board →');
  await waitText('#view h1', 'Seed idea', 'nested board');
  requireThat(await visible(`.lane-backlog ${tile(nested.id)}`), 'Nested card is missing from its parent Backlog');
  const nestedLink = `${launch.origin}/#project=${child.id}&card=${nested.id}`;
  requireThat(await href(tile(nested.id)) === nestedLink, 'Nested link does not encode its project and card IDs');
  await link(tile(nested.id), 'Nested fixture');
  await waitText(detailTitle, 'Nested fixture', 'nested card detail');
  await tab.reload();
  await waitText(detailTitle, 'Nested fixture', 'nested card detail after reload');
  requireThat(await tab.evaluate(url => location.href === url, nestedLink), 'Reload changed the nested card link');
  await link('.crumbs a[href="#project=1"]', project);
  await waitText('#view h1', project, 'project breadcrumb');
  console.log(`PASS ${version}: project/column/nested navigation`);

  stage = 'browser add';
  await action('.board-header .board-tools', 'New request');
  requireThat(await actorMatches(tab, ''), 'Fresh session Actor must start blank and editable');
  await tab.fill(titleField, added.title);
  await tab.fill(actorField, actor);
  await tab.fill(descriptionField, added.description);
  await action('#editor .checks', 'Add check');
  await tab.fill(checkField(1), added.checks[0]);
  await action('#editor .checks', 'Add check');
  await tab.fill(checkField(2), added.checks[1]);
  await save('Create request');
  await checkDetail(added);
  const row = (await cli('board')).cards.find(card => card.title === added.title);
  requireThat(row?.parent_id === 1 && row.column === 'Backlog' && matchesFields(row, added), 'CLI board did not return the browser-created card');
  console.log('PASS browser add: title, multiline description, ordered checks, literal text and CLI board');

  stage = 'stable card link and full reload';
  await action('.inspector-top', 'Close details', 'link');
  await until('closed details', async () => !await visible(detailTitle));
  const stableLink = await href(tile(row.id));
  requireThat(stableLink === `${launch.origin}/#project=1&card=${row.id}`, 'Card link does not encode stable project and card IDs only');
  await link(`.lane-backlog ${tile(row.id)}`, added.title);
  await checkDetail(added);
  // An unsaved Actor edit must not replace the successfully submitted default.
  await action('.detail-toolbar .board-tools', 'Edit request');
  await tab.fill(actorField, 'unsaved author');
  await tab.reload();
  await checkDetail(added);
  await until('loaded browser history', () => tab.evaluate(() => document.querySelector('.history button')?.textContent === 'Refresh history'));
  await tab.click('.history summary', 'Revisions (1)');
  await until('browser revision attribution', () => tab.evaluate(expected =>
    [...document.querySelectorAll('.history details[open] .history-title')].some(node => node.textContent === expected),
    `Revision ${row.revision} · ${added.title} · ${actor} · Backlog`));
  await safeLocation();
  console.log('PASS stable card link, full reload and browser history');

  stage = 'browser edit';
  await action('.detail-toolbar .board-tools', 'Edit request');
  await tab.fill(titleField, edited.title);
  requireThat(await actorMatches(tab, actor), 'Actor from last successful save did not survive same-tab reload as an editable value');
  await tab.fill(actorField, editedActor);
  await tab.fill(descriptionField, edited.description);
  await tab.fill(checkField(1), edited.checks[1]);
  await tab.click('dialog button[aria-label="Move check 1 down"]', 'Move check 1 down', 'button', '↓');
  await save('Save changes');
  await checkDetail(edited);
  const afterEdit = await cardState(row.id);
  requireThat(afterEdit.revision === row.revision + 1 && matchesFields(afterEdit, edited), 'CLI history did not return the revision and content saved by browser edit');
  requireThat(await tab.evaluate(url => location.href === url, stableLink), 'Editing changed the stable card link');
  console.log('PASS browser edit: title, description, reordered checks, same link and CLI history');

  stage = 'stale conflict and explicit recovery';
  await action('.detail-toolbar .board-tools', 'Edit request');
  requireThat(await actorMatches(tab, editedActor), 'Edited Actor was not retained after a successful save');
  await tab.fill(titleField, staleDraft);
  const concurrent = await cli('update', row.id, '--revision', afterEdit.revision, '--title', winner.title,
    '--description', winner.description, '--actor', competingActor);
  requireThat(concurrent.revision === afterEdit.revision + 1, 'CLI competing update failed');
  const responseCount = tab.statuses.length;
  await save('Save changes');
  await until('visible stale revision warning', () => tab.evaluate(() =>
    document.querySelector('dialog[open] .editor-message')?.textContent.startsWith('Revision conflict:') &&
    document.querySelector('dialog button[type="submit"]')?.disabled));
  requireThat(tab.statuses.slice(responseCount).includes(409), 'Conflict was not returned as HTTP 409');
  requireThat(await tab.evaluate(([s, draft]) => document.querySelector(s).value === draft, [titleField, staleDraft]), 'Stale draft was lost');
  const afterConflict = await cardState(row.id);
  requireThat(afterConflict.revision === concurrent.revision && matchesFields(afterConflict, { ...winner, checks: edited.checks }), 'Stale browser edit changed the CLI winner');
  await action('dialog .conflict', 'Load latest revision');
  await until('competing revision review', () => tab.evaluate(([rev, title, description]) => {
    const review = document.querySelector('.revision-review');
    return review?.querySelector('h3')?.textContent === `Current revision ${rev}` && review.textContent.includes(title) && review.textContent.includes(description);
  }, [concurrent.revision, winner.title, winner.description]));
  // The second conflict button appears only after loading the current revision.
  await action('dialog .conflict', 'Keep my changes on this revision');
  await save('Save changes');
  const recovered = { title: staleDraft, description: winner.description, checks: edited.checks };
  await checkDetail(recovered);
  const history = await cli('history', row.id);
  requireThat(history.card.revision === concurrent.revision + 1 && matchesFields(history.card, recovered), 'Rebased browser save did not preserve untouched CLI/previous browser fields');
  requireThat(sameList(history.revisions.map(entry => entry.attribution.actor), [actor, editedActor, competingActor, editedActor]), 'CLI revision attribution or number of writes was incorrect');
  const board = await cli('board');
  requireThat(!board.truncated && board.cards.filter(card => card.id === row.id).length === 1 &&
    matchesFields(board.cards.find(card => card.id === row.id), recovered) && (await cli('show')).pause === 'Paused', 'Final CLI board/readback did not match the recovered card or paused project');
  await safeLocation();
  tab.checkRequests();
  console.log('PASS HTTP 409 stale draft, no overwrite, explicit recovery and exact CLI revision attribution');

  // No opener: same browser profile, same origin, independent authenticated tab.
  // This catches storage shared across tabs, not merely cross-port isolation.
  stage = 'fresh authentication Actor isolation';
  const fresh = await openTab();
  stage = 'fresh authentication Actor isolation';
  await until('separately authenticated board', () => fresh.evaluate(title => document.querySelector('#view h1')?.textContent === title, project));
  await fresh.click('.board-header .board-tools button', 'New request', 'button');
  requireThat(await actorMatches(fresh, ''), 'Previously submitted Actor leaked into a separately authenticated tab');
  await safeLocation(fresh);
  fresh.checkRequests();
  console.log('PASS Actor: blank on fresh authentication, retained on same-tab reload, editable and recorded by CLI');
}

for (const signal of ['SIGINT', 'SIGTERM']) process.on(signal, () => { interrupted = true; });
try {
  const fixtures = await setup();
  stage = 'private web startup';
  const launch = await launchLink();
  stage = 'bounded no-credential HTTP bridge readiness';
  await preflightBridge(launch.origin);
  if (mode === 'spec') {
    stage = 'Playwright spec smoke startup';
    const { exerciseSpec } = await import('./web-smoke-spec.mjs');
    await exerciseSpec({ root, chromeBinary, launch, cli, cliOutput, fixtures, requireThat,
      setStage: value => { stage = value; requireThat(!interrupted, 'Interrupted'); } });
  } else if (mode === 'mac-parity') {
    await exerciseMacParity(launch, fixtures);
  } else if (mode === 'ordinary') {
    stage = 'Playwright Chromium ordinary startup and authentication';
    await exerciseChromium(launch, fixtures);
  } else {
    stage = 'Chrome pipe startup';
    chrome = new Chrome(chromeBinary, join(root, 'profile'));
    const version = (await chrome.send('Browser.getVersion')).product;
    requireThat(/^Chrome\/[0-9.]+$/.test(version), 'Unexpected browser product');
    await exercise(launch, fixtures, () => openCdpTab(launch), version);
  }
  stage = 'cleanup';
} catch (error) {
  // Never print arbitrary exception objects, URLs, subprocess output or CDP data.
  const safe = error instanceof SmokeError ? `: ${error.message}` : '';
  console.error(`FAIL ${stage}${safe}`);
  process.exitCode = 1;
} finally {
  try { await chrome?.close(); }
  finally { try { await stop(web); } finally { await stop(supervisor); } }
}
if (!process.exitCode && !interrupted) console.log('PASS disposable Pandaemon web smoke');
else process.exitCode = 1;
