// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { readFileSync } from 'node:fs';
import path from 'node:path';
import { test, expect, resetScenario, trackIntervals, intervalCount } from '../fixtures';
import { expectFocusRing } from '../a11y';
import { SEL } from '../selectors';

type Pg = import('@playwright/test').Page;

const REFUSES = {
  pivot: 'Pivot results are not drawn as lines. Open Events for the table.',
  top: 'Top results are not drawn as lines. Open Events for the table.',
  rare: 'Rare results are not drawn as lines. Open Events for the table.',
  twoMetrics: 'Grouped charts draw one metric. Chart one metric, or open Events.',
  noTime: 'This result has no time axis. Choose Column for stats by, or open Events.',
  empty: 'No rows to draw.',
  badMetric: 'Visualization draws numeric metrics. Open Events for these values.',
};

const snapshotTime = (minute: number) => `2026-09-01T00:0${minute}:00.000000Z`;

// Typed result columns (ADR-0035): an `integer` cell
// is a decimal string, a `float` cell a JSON number.
const TIME = { name: '_time', type: 'timestamp' };
const col = (name: string, type: string) => ({ name, type });
const COUNT = col('count', 'integer');
const histogramResult = (name: string) =>
  JSON.parse(readFileSync(path.join(__dirname, `../harness/wire/query-histogram-${name}.json`), 'utf8'));

const countResult = {
  columns: [TIME, COUNT],
  rows: [[snapshotTime(0), '2'], [snapshotTime(1), '4']],
  pagination: { limit: 50, offset: 0, returned: 2, total: 2 },
};

async function refusalOffersEvents(page: Pg, sentence: string) {
  await expect(page.locator('.visualization .results-empty')).toHaveText(sentence);
  await expect(page.locator(`${SEL.chartHost} canvas`)).toHaveCount(0);
  await expect(page.locator(SEL.chartHost)).not.toHaveAttribute('data-points', /.*/);
  await page.getByRole('button', { name: 'Open Events', exact: true }).click();
  await expect(page.getByRole('tab', { name: /^Events/ })).toHaveAttribute('aria-selected', 'true');
}

test('snapshot chart handles completed, unsupported, empty and failed responses without stale canvas', async ({ page }) => {
  let body: typeof countResult = countResult;
  let failed = false;
  let release: (() => void) | undefined;
  let held = false;
  await page.route('**/api/v1/query', async route => {
    if (held) await new Promise<void>(resolve => { release = resolve; });
    await route.fulfill({ status: failed ? 500 : 200, json: failed ? { error: 'Query failed' } : body });
  });
  await page.goto('/search?q=service%3Dnginx%20%7C%20timechart%20count()');
  await page.getByRole('tab', { name: 'Visualization' }).click();
  await expect(page.locator('.chart canvas')).toHaveCount(1);
  await expect(page.locator('.chart-note')).toBeVisible();
  const submit = async (query: string) => {
    await page.locator('.cm-content').click();
    await page.keyboard.press('Control+a');
    await page.keyboard.insertText(query);
    await page.keyboard.press('Control+Enter');
  };
  held = true;
  await submit('service=other | timechart count()');
  await expect(page.getByText('Loading snapshot visualization…')).toBeVisible();
  await expect(page.locator('.chart canvas')).toHaveCount(0);
  body = { ...countResult, columns: [col('host', 'string'), COUNT] };
  held = false;
  release?.();
  await expect(page.locator('.visualization .results-empty')).toHaveText(REFUSES.noTime);
  body = { ...countResult, rows: [], pagination: { limit: 50, offset: 0, returned: 0, total: 0 } };
  await submit('service=empty | timechart count()');
  await expect(page.locator('.visualization .results-empty')).toHaveText(REFUSES.empty);
  body = countResult;
  await submit('service=again | timechart count()');
  await expect(page.locator('.chart canvas')).toHaveCount(1);
  failed = true;
  await submit('service=failed | timechart count()');
  await expect(page.getByText('Snapshot query failed.', { exact: false })).toBeVisible();
  await expect(page.locator('.chart canvas')).toHaveCount(0);
  failed = false;
  await page.getByRole('button', { name: 'Retry snapshot' }).click();
  await expect(page.locator('.chart canvas')).toHaveCount(1);
});

test('live raw visualization explains its supported query and preserves live connection', async ({ page, request }) => {
  const opensBefore = (await (await request.get('/__ctl/state')).json()).sse.opens;
  await page.goto('/search?q=service%3Dnginx&mode=live');
  await page.getByRole('tab', { name: 'Visualization' }).click();
  await expect(page.getByText('Live event queries appear in Events.', { exact: false })).toBeVisible();
  await expect(page.locator('.chart canvas')).toHaveCount(0);
  expect(new URL(page.url()).searchParams.get('mode')).toBe('live');
  await expect.poll(async () => (await (await request.get('/__ctl/state')).json()).sse.opens).toBe(opensBefore + 1);
});

test('live aggregation waits, charts in Visualization and shows exact rows in Events', async ({ page, request }) => {
  await resetScenario(request, 'stream-chart');
  const streamRequest = page.waitForRequest(/\/api\/v1\/stream\?/);
  await page.goto('/search?q=service%3Dnginx%20%7C%20timechart%20count()&mode=live');
  const streamParams = new URL((await streamRequest).url()).searchParams;
  expect(streamParams.get('limit')).toBeNull();
  expect(streamParams.get('offset')).toBeNull();
  await expect(page.getByText('Waiting for the first live aggregation snapshot.')).toBeVisible();
  await page.getByRole('tab', { name: 'Visualization' }).click();
  await expect(page.getByText('Waiting for the first live aggregation snapshot.')).toBeVisible();
  await expect.poll(async () => (await (await request.get('/__ctl/state')).json()).sse.open).toBe(1);
  expect((await request.post('/__ctl/stream/frame', { data: { data: JSON.stringify({ columns: [TIME, COUNT], rows: [[snapshotTime(0), '2'], [snapshotTime(1), '4']] }) } })).ok()).toBe(true);
  await expect(page.locator('.chart canvas')).toHaveCount(1);
  await expect(page.locator('.visualization')).not.toContainText('were fetched');
  await page.getByRole('tab', { name: /^Events/ }).click();
  await expect(page.locator('.chart canvas')).toHaveCount(0);
  await expect(page.locator('.results-table tbody tr')).toHaveCount(2);
  await expect(page.locator('.results-table tbody tr').first()).toContainText('2026-09-01 00:00:00');
});

test('a grouped snapshot draws one series per group on the union of their buckets', async ({ page }) => {
  let rows: string[][] = [
    [snapshotTime(0), 'a', '2'], [snapshotTime(1), 'a', '3'],
    [snapshotTime(0), 'b', '4'], [snapshotTime(1), 'b', '5'],
  ];
  await page.route('**/api/v1/query', route => route.fulfill({ json: {
    columns: [TIME, col('host', 'string'), COUNT],
    rows,
    pagination: { limit: 50, offset: 0, returned: rows.length, total: rows.length },
  } }));
  const GROUPED = '/search?q=' + encodeURIComponent('service=nginx | timechart span=1m count() by host');
  await page.goto(GROUPED);
  await page.getByRole('tab', { name: 'Visualization' }).click();
  await expect(page.locator(`${SEL.chartHost} canvas`)).toHaveCount(1);
  await expect(page.locator(`${SEL.chartHost} .series-key`)).toHaveCount(2);
  await expect(page.locator(SEL.chartHost)).toHaveAttribute('data-series', '2');
  await expect(page.locator(SEL.chartHost)).toHaveAttribute('data-points', '2');
  await expect(page.locator(`${SEL.chartHost} .u-legend`)).toContainText('UTC');

  rows = [[snapshotTime(0), 'a', '2'], [snapshotTime(1), 'a', '3'], [snapshotTime(0), 'b', '4']];
  await page.goto('/search?q=' + encodeURIComponent('service=other | timechart span=1m count() by host'));
  await page.getByRole('tab', { name: 'Visualization' }).click();
  await expect(page.locator(`${SEL.chartHost} canvas`)).toHaveCount(1);
  await expect(page.locator(SEL.chartHost)).toHaveAttribute('data-series', '2');
  await expect(page.locator(SEL.chartHost)).toHaveAttribute('data-points', '2');
});

test('supported snapshot chart fits initial narrow viewport and resizes with its pane', async ({ page }) => {
  await page.route('**/api/v1/query', route => route.fulfill({ json: countResult }));
  await page.setViewportSize({ width: 320, height: 800 });
  // The roles come from the query, so a chart needs one that ends in a
  // timechart to have anything to draw.
  await page.goto('/search?q=' + encodeURIComponent('service=nginx | timechart count()'));
  await page.getByRole('tab', { name: 'Visualization' }).click();
  const fits = async () => page.locator('.chart').evaluate(host => {
    const plot = host.querySelector('.uplot')!;
    const style = getComputedStyle(host);
    return plot.getBoundingClientRect().width <= host.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight) + 1;
  });
  await expect(page.locator('.chart canvas')).toHaveCount(1);
  await expect.poll(fits).toBe(true);
  await page.setViewportSize({ width: 1440, height: 900 });
  await expect.poll(fits).toBe(true);
  await page.setViewportSize({ width: 320, height: 800 });
  await expect.poll(fits).toBe(true);
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
});

test('the deferred tip placement is skipped once the histogram unmounts', async ({ page, pageErrors }) => {
  await page.addInitScript(() => {
    const native = window.requestAnimationFrame.bind(window);
    const cancel = window.cancelAnimationFrame.bind(window);
    const held = new Map<number, FrameRequestCallback>();
    let next = -1;
    const w = window as any;
    w.__holdFrames = true;
    w.__heldFrames = () => held.size;
    // Each held callback runs from its own task, as a frame would, so a
    // throw reaches the page as an uncaught error and not the caller.
    w.__releaseFrames = () => {
      w.__holdFrames = false;
      const queued = [...held.values()];
      held.clear();
      for (const cb of queued) setTimeout(() => cb(performance.now()), 0);
    };
    window.requestAnimationFrame = (cb: FrameRequestCallback) => {
      if (!w.__holdFrames) return native(cb);
      const id = next--;
      held.set(id, cb);
      return id;
    };
    window.cancelAnimationFrame = (id: number) => {
      if (id < 0) held.delete(id);
      else cancel(id);
    };
  });
  const panics: string[] = [];
  page.on('console', msg => { if (/panicked/.test(msg.text())) panics.push(msg.text()); });
  await page.route('**/api/v1/query', route => route.fulfill({ json: histogramResult('two-errors') }));
  await page.goto('/search?q=service%3Dnginx');
  await expect(page.locator('.histo .bar')).toHaveCount(48);
  expect(await page.evaluate(() => (window as any).__heldFrames()), 'the placement is queued').toBeGreaterThan(0);

  await page.getByRole('tab', { name: 'Visualization' }).click();
  await expect(page.locator('.histo')).toHaveCount(0);

  await page.evaluate(() => (window as any).__releaseFrames());
  // Tasks queued after the released ones run after them, so once this
  // resolves every held callback has run.
  await page.evaluate(() => new Promise(resolve => setTimeout(() => resolve(null), 0)));
  expect(panics).toEqual([]);
  expect(pageErrors.errors.map(e => e.message)).toEqual([]);
});

test('rejected live aggregation reports failure and can retry', async ({ page, request }) => {
  await resetScenario(request, 'stream-chart');
  let failed = true;
  await page.route('**/api/v1/stream?*', route => failed
    ? route.fulfill({ status: 400, json: { error: 'unsupported stream pipeline' } })
    : route.continue());
  await page.goto('/search?q=service%3Dnginx%20%7C%20pivot%20count()%20on%20status%20by%20host&mode=live');
  await page.getByRole('tab', { name: 'Visualization' }).click();
  await expect(page.getByText('Live stream unavailable.', { exact: false })).toBeVisible();
  await expect(page.getByText('Waiting for the first live aggregation snapshot.')).toHaveCount(0);
  failed = false;
  await page.getByRole('button', { name: 'Retry live stream' }).click();
  await expect(page.getByText('Live stream unavailable.', { exact: false })).toHaveCount(0);
  await expect.poll(async () => (await (await request.get('/__ctl/state')).json()).sse.open).toBe(1);
});


test('malformed live snapshots clear stale charts and valid snapshots recover', async ({ page, request }) => {
  await resetScenario(request, 'stream-chart');
  const priorOpens = (await (await request.get('/__ctl/state')).json()).sse.opens;
  await trackIntervals(page);
  await page.goto('/search?q=service%3Dnginx%20%7C%20timechart%20count()&mode=live');
  await page.getByRole('tab', { name: 'Visualization' }).click();
  await expect.poll(async () => (await (await request.get('/__ctl/state')).json()).sse.open).toBe(1);
  const send = async (data: string) => expect((await request.post('/__ctl/stream/frame', { data: { data } })).ok()).toBe(true);
  const valid = JSON.stringify({ columns: [TIME, COUNT], rows: [[snapshotTime(0), '2']] });
  await send(valid);
  await expect(page.locator('.chart canvas')).toHaveCount(1);
  await send('{');
  await expect(page.getByText('Live stream returned an unreadable snapshot.', { exact: false })).toBeVisible();
  await expect(page.getByText('Waiting for the first live aggregation snapshot.')).toHaveCount(0);
  await expect(page.locator('.chart canvas')).toHaveCount(0);
  await send(valid);
  await expect(page.locator('.chart canvas')).toHaveCount(1);
  await expect(page.getByRole('button', { name: 'Retry live stream' })).toHaveCount(0);
  await send(JSON.stringify({ columns: [COUNT, COUNT], rows: [] }));
  await expect(page.getByText('Live stream returned an unreadable snapshot.', { exact: false })).toBeVisible();
  await page.getByRole('button', { name: 'Retry live stream' }).click();
  await expect.poll(async () => (await (await request.get('/__ctl/state')).json()).sse.opens).toBe(priorOpens + 2);
  expect(await intervalCount(page, 16)).toBe(1);
  await expect(page.getByText('Waiting for the first live aggregation snapshot.')).toBeVisible();
  await send(valid);
  await expect(page.locator('.chart canvas')).toHaveCount(1);
  await page.locator('a[href="/search/history"]').first().click();
  await expect.poll(async () => (await (await request.get('/__ctl/state')).json()).sse.open).toBe(0);
  expect(await intervalCount(page, 16)).toBe(0);
});

test('disconnected live charts show reconnecting and recover on a fresh snapshot', async ({ page, request }) => {
  await resetScenario(request, 'stream-chart');
  const priorOpens = (await (await request.get('/__ctl/state')).json()).sse.opens;
  let attempts = 0;
  let release: (() => void) | undefined;
  await page.route('**/api/v1/stream?*', async route => {
    attempts += 1;
    if (attempts > 1) await new Promise<void>(resolve => { release = resolve; });
    await route.continue();
  });
  await page.goto('/search?q=service%3Dnginx%20%7C%20timechart%20count()&mode=live');
  await page.getByRole('tab', { name: 'Visualization' }).click();
  await expect.poll(async () => (await (await request.get('/__ctl/state')).json()).sse.open).toBe(1);
  const send = async () => expect((await request.post('/__ctl/stream/frame', { data: { data: JSON.stringify({ columns: [TIME, COUNT], rows: [[snapshotTime(0), '2']] }) } })).ok()).toBe(true);
  await send();
  await expect(page.locator('.chart canvas')).toHaveCount(1);
  expect((await request.post('/__ctl/stream/drop')).ok()).toBe(true);
  await expect(page.getByText('Live stream disconnected.', { exact: false })).toBeVisible();
  await expect(page.locator('.chart canvas')).toHaveCount(0);
  await expect.poll(() => !!release).toBe(true);
  release?.();
  await expect.poll(async () => (await (await request.get('/__ctl/state')).json()).sse.opens).toBe(priorOpens + 2);
  await expect(page.getByText('Waiting for the first live aggregation snapshot.')).toBeVisible();
  await send();
  await expect(page.locator('.chart canvas')).toHaveCount(1);
});


test('live chart updates data and series while its supported hint stays unchanged', async ({ page, request }) => {
  await resetScenario(request, 'stream-chart');
  await page.goto('/search?q=service%3Dnginx%20%7C%20timechart%20count()&mode=live');
  await page.getByRole('tab', { name: 'Visualization' }).click();
  await expect.poll(async () => (await (await request.get('/__ctl/state')).json()).sse.open).toBe(1);
  const send = async (columns: { name: string, type: string }[], rows: string[][]) => {
    expect((await request.post('/__ctl/stream/frame', { data: { data: JSON.stringify({ columns, rows }) } })).ok()).toBe(true);
  };
  await send([TIME, COUNT], [[snapshotTime(0), '2']]);
  const canvas = page.locator('.chart canvas');
  await expect(canvas).toHaveCount(1);
  const before = await canvas.evaluate(node => (node as HTMLCanvasElement).toDataURL());
  await send([TIME, COUNT], [[snapshotTime(0), '20'], [snapshotTime(1), '4']]);
  await expect.poll(() => canvas.evaluate(node => (node as HTMLCanvasElement).toDataURL())).not.toBe(before);
  await send([TIME, COUNT, col('total', 'integer')], [[snapshotTime(0), '2', '3']]);
  await expect(page.locator('.u-legend')).toContainText('total');
  await expect(canvas).toHaveCount(1);
  await expect(page.locator('.chart-note')).toBeVisible();
});
