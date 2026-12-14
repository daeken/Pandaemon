// Run only via web-smoke.sh --spec; never log arguments, response bodies or Playwright errors.
import { createHash } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, readdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { chromium } from 'playwright';

export async function exerciseSpec({ root, chromeBinary, launch, cli, cliOutput, fixtures, requireThat: check, setStage }) {
  const repo = join(root, 'synthetic-repo');
  const actor = 'spec-smoke/browser';
  const board = () => cli('board');
  const history = id => cli('history', id);
  const read = id => cli('spec', 'read', id);
  const same = (left, right) => JSON.stringify(left) === JSON.stringify(right);
  const untouched = await history(fixtures.nested.id);
  const git = (...args) => execFileSync('/usr/bin/git', ['-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', '-c', 'core.autocrlf=false', ...args], {
    cwd: repo, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'], timeout: 12000,
    env: { ...process.env, GIT_CONFIG_NOSYSTEM: '1', GIT_CONFIG_GLOBAL: '/dev/null', GIT_ALLOW_PROTOCOL: '', GIT_NO_LAZY_FETCH: '1' },
  }).trim();
  const prepareInput = async (name, markdown, kind, ids) => {
    writeFileSync(join(repo, 'SPEC.md'), markdown);
    git('add', 'SPEC.md', 'sample.txt');
    git('commit', '-qm', name);
    const commit = git('rev-parse', 'HEAD');
    git('gc', '--prune=now');
    check(readdirSync(join(repo, '.git/objects/pack')).some(n => n.endsWith('.pack')) &&
      !existsSync(join(repo, '.git/objects', commit.slice(0, 2), commit.slice(2))), 'Pin must be packed');
    writeFileSync(join(repo, 'SPEC.md'), '# Deliberately uncommitted and ignored\n');
    const pins = ['--repo', repo, '--repository', 'offline-fixture', '--commit', commit,
      '--spec-path', 'SPEC.md', '--source', 'fixture-spec', '--allow-citation', 'sample.txt'];
    const outline = await cli('spec-intake', 'outline', ...pins);
    const review = outline.review_template;
    check(review.pins.spec.digest === createHash('sha256').update(markdown).digest('hex') &&
      review.mappings.length === ids.length, 'Outline must describe pinned bytes and require ID review');
    review.mappings.forEach((mapping, i) => { mapping.requirement = ids[i]; });
    review.reviewed = true;
    review.observations = [{ requirement: 'entries', coverage: 'Partial', citations: [
      { path: 'sample.txt', start_line: 1, end_line: 2, observation: 'Synthetic supplied observation' },
    ] }];
    const reviewFile = join(root, `${name}-review.json`);
    writeFileSync(reviewFile, JSON.stringify(review));
    const output = await cliOutput('spec-intake', 'prepare', ...pins, '--review', reviewFile, '--project-id', 1, '--kind', kind);
    const input = JSON.parse(output);
    const file = join(root, `${name}-input.json`);
    writeFileSync(file, output);
    return { input, file, commit };
  };
  const headings = '# Storage {#storage}\r\n\r\n## Retention {#retention}\r\n\r\n';
  const firstSpec = headings + '- [x] Preserve entries\r\n  1. Reload entries\r\n- Retain legacy notes\r\n';
  const secondSpec = headings + '- Preserve stored entries\r\n  1. Reload entries\r\n- Add retention index\r\n';
  const thirdSpec = secondSpec.replace('Preserve stored entries', 'Preserve indexed entries');
  setStage('outline and prepare initial packed pin');
  mkdirSync(repo);
  git('init', '-q', '--template=', '--object-format=sha1');
  check(git('remote') === '', 'Fixture must not have a remote');
  writeFileSync(join(repo, 'sample.txt'), 'synthetic first line\nsynthetic second line\n');
  const initial = await prepareInput('initial', firstSpec, 'initial-board', ['entries', 'legacy']);

  setStage('Playwright Chromium startup and authentication');
  const browser = await chromium.launch({ executablePath: chromeBinary, timeout: 12000 });
  try {
    const context = await browser.newContext({ serviceWorkers: 'block' });
    let escaped = false, prepares = 0, approvals = 0;
    let dropPrepareReply = false, droppedStatus;
    let pageFault = false;
    context.on('weberror', () => { pageFault = true; });
    await context.route('**/*', async route => {
      const url = new URL(route.request().url());
      if (url.origin !== launch.origin) { escaped = true; return route.abort(); }
      if (route.request().method() === 'POST') {
        if (url.pathname === '/api/spec-operations') {
          prepares++;
          if (dropPrepareReply) {
            dropPrepareReply = false;
            // Forward to the real bridge/server, but simulate losing the reply.
            droppedStatus = (await route.fetch({ maxRedirects: 0, timeout: 8000 })).status();
            return route.abort();
          }
        }
        if (/^\/api\/spec-operations\/\d+\/approve$/.test(url.pathname)) approvals++;
      }
      return route.continue();
    });
    const page = await context.newPage();
    page.setDefaultTimeout(8000);
    await page.goto(launch.origin);
    // Deliver the fragment locally without making it a Playwright navigation URL.
    await page.evaluate(hash => { location.hash = hash; }, launch.hash);
    await page.getByRole('heading', { name: 'Disposable browser smoke', exact: true }).waitFor();
    check(await page.evaluate(() => !location.hash.includes('token=')), 'Credential fragment must be consumed');
    const dialog = page.locator('#spec-review');
    const button = name => dialog.getByRole('button', { name, exact: true });
    const approvalButton = button('Approve this exact proposal');
    const reviewType = dialog.getByRole('combobox');
    const waitText = text => dialog.getByText(text, { exact: false }).first().waitFor();
    const assertNested = async (title, commit) => {
      await dialog.locator('.review-tree > li > .review-tree > li > .review-tree > li h4')
        .filter({ hasText: title }).waitFor();
      await dialog.getByText(commit, { exact: true }).waitFor();
      await waitText('Supplied repository evidence is UNVERIFIED');
      await waitText('File: sample.txt · lines 1–2');
      await waitText('Unknown — not a gap');
    };
    const open = async kind => {
      await page.getByRole('button', { name: 'New spec review', exact: true }).click();
      await dialog.getByLabel('Preparing actor').fill(actor);
      await reviewType.selectOption(kind);
    };
    const upload = async file => {
      const count = prepares;
      await dialog.locator('input[type=file]').setInputFiles(file);
      await waitText('File loaded into the text box. Nothing was sent.');
      check(prepares === count, 'Import must not send a prepare request');
    };
    const operationId = async () => Number((await dialog.locator('h2').textContent()).match(/#(\d+)$/)?.[1]);
    const prepareReview = async ({ file, input }, before) => {
      if (file) { await open(input.kind); await upload(file); }
      await button('Prepare review').click();
      await waitText('Proposed hierarchy');
      const id = await operationId();
      const pending = await read(id);
      const after = (await board()).cards.filter(c => c.id !== id);
      check(pending.repository_evidence === 'supplied_unverified' && !pending.operation.approval &&
        pending.operation.kind === input.kind && same(after, before.cards), 'Prepare must persist only a pending review');
      return id;
    };
    const approve = async (id, as = actor) => {
      await dialog.getByLabel('Approving actor').fill(as);
      await approvalButton.click();
      await dialog.locator('.review-receipt').waitFor();
      const result = (await read(id)).operation.approval;
      check(result?.attribution.actor === as, 'CLI readback must contain explicit approving actor');
      await button('Close').click();
      return result;
    };

    setStage('import and metadata target validation');
    const beforeInitial = await board();
    await open('InitialBoard');
    const wrong = join(root, 'wrong-project.json');
    writeFileSync(wrong, JSON.stringify({ ...initial.input, project_id: 999 }));
    await upload(wrong);
    await button('Prepare review').click();
    await waitText('The supplied project_id does not match');
    await upload(initial.file);
    await reviewType.selectOption('UpdateFromSpec');
    await button('Prepare review').click();
    await waitText('The supplied kind does not match');
    check(prepares === 0 && same(await board(), beforeInitial), 'Metadata mismatches must not prepare anything');
    await reviewType.selectOption('InitialBoard');

    setStage('initial nested proposal before explicit approval');
    const initialId = await prepareReview({ input: initial.input }, beforeInitial);
    await assertNested('Preserve entries', initial.commit);
    check(approvals === 0, 'A rendered proposal must not have sent approval');
    const created = (await approve(initialId)).created;
    check(Object.keys(created).length === 4 && (await history(created.retention)).card.parent_id === created.storage &&
      (await history(created.entries)).card.parent_id === created.retention &&
      (await history(created.entries)).card.column === 'Ideas', 'CLI must read nested Ideas cards, without treating checked Markdown as Done');
    console.log('PASS pinned intake, import-only, metadata validation, nested review, exact approval and CLI readback');

    setStage('prepare incremental update, then change bound revision');
    const updateCard = async (id, ...fields) => {
      const card = (await history(id)).card;
      return cli('update', id, '--revision', card.revision, '--actor', 'spec-smoke/cli', ...fields);
    };
    await updateCard(created.entries, '--description', 'Board-owned note');
    await updateCard(created.legacy, '--description', 'Retain this existing work');
    const preservedLegacy = await history(created.legacy);
    const second = await prepareInput('update', secondSpec, 'update-from-spec', ['entries', 'index']);
    const staleId = await prepareReview(second, await board());
    await assertNested('Preserve stored entries', second.commit);
    await waitText('Removed from spec — retain existing card and binding');
    await updateCard(created.entries, '--column', 'backlog');
    const beforeStale = await board();
    const reply = page.waitForResponse(r => new URL(r.url()).pathname === `/api/spec-operations/${staleId}/approve`);
    await approvalButton.click();
    const status = (await reply).status();
    await waitText('Approval was not confirmed.');
    await waitText('The review is stale or does not match. Prepare and review a fresh proposal.');
    check(status === 409 && !(await read(staleId)).operation.approval && same(await board(), beforeStale),
      'Stale bound revision must reject atomically');
    await button('Reload stored review').click();
    await waitText('Review pending');
    await button('Close').click();

    setStage('reprepare and approve incremental update');
    const updateId = await prepareReview(second, await board());
    await waitText('Title change');
    const change = await approve(updateId, 'spec-smoke/updater');
    const entry = (await history(created.entries)).card;
    check(change.updated.entries === created.entries && Object.keys(change.updated).length === 1 &&
      Object.keys(change.created).length === 1 && (await history(change.created.index)).card.parent_id === created.retention &&
      entry.title === 'Preserve stored entries' && entry.ordinary_content.description === 'Board-owned note' &&
      same(entry.ordinary_content.acceptance_checks, ['Reload entries']) && entry.column === 'Backlog' &&
      same(await history(created.legacy), preservedLegacy) && same(await history(fixtures.nested.id), untouched),
      'Incremental approval must preserve binding, local fields, removed work and unrelated card history');
    console.log(`PASS stale revision HTTP ${status} / no writes; fresh update reconciles in place and preserves board work and history`);

    setStage('rerun the identical reviewed update');
    const beforeRerun = await board();
    const rerunId = await prepareReview(second, beforeRerun);
    const rerun = await approve(rerunId);
    check(!Object.keys(rerun.created).length && !Object.keys(rerun.updated).length &&
      same((await board()).cards.filter(c => c.id !== rerunId), beforeRerun.cards), 'Rerun must be a no-op on requirement cards');

    setStage('diverged title blocks conflicting revision');
    await updateCard(created.entries, '--title', 'Board-owned title');
    const third = await prepareInput('conflict', thirdSpec, 'update-from-spec', ['entries', 'index']);
    const conflictId = await prepareReview(third, await board());
    await waitText('Approval is blocked: 1 requirement needs resolution');
    const titleConflict = dialog.locator('.review-conflict').filter({ hasText: 'Title conflict' });
    const conflict = await titleConflict.innerText();
    check(['Accepted baseline', 'Preserve stored entries', 'Current board', 'Board-owned title', 'Proposed', 'Preserve indexed entries']
      .every(text => conflict.includes(text)) && await approvalButton.count() === 0 &&
      !(await read(conflictId)).operation.approval && prepares === 5 && approvals === 4 && !escaped,
      'Three-way conflict must show all values, with no approval or extra requests');
    console.log('PASS identical rerun changes no requirement cards; three-way conflict is shown and approval blocked');

    setStage('committed prepare with a lost HTTP reply');
    await button('Close').click();
    await open(second.input.kind);
    await upload(second.file);
    const beforeLost = await board();
    dropPrepareReply = true;
    await button('Prepare review').click();
    await waitText('Preparation could not be confirmed. Check the project board for a new review card before resubmitting.');
    const afterLost = await board();
    const oldIds = new Set(beforeLost.cards.map(c => c.id));
    const added = afterLost.cards.filter(c => !oldIds.has(c.id));
    check(droppedStatus === 201 && await button('Prepare review').isDisabled() && added.length === 1 &&
      same(afterLost.cards.filter(c => oldIds.has(c.id)), beforeLost.cards) && !(await read(added[0].id)).operation.approval &&
      prepares === 6 && approvals === 4 && !escaped && !pageFault, 'Lost reply must leave only one pending review and prevent blind resubmit');
    console.log('PASS committed prepare with lost response leaves one pending review and disables resubmission');
  } finally {
    await browser.close();
  }
}
