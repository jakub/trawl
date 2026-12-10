// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

// The read-only investigation pages (ADR-0059).

import { join, resolve } from 'node:path';
import { devices } from '@playwright/test';
import { test, expect, resetScenario, trackToasts, toastCount } from '../fixtures';

type Ctl = import('@playwright/test').APIRequestContext;
type Pg = import('@playwright/test').Page;

const ID = '5f0c1a2b3c4d5e6f7a8b9c0d1e2f3a4b';
const KEPT = 'fedcba9876543210fedcba9876543210';
const PRUNED = '0a1b2c3d4e5f60718293a4b5c6d7e8f9';
// harness/wire/investigation-read-many.json: four findings citing 32
// rows each, 96 distinct.
const MANY = '9e8d7c6b5a4f30211203f4e5d6c7b8a9';
// harness/wire/investigation-read-long.json: a supported finding at 1,
// 99 notes, its refutation at 101 and a new finding at 102.
const LONG = '4d3c2b1a0f9e8d7c6b5a493827160514';
const NOW = new Date('2026-10-24T09:45:00Z');
const NOT_PERMITTED = 'You do not have permission to read investigations.';

const EVIDENCE_DIR = resolve(__dirname, '../../../../docs/evidence/issue-310');

function capturePath(testInfo: import('@playwright/test').TestInfo, name: string): string {
  return process.env.TRAWL_E2E_EVIDENCE ? join(EVIDENCE_DIR, name) : testInfo.outputPath(name);
}

async function reads(request: Ctl): Promise<{
  listReads: number;
  reads: Array<{ id: string; since: number; limit: number }>;
  resultReads: Array<{ id: string; offset: number; limit: number }>;
  maxResultsInFlight: number;
}> {
  return (await (await request.get('/__ctl/state')).json()).investigation;
}

/** Freeze the page's clock at `at` before the page loads: no timer
 * fires until the test moves time on, so the board's own reads wait. */
async function freezeClock(page: Pg, at = NOW) {
  await page.clock.install({ time: at.getTime() - 10_000 });
  await page.clock.pauseAt(at);
}

async function asReader(request: Ctl, pageCap?: number, board?: 'long') {
  const response = await request.post('/__ctl/reset', {
    data: { scenario: 'investigations', investigationPageCap: pageCap ?? null, investigationBoard: board ?? null },
  });
  expect(response.ok()).toBe(true);
}

async function expectNoHorizontalOverflow(page: Pg) {
  const overflow = await page.evaluate(() => {
    const doc = document.documentElement;
    const scroller = document.querySelector('.inv-page')!;
    return {
      document: doc.scrollWidth - doc.clientWidth,
      page: scroller.scrollWidth - scroller.clientWidth,
    };
  });
  expect(overflow).toEqual({ document: 0, page: 0 });
}

/** Screenshot options that hold the pixels still: no animation or caret,
 * and the status bar masked whole, because its label names the worker's
 * own stub port and the label's width moves what follows it. */
function steadyShot(page: Pg, path: string) {
  return {
    path,
    animations: 'disabled' as const,
    caret: 'hide' as const,
    mask: [page.locator('footer.statusbar')],
  };
}

test.describe('on a phone', () => {
  // The iPhone descriptor's viewport, scale, touch and user agent, on the
  // project's chromium: its webkit default would override the channel.
  const { defaultBrowserType: _webkit, ...iphone } = devices['iPhone 13'];
  test.use(iphone);

  test('the list is one row per investigation, each a link to it', async ({ page, request }, testInfo) => {
    await asReader(request);
    await page.clock.setFixedTime(NOW);
    await page.goto('/investigations');

    const table = page.getByRole('table', { name: 'Investigations' });
    const rows = table.locator('tbody tr');
    await expect(rows).toHaveCount(3);
    await expect(rows.nth(0)).toContainText('502s on checkout since 09:00');
    await expect(rows.nth(0)).toContainText('Open');
    await expect(rows.nth(0)).toContainText('claude-agent');
    await expect(rows.nth(2)).toContainText('Closed');
    for (let i = 0; i < 3; i += 1) {
      await expect(rows.nth(i).locator('a, button')).toHaveCount(1);
    }
    await expect(page.getByText('3 investigations')).toBeVisible();
    await expectNoHorizontalOverflow(page);
    await page.screenshot(steadyShot(page, capturePath(testInfo, 'investigations-phone.png')));

    // The fixed clock holds animation frames, so the row link is
    // activated from the keyboard.
    await rows.nth(0).getByRole('link', { name: '502s on checkout since 09:00' }).focus();
    await page.keyboard.press('Enter');
    await expect(page).toHaveURL(`/investigations/${ID}`);
    await expect(page.getByRole('heading', { level: 1, name: '502s on checkout since 09:00' })).toBeVisible();
  });

  test('an investigation reads question, latest finding, activity, findings with their rows, then the steps', async ({ page, request }, testInfo) => {
    await asReader(request);
    await trackToasts(page);
    await page.clock.setFixedTime(NOW);
    await page.goto(`/investigations/${ID}`);

    const main = page.locator('.inv-page');
    await expect(main.getByRole('heading', { level: 1 })).toHaveText('502s on checkout since 09:00');
    await expect(main.getByText('Why does checkout answer 502 since 09:00, and is it still happening?')).toBeVisible();
    await expect(main.getByText('service=shop-api and its upstream payment pool, 08:00 to 10:00 UTC')).toBeVisible();

    const headings = await main.getByRole('heading', { level: 2 }).allTextContents();
    expect(headings).toEqual(['Question', 'Latest finding', 'Activity', 'Findings', 'Steps']);

    const latest = main.locator('section', { has: page.getByRole('heading', { name: 'Latest finding' }) });
    await expect(latest).toContainText('The resize halved the pool on gw-2 only');
    await expect(latest).toContainText('Hypothesis');

    const activity = main.getByRole('list', { name: 'Activity' }).locator('> li');
    await expect(activity).toHaveCount(6);
    await expect(activity.nth(0)).toContainText('Find the first 502');
    await expect(activity.nth(0)).toContainText('Succeeded');
    await expect(activity.nth(1)).toContainText('Widen to the whole day');
    await expect(activity.nth(1)).toContainText('Interrupted');
    await expect(activity.nth(2)).toContainText('Paged the payments on-call');
    await expect(activity.nth(3)).toContainText('The payment upstream pool is exhausted');
    await expect(activity.nth(3)).toContainText('Supported');
    await expect(activity.nth(4)).toContainText('Count pool errors per gateway host');
    await expect(activity.nth(5)).toContainText('The resize halved the pool on gw-2 only');
    await expect(main.getByText('Every entry is loaded.')).toBeVisible();

    const findings = main.getByRole('list', { name: 'Findings' }).locator('> li');
    await expect(findings).toHaveCount(2);
    const first = findings.nth(0);
    await expect(first).toContainText('Supported');
    await expect(first).toContainText('Still open: Did the 08:58 pool resize shrink the pool');
    const row0 = first.getByRole('region', { name: 'Row 0 of result fedcba98' });
    const row2 = first.getByRole('region', { name: 'Row 2 of result fedcba98' });
    await expect(row0.locator('table.results-table td')).toHaveCount(4);
    await expect(row0).toContainText('upstream connect timeout to payments:8443 after 3000ms; pool exhausted');
    await expect(row2).toContainText('upstream connect timeout to payments:8443 after 3000ms');
    await expect(row0.locator('th')).toHaveText(['_time', 'host', 'status', 'message']);

    const second = findings.nth(1);
    await expect(second.locator('.inv-pruned')).toContainText('Pruned');
    await expect(second.getByRole('region')).toHaveCount(0);
    expect(await toastCount(page)).toBe(0);

    const results = (await reads(request)).resultReads;
    expect(results.filter((r) => r.id === KEPT).map((r) => [r.offset, r.limit]).sort())
      .toEqual([[0, 1], [2, 1]]);
    expect(results.filter((r) => r.id === PRUNED)).toEqual([{ id: PRUNED, offset: 1, limit: 1 }]);

    const steps = main.getByRole('list', { name: 'Steps' }).locator('> li');
    await expect(steps).toHaveCount(3);
    await expect(main.locator('pre.inv-executed')).toHaveCount(3);
    await expect(main.locator('pre.inv-executed').first()).toBeHidden();
    for (let i = 0; i < 3; i += 1) {
      await steps.nth(i).locator('summary').focus();
      await page.keyboard.press('Enter');
      await expect(steps.nth(i).locator('details')).toHaveAttribute('open', '');
    }
    await expect(steps.nth(0)).toContainText('Find the first 502');
    await expect(steps.nth(1)).toContainText('Interrupted');
    await expect(steps.nth(2)).toContainText('2026-10-24T08:30:00.000000Z → 2026-10-24T09:30:00.000000Z');

    for (const executed of await main.locator('pre.inv-executed').all()) {
      await expect(executed).toBeVisible();
      const fits = await executed.evaluate((el) => el.scrollWidth <= el.clientWidth);
      expect(fits).toBe(true);
    }
    await expectNoHorizontalOverflow(page);

    await expect(main.getByRole('button')).toHaveText(['Refresh', 'Open result', 'Open result', 'View rows', 'View rows']);
    await expect(main.locator('button.inv-open-rows.btn-sec.btn-xs')).toHaveCount(4);
    expect(page.viewportSize()!.width).toBe(iphone.viewport.width);
    await expectNoHorizontalOverflow(page);
  });
});

test('a short read is followed at once, Refresh reads the entries changed since, and every control takes Tab', async ({ page, request }) => {
  await asReader(request, 4);
  await freezeClock(page);
  await page.goto(`/investigations/${ID}`);
  const main = page.locator('.inv-page');
  const steps = main.getByRole('list', { name: 'Steps' }).locator('> li');
  await expect(main.getByText('Every entry is loaded.')).toBeVisible();
  expect((await reads(request)).reads.map((r) => r.since)).toEqual([0, 7]);
  await expect(main.getByRole('list', { name: 'Activity' }).locator('> li')).toHaveCount(6);
  await expect(steps).toHaveCount(3);
  await expect(steps.nth(1)).toContainText('Interrupted');
  await expect(main.getByRole('list', { name: 'Findings' }).locator('> li')).toHaveCount(2);
  await expect(main.getByRole('button', { name: 'Load more entries' })).toHaveCount(0);
  await expect(page.locator('nav.rail .grp > a[aria-current="page"]')).toHaveAttribute('title', 'Investigations');

  await main.getByRole('link', { name: 'Investigations' }).focus();
  const wanted = [
    'button:Refresh',
    'region:Row 0 of result fedcba98',
    'button:Open Row 0 of result fedcba98 among its rows',
    'region:Row 2 of result fedcba98',
    'button:Open Row 2 of result fedcba98 among its rows',
  ];
  const reached: string[] = [];
  for (let i = 0; i < 20 && reached.length < wanted.length; i += 1) {
    await page.keyboard.press('Tab');
    const focused = await page.evaluate(() => {
      const el = document.activeElement as HTMLElement | null;
      if (!el || !el.closest('.inv-page')) return null;
      const role = el.getAttribute('role') ?? el.tagName.toLowerCase();
      const name = el.getAttribute('aria-label') ?? el.textContent?.trim() ?? '';
      return `${role}:${name}`;
    });
    if (focused) reached.push(focused);
  }
  expect(reached).toEqual(wanted);

  await main.getByRole('button', { name: 'Refresh' }).click();
  await expect.poll(async () => (await reads(request)).reads.length).toBe(3);
  expect((await reads(request)).reads.map((r) => r.since)).toEqual([0, 7, 9]);
  await expect(steps).toHaveCount(3);
  expect((await reads(request)).resultReads).toHaveLength(3);
});

test('a log longer than one read names its latest finding only once the page has read it whole, without a click', async ({ page, request }) => {
  await asReader(request, undefined, 'long');
  await freezeClock(page);
  await page.goto(`/investigations/${LONG}`);
  const main = page.locator('.inv-page');
  await expect(main.getByText('Every entry is loaded.')).toBeVisible();
  expect((await reads(request)).reads.map((r) => [r.since, r.limit])).toEqual([[0, 100], [100, 100]]);

  const latest = main.getByRole('region', { name: 'Latest finding', exact: true });
  await expect(latest).toContainText('Hypothesis');
  await expect(latest).toContainText('A slow replica, not the cache, answers the misses late.');
  const findings = main.getByRole('list', { name: 'Findings' }).locator('> li');
  await expect(findings).toHaveCount(2);
  await expect(findings.nth(0)).toContainText('Refuted');
  await expect(findings.nth(0)).toContainText('The cache tier is cold after the restart');
  await expect(findings.nth(0)).toContainText('Status set by jakub');
  await expect(findings.nth(1)).toContainText('A slow replica, not the cache');
  await expect(main.getByRole('list', { name: 'Activity' }).locator('> li')).toHaveCount(102);
  await expect(main.getByText('No steps yet.')).toBeVisible();
  await expect(main.getByText('Reading the log…')).toHaveCount(0);
  await expect(main.getByRole('button', { name: 'Load more entries' })).toHaveCount(0);
});

test('past 20 reads the findings say the entry they are as of, and Load more reads the rest', async ({ page, request }) => {
  await asReader(request, 4, 'long');
  await freezeClock(page);
  await page.goto(`/investigations/${LONG}`);
  const main = page.locator('.inv-page');
  const more = main.getByRole('button', { name: 'Load more entries' });
  await expect(more).toBeEnabled();
  expect((await reads(request)).reads).toHaveLength(20);
  const latest = main.getByRole('region', { name: 'Latest finding as of entry #80' });
  await expect(latest).toContainText('Supported');
  await expect(latest).toContainText('The cache tier is cold after the restart');
  await expect(main.getByRole('region', { name: 'Findings as of entry #80' })).toBeVisible();

  await more.click();
  await expect(main.getByText('Every entry is loaded.')).toBeVisible();
  expect((await reads(request)).reads.map((r) => r.since).slice(20)).toEqual([80, 84, 88, 92, 96, 100]);
  const whole = main.getByRole('region', { name: 'Latest finding', exact: true });
  await expect(whole).toContainText('A slow replica, not the cache, answers the misses late.');
  await expect(main.getByRole('list', { name: 'Findings' }).locator('> li').nth(0)).toContainText('Refuted');
});

test('a board citing 128 rows reads them four at a time, each once, and waits out a 429 instead of failing a row', async ({ page, request }) => {
  const response = await request.post('/__ctl/reset', {
    data: { scenario: 'investigations', investigationBoard: 'many', investigationThrottle: 6, investigationResultDelayMs: 40 },
  });
  expect(response.ok()).toBe(true);
  await trackToasts(page);
  await page.goto(`/investigations/${MANY}`);
  const main = page.locator('.inv-page');
  await expect(main.getByRole('list', { name: 'Findings' }).locator('> li')).toHaveCount(4);

  await expect(main.locator('.inv-row-scroll')).toHaveCount(128, { timeout: 15_000 });
  await expect(main.getByText('Could not load this row.')).toHaveCount(0);
  await expect(main.getByRole('button', { name: /^Retry / })).toHaveCount(0);
  expect(await toastCount(page)).toBe(0);

  const state = await reads(request);
  expect(new Set(state.resultReads.map((r) => `${r.id}:${r.offset}`)).size).toBe(96);
  expect(state.resultReads).toHaveLength(96 + 6);
  expect(state.maxResultsInFlight).toBeLessThanOrEqual(4);
  expect(state.maxResultsInFlight).toBeGreaterThan(1);
});

test('evidence reads stop and say so after four paused rounds of 429s, and Resume reading reads every row', async ({ page, request }) => {
  // Retry-After: 0, which the queue
  // floors to one refill: rounds of 0.6, 1.2, 2.4 and 4.8 s.
  // About 9 s of pauses before the notice, more than the default budget.
  test.setTimeout(60_000);
  const response = await request.post('/__ctl/reset', {
    data: { scenario: 'investigations', investigationBoard: 'many', investigationThrottle: 1000, investigationRetryAfter: '0' },
  });
  expect(response.ok()).toBe(true);
  await trackToasts(page);
  await page.goto(`/investigations/${MANY}`);
  const main = page.locator('.inv-page');
  await expect(main.getByRole('list', { name: 'Findings' }).locator('> li')).toHaveCount(4);

  const notice = main.getByText('The server is limiting reads for your API key, so 96 cited rows are waiting.');
  await expect(notice).toBeVisible({ timeout: 30_000 });
  const stalledReads = (await reads(request)).resultReads.length;
  expect(stalledReads).toBe(20);
  await expect(main.locator('.inv-row-scroll')).toHaveCount(0);
  await expect(main.getByText('Could not load this row.')).toHaveCount(0);
  await expect(main.getByRole('button', { name: /^Retry / })).toHaveCount(0);
  await page.waitForTimeout(2_000);
  expect((await reads(request)).resultReads.length).toBe(stalledReads);

  const relax = await request.post('/__ctl/reset', {
    data: { scenario: 'investigations', investigationBoard: 'many', investigationThrottle: 0 },
  });
  expect(relax.ok()).toBe(true);
  await main.getByRole('button', { name: 'Resume reading' }).click();
  await expect(main.locator('.inv-row-scroll')).toHaveCount(128, { timeout: 15_000 });
  await expect(notice).toHaveCount(0);
  await expect(main.getByRole('button', { name: 'Resume reading' })).toHaveCount(0);
  const after = (await reads(request)).resultReads;
  expect(new Set(after.map((r) => `${r.id}:${r.offset}`)).size).toBe(96);
  expect(after).toHaveLength(96);
  expect(await toastCount(page)).toBe(0);
});

test('without investigation_read there is no rail entry, and the pages say so and ask nothing', async ({ page, request }) => {
  await resetScenario(request, 'default');
  await page.goto('/search');
  await expect(page.locator('nav.rail .grp > a[title="Search"]')).toBeVisible();
  await expect(page.locator('nav.rail a[href="/investigations"]')).toHaveCount(0);

  await page.goto('/investigations');
  await expect(page.getByRole('heading', { level: 1, name: 'Investigations' })).toBeVisible();
  await expect(page.getByRole('status').filter({ hasText: NOT_PERMITTED })).toBeVisible();
  await expect(page.locator('.inv-page').getByRole('button')).toHaveCount(0);
  await expect(page.locator('nav.rail a[href="/investigations"]')).toHaveCount(0);

  await page.goto(`/investigations/${ID}`);
  await expect(page.getByRole('status').filter({ hasText: NOT_PERMITTED })).toBeVisible();
  await expect(page.locator('.inv-page').getByRole('button')).toHaveCount(0);

  expect(await reads(request)).toEqual({ listReads: 0, reads: [], resultReads: [], maxResultsInFlight: 0, writes: [] });
});

test('a read the server refuses with 403 shows the not-permitted page, once, with nothing to retry', async ({ page, request }) => {
  const response = await request.post('/__ctl/reset', {
    data: { scenario: 'investigations', investigationRefuse: true },
  });
  expect(response.ok()).toBe(true);
  await trackToasts(page);
  await freezeClock(page);

  await page.goto('/investigations');
  const main = page.locator('.inv-page');
  await expect(page.getByRole('heading', { level: 1, name: 'Investigations' })).toBeVisible();
  await expect(main.getByRole('status')).toHaveText(NOT_PERMITTED);
  await expect(main.getByRole('button')).toHaveCount(0);
  await expect(page.locator('nav.rail a[href="/investigations"]')).toHaveCount(1);

  await page.goto(`/investigations/${ID}`);
  await expect(page.getByRole('heading', { level: 1, name: 'Investigations' })).toBeVisible();
  await expect(main.getByRole('status')).toHaveText(NOT_PERMITTED);
  await expect(main.getByRole('button')).toHaveCount(0);
  await expect(main.getByText("Couldn't load")).toHaveCount(0);
  expect(await toastCount(page)).toBe(0);

  await page.clock.fastForward(60_000);
  await page.waitForTimeout(500);
  const state = await reads(request);
  expect(state.listReads).toBe(1);
  expect(state.reads.map((r) => r.id)).toEqual([ID]);
  expect(state.resultReads).toEqual([]);
});

test('an id the installation does not hold reads as not found', async ({ page, request }) => {
  await asReader(request);
  await freezeClock(page);
  await page.goto('/investigations/ffffffffffffffffffffffffffffffff');
  await expect(page.getByRole('heading', { level: 1, name: 'Investigation not found' })).toBeVisible();
  await page.clock.fastForward(60_000);
  await page.goto('/investigations/not-an-id');
  await expect(page.getByRole('heading', { level: 1, name: 'Investigation not found' })).toBeVisible();
  expect((await reads(request)).reads.map((r) => r.id)).toEqual(['ffffffffffffffffffffffffffffffff']);
});
