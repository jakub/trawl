// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { APIRequestContext, Locator, Page } from '@playwright/test';
import { readFileSync } from 'node:fs';
import { test, expect } from '../fixtures';
import { SEL } from '../selectors';

async function state(request: APIRequestContext) {
  return (await request.get('/__ctl/state')).json();
}
async function setup(request: APIRequestContext, scenario: string, options = {}) {
  // Counters survive resets. Wait for the previous page's socket to close;
  // a leaked connection must fail here instead of being reset to zero.
  await expect.poll(async () => (await state(request)).dashboard.open).toBe(0);
  const baseline = (await state(request)).dashboard.opens;
  await request.post('/__ctl/reset', { data: { scenario, ...options } });
  return baseline;
}
async function rows(page: Page) {
  await expect(page.locator(SEL.healthRow)).toHaveCount(4);
  await expect(page.locator(SEL.healthOwnRow)).toHaveCount(2);
}
async function diagnosticPhase(page: Page, label: string) {
  await expect(page.locator(SEL.healthDiagnosticState)).toHaveText([label, label, label]);
}

async function fact(section: Locator, label: string, value: string) {
  const row = section.locator('dl > div').filter({ has: section.page().locator('dt', { hasText: new RegExp(`^${label}$`) }) });
  await expect(row.locator('dd')).toHaveText(value);
}

async function confirm(page: Page, id = 101) {
  await page.locator(`${SEL.healthRow}[data-query-id="${id}"]`).getByRole('button', { name: 'Cancel', exact: true }).click();
  const dialog = page.locator(SEL.healthConfirm);
  await expect(dialog).toBeVisible();
  return dialog;
}

test('query text is inert and Cancel is a separate keyboard action with confirmation', async ({ page, request }) => {
  await setup(request, 'health-cancel');
  await page.goto('/settings/health');
  await rows(page);
  const row = page.locator(`${SEL.healthRow}[data-query-id="101"]`);
  await row.getByRole('cell').first().click();
  await expect(page.locator(SEL.healthConfirm)).toHaveCount(0);
  expect((await state(request)).cancelRequests).toEqual([]);
  const cancel = row.getByRole('button', { name: 'Cancel', exact: true });
  await cancel.focus();
  await expect(cancel).toBeFocused();
  await page.keyboard.press('Enter');
  await expect(page.locator(SEL.healthConfirm)).toBeVisible();
  expect((await state(request)).cancelRequests).toEqual([]);
  await page.keyboard.press('Escape');
  await expect(page.locator(SEL.healthConfirm)).toHaveCount(0);
});

test('a delayed refresh cannot restore an active query after a newer empty report', async ({ page, request }) => {
  await setup(request, 'health-cancel');
  let reads = 0;
  let release!: () => void;
  const held = new Promise<void>(resolve => { release = resolve; });
  let delivered!: () => void;
  const delivery = new Promise<void>(resolve => { delivered = resolve; });
  await page.route('**/api/v1/queries', async route => {
    const read = ++reads;
    const response = await route.fetch();
    if (read === 2) {
      await held;
      await route.fulfill({ response });
      delivered();
    } else if (read >= 3) {
      await route.fulfill({ response, json: { active: [], recent: [], retained: [] } });
    } else {
      await route.fulfill({ response });
    }
  });
  await page.goto('/settings/health');
  await rows(page);
  await page.locator(SEL.healthQueriesRefresh).click();
  await expect.poll(() => reads).toBe(2);
  await page.locator(SEL.healthQueriesRefresh).click();
  await expect(page.locator(SEL.healthQueries)).toContainText('No active or recent queries.');
  release();
  await delivery;
  await page.evaluate(() => new Promise<void>(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
  await expect(page.locator(SEL.healthQueries)).toContainText('No active or recent queries.');
  await expect(page.locator(SEL.healthRow)).toHaveCount(0);
  await expect(page.locator(SEL.healthQueries).getByRole('button', { name: 'Cancel', exact: true })).toHaveCount(0);
  expect((await state(request)).cancelRequests).toEqual([]);
});

test('a delayed health failure cannot replace a newer healthy report', async ({ page, request }) => {
  await setup(request, 'health-viewer');
  let armed = false;
  let reads = 0;
  let release!: () => void;
  const held = new Promise<void>(resolve => { release = resolve; });
  let delivered!: () => void;
  const delivery = new Promise<void>(resolve => { delivered = resolve; });
  await page.route('**/api/v1/health', async route => {
    const read = armed ? ++reads : 0;
    const response = await route.fetch();
    if (read === 1) {
      await held;
      await route.fulfill({ status: 502, json: { error: 'old report failed' } });
      delivered();
    } else {
      await route.fulfill({ response });
    }
  });
  await page.goto('/settings/health');
  const health = page.locator(SEL.healthSection);
  await expect(health.getByRole('heading')).toHaveText('Server is healthy');
  armed = true;
  await page.locator(SEL.healthRefresh).click();
  await expect.poll(() => reads).toBe(1);
  await page.locator(SEL.healthRefresh).click();
  await expect.poll(() => reads).toBe(2);
  await expect(health.getByRole('heading')).toHaveText('Server is healthy');
  release();
  await delivery;
  await page.evaluate(() => new Promise<void>(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
  await expect(health.getByRole('heading')).toHaveText('Server is healthy');
  await expect(health.getByRole('alert')).toHaveCount(0);
});

test('non-admin request silence: health 200 and queries without admin traffic or DOM', async ({ page, request }) => {
  await setup(request, 'health-viewer');
  await page.goto('/settings/health');
  await expect(page.locator(SEL.healthSection)).toContainText('health-fixture-163');
  await expect(page.locator(SEL.healthSection)).toContainText('duckdb');
  await expect(page.locator(SEL.healthSection)).toContainText('auth_db');
  await expect(page.locator(SEL.healthSection)).toContainText('storage_db');
  await rows(page);
  await page.locator(SEL.healthRefresh).click();
  await expect.poll(async () => (await state(request)).healthHits.health).toBeGreaterThanOrEqual(2);
  // Allow effects and the stub's reconnect interval to run before proving silence.
  await page.waitForTimeout(350);
  const hits = (await state(request)).healthHits;
  expect(hits.stats ?? 0, 'non-admin must not request stats').toBe(0);
  expect(hits.dashboard ?? 0, 'non-admin must not request dashboard').toBe(0);
  expect(hits.stream ?? 0, 'non-admin must not request dashboard stream').toBe(0);
  await expect(page.locator(SEL.healthCapacity)).toHaveCount(0);
  await expect(page.locator(SEL.healthLive)).toHaveCount(0);
  await expect(page.locator(SEL.healthDiagnostics)).toHaveCount(0);
  await expect(page.locator(SEL.healthFooterWal)).toHaveCount(0);
  await expect(page.locator(SEL.healthQueries).getByRole('button', { name: 'Cancel', exact: true })).toHaveCount(0);
});

test('health 503 renders the named failed subsystem', async ({ page, request }) => {
  await setup(request, 'health-degraded');
  const healthResponse = page.waitForResponse(r => r.url().endsWith('/api/v1/health') && r.status() === 503);
  await page.goto('/settings/health');
  await healthResponse;
  const health = page.locator(SEL.healthSection);
  await expect(health.getByRole('heading')).toHaveText('Server is unavailable');
  for (const [name, value] of [
    ['duckdb', 'error'],
    ['auth_db', 'Healthy'],
    ['storage_db', 'Healthy'],
    ['data_path', 'Healthy'],
  ]) {
    // The key sits in a span inside the dt, so the row is the
    // nearest ancestor div rather than the matched node's parent.
    await expect(
      health.getByText(name, { exact: true }).locator('xpath=ancestor::div[1]').locator('dd'),
    ).toHaveText(value);
  }
  await expect(health).toContainText('health-fixture-163');
});

test('admin shares one stream with the footer across direct navigation, away, Back and Forward', async ({ page, request }) => {
  const baseline = await setup(request, 'health-admin');
  await page.goto('/settings/health');
  await expect(page.locator(SEL.healthLiveState)).toHaveText('Live');
  await expect(page.locator(SEL.healthCapacity)).toContainText('1,234');
  await expect(page.locator(SEL.healthFooterHot)).toContainText('731');
  await expect.poll(async () => (await state(request)).dashboard.open).toBe(1);
  await page.evaluate(() => { (window as any).__healthNavigation = true; });
  await page.locator(SEL.healthAwayLink).click();
  await expect(page).toHaveURL(/\/search\/schema$/);
  await page.goBack();
  await expect(page.locator(SEL.healthPage)).toBeVisible();
  await page.goForward();
  await expect(page).toHaveURL(/\/search\/schema$/);
  await page.goBack();
  await expect(page.locator(SEL.healthLiveState)).toHaveText('Live');
  expect(await page.evaluate(() => (window as any).__healthNavigation)).toBe(true);
  const counts = (await state(request)).dashboard;
  expect(counts.open).toBe(1);
  expect(counts.opens - baseline).toBe(1);
  expect(counts.max).toBe(1);
});

test('manual refresh re-reads health and capacity, with a separate queries refresh', async ({ page, request }) => {
  await setup(request, 'health-admin');
  await page.goto('/settings/health');
  await expect(page.locator(SEL.healthLiveState)).toHaveText('Live');
  await rows(page);
  const before = (await state(request)).healthHits;
  await page.locator(SEL.healthRefresh).click();
  await expect.poll(async () => (await state(request)).healthHits.stats).toBe(before.stats + 1);
  await expect.poll(async () => (await state(request)).healthHits.health).toBe(before.health + 1);
  await page.locator(SEL.healthQueriesRefresh).click();
  await expect.poll(async () => (await state(request)).healthHits.queries).toBe(before.queries + 1);
});

test('Health rail points to the real page', async ({ page, request }) => {
  await setup(request, 'health-viewer');
  await page.goto('/settings');
  await expect(page.locator(SEL.railHealthLink)).toHaveAttribute('href', '/settings/health');
  await page.locator(SEL.railHealthLink).click();
  await expect(page).toHaveURL(/\/settings\/health$/);
  await expect(page.locator(SEL.healthPage)).toBeVisible();
});

test('bootstrap 503 waits and recovers on the first stream snapshot', async ({ page, request }) => {
  await setup(request, 'health-admin', { dashboardHold: true, dashboardBootstrap: 'waiting' });
  await page.goto('/settings/health');
  await expect(page.locator(SEL.healthLiveState)).toHaveText('Waiting for first snapshot');
  await expect.poll(async () => (await state(request)).dashboard.open).toBe(1);
  await request.post('/__ctl/dashboard/release');
  await expect(page.locator(SEL.healthLiveState)).toHaveText('Live');
  await expect(page.locator(SEL.healthLive)).toContainText('731');
});

test('a dropped stream is stale until fresh data arrives', async ({ page, request }) => {
  await setup(request, 'health-admin');
  await page.goto('/settings/health');
  await expect(page.locator(SEL.healthLiveState)).toHaveText('Live');
  await request.post('/__ctl/dashboard/drop');
  await expect(page.locator(SEL.healthLiveState)).toHaveText('Stale; reconnecting');
  await expect(page.locator(SEL.healthFooterHot)).toHaveCount(0);
  await expect.poll(async () => (await state(request)).dashboard.open).toBe(1);
  await expect(page.locator(SEL.healthLiveState)).toHaveText('Stale; reconnecting');
  await request.post('/__ctl/dashboard/release');
  await expect(page.locator(SEL.healthLiveState)).toHaveText('Live');
});

test('a late bootstrap cannot replace an authoritative stream snapshot', async ({ page, request }) => {
  await setup(request, 'health-admin', { dashboardBootstrap: 'held' });
  await page.goto('/settings/health');
  await expect(page.locator(SEL.healthLiveState)).toHaveText('Live');
  await expect(page.locator(SEL.healthLive)).toContainText('731');
  await expect.poll(async () => (await state(request)).dashboard.pending).toBe(1);
  const reply = await request.post('/__ctl/dashboard/bootstrap-release');
  expect((await reply.json()).count).toBe(1);
  await page.waitForTimeout(250);
  await expect(page.locator(SEL.healthLiveState)).toHaveText('Live');
  await expect(page.locator(SEL.healthLive)).toContainText('731');
  await expect(page.locator(SEL.healthLive)).not.toContainText('old-bootstrap-host');
});

for (const identity of ['health-no-query', 'health-admin-no-query']) {
  test(`${identity} does not fetch or render queries without query permission`, async ({ page, request }) => {
    await setup(request, identity);
    await page.goto('/settings/health');
    await expect(page.locator(SEL.healthSection)).toBeVisible();
    await page.waitForTimeout(250);
    expect((await state(request)).healthHits.queries ?? 0).toBe(0);
    await expect(page.locator(SEL.healthQueries)).toHaveCount(0);
  });
}

for (const [identity, ids] of [['health-viewer', []], ['health-cancel', [101]], ['health-admin', [101, 102]]] as const) {
  test(`${identity} cancel authority covers only active queries by own flag`, async ({ page, request }) => {
    await setup(request, identity);
    await page.goto('/settings/health');
    await rows(page);
    for (const id of [101, 102, 201, 202]) {
      const row = page.locator(`${SEL.healthRow}[data-query-id="${id}"]`);
      const [label, tone] = id < 200 ? ['Running', 'info']
        : id === 201 ? ['Succeeded', 'success'] : ['Timed out', 'danger'];
      await expect(row.locator('.bdg')).toHaveText(label);
      await expect(row.locator('.bdg')).toHaveClass(`bdg ${tone}`);
      await expect(row.getByRole('button', { name: 'Cancel', exact: true })).toHaveCount((ids as readonly number[]).includes(id) ? 1 : 0);
    }
  });
}

test('confirmation sends one DELETE and reports the accepted request', async ({ page, request }) => {
  await setup(request, 'health-cancel');
  await page.goto('/settings/health');
  await rows(page);
  let dialog = await confirm(page);
  expect((await state(request)).cancelRequests).toEqual([]);
  await page.keyboard.press('Escape');
  await expect(dialog).toHaveCount(0);
  expect((await state(request)).cancelRequests).toEqual([]);
  dialog = await confirm(page);
  await dialog.getByRole('button', { name: 'Cancel query', exact: true }).click();
  await expect(page.locator(SEL.healthQueries)).toContainText('Cancellation requested');
  await page.waitForTimeout(250);
  expect((await state(request)).cancelRequests).toEqual([101]);
});

for (const [outcome, message] of [['finished', 'No work was cancelled'], ['unknown', 'Cancellation outcome unknown. Refresh queries before trying again.']]) {
  test(`cancel ${outcome} is not success`, async ({ page, request }) => {
    await setup(request, 'health-cancel', { cancelOutcome: outcome });
    await page.goto('/settings/health');
    await rows(page);
    const dialog = await confirm(page);
    await dialog.getByRole('button', { name: 'Cancel query', exact: true }).click();
    await expect(page.locator(SEL.healthQueries)).toContainText(message);
    await expect(page.locator(SEL.healthQueries)).not.toContainText('Cancellation requested');
    expect((await state(request)).cancelRequests).toEqual([101]);
  });
}

test('leaving the authenticated shell closes its dashboard stream without reconnecting', async ({ page, request }) => {
  await setup(request, 'health-admin');
  await page.goto('/settings/health');
  await expect(page.locator(SEL.healthLiveState)).toHaveText('Live');
  await page.goto('/login');
  await expect.poll(async () => (await state(request)).dashboard.open).toBe(0);
  const opens = (await state(request)).dashboard.opens;
  await page.waitForTimeout(650);
  expect((await state(request)).dashboard.opens).toBe(opens);
});

// Observe real browser error delivery. The counter advances in the native
// EventSource event, not when the control server merely sends a response.
async function observeDashboardErrors(page: Page) {
  await page.addInitScript(() => {
    const NativeEventSource = window.EventSource;
    (window as any).__healthStreamErrors = [];
    window.EventSource = class extends NativeEventSource {
      constructor(url: string | URL, options?: EventSourceInit) {
        super(url, options);
        if (String(url).includes('/dashboard/stream')) {
          this.addEventListener('error', () => {
            (window as any).__healthStreamErrors.push(this.readyState);
          });
        }
      }
    };
  });
}

async function afterDashboardError(page: Page, readyState: number) {
  await expect.poll(() => page.evaluate(() => (window as any).__healthStreamErrors)).toContain(readyState);
  await page.evaluate(() => new Promise<void>(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
}

test('regression: no snapshot plus bootstrap 503 stays waiting across stream reconnect', async ({ page, request }) => {
  const baseline = await setup(request, 'health-admin', { dashboardHold: true, dashboardBootstrap: 'waiting' });
  await observeDashboardErrors(page);
  await page.goto('/settings/health');
  await expect(page.locator(SEL.healthLiveState)).toHaveText('Waiting for first snapshot');
  await expect.poll(async () => (await state(request)).dashboard.open).toBe(1);
  await request.post('/__ctl/dashboard/drop');
  await afterDashboardError(page, 0);
  await expect.poll(async () => (await state(request)).dashboard.opens).toBe(baseline + 2);
  await expect(page.locator(SEL.healthLiveState)).toHaveText('Waiting for first snapshot');
  await expect(page.locator(SEL.healthFooterHot)).toHaveCount(0);
  await request.post('/__ctl/dashboard/release');
  await expect(page.locator(SEL.healthLiveState)).toHaveText('Live');
  await expect(page.locator(SEL.healthLive)).toContainText('731');
});

test('regression: bootstrap 403 stays forbidden after a later terminal stream failure', async ({ page, request }) => {
  await setup(request, 'health-admin', { dashboardBootstrap: 'forbidden', dashboardTerminalHold: true });
  await observeDashboardErrors(page);
  await page.goto('/settings/health');
  await expect(page.locator(SEL.healthLiveState)).toHaveText('Forbidden');
  await expect.poll(async () => (await state(request)).dashboard.terminalPending).toBe(1);
  const release = await request.post('/__ctl/dashboard/terminal-release');
  expect((await release.json()).count).toBe(1);
  await afterDashboardError(page, 2);
  await expect(page.locator(SEL.healthLiveState)).toHaveText('Forbidden');
  await expect(page.locator(SEL.healthFooterHot)).toHaveCount(0);
});

test('query-only readers can focus and scroll the queries table with the keyboard', async ({ page, request }) => {
  await setup(request, 'health-viewer');
  await page.route('**/api/v1/queries', async route => {
    const response = await route.fetch();
    const body = await response.json();
    body.active[0].user = 'queryreader'.repeat(12);
    await route.fulfill({ response, json: body });
  });
  await page.setViewportSize({ width: 640, height: 900 });
  await page.goto('/settings/health');
  await rows(page);
  await expect(page.locator(SEL.healthQueries).getByRole('button', { name: 'Cancel', exact: true })).toHaveCount(0);
  const region = page.locator(SEL.healthQueryScroll);
  await expect(region).toBeVisible();
  await expect(region).toHaveAttribute('role', 'region');
  await expect(page.getByRole('region', { name: 'Queries', exact: true })).toHaveCount(1);
  await expect(page.getByRole('region', { name: 'Queries table', exact: true })).toHaveCount(1);
  await expect(region).toHaveAccessibleName('Queries table');
  await expect.poll(() => region.evaluate(el => el.scrollWidth > el.clientWidth)).toBe(true);
  await expect(page.locator(SEL.healthQueries).getByText('Scroll horizontally for more columns.', { exact: true })).toBeVisible();
  await page.locator(SEL.healthQueriesRefresh).focus();
  await page.keyboard.press('Tab');
  await expect(region).toBeFocused();
  expect(await region.evaluate(el => {
    const style = getComputedStyle(el);
    return style.outlineStyle !== 'none' && Number.parseFloat(style.outlineWidth) > 0;
  })).toBe(true);
  await page.keyboard.press('ArrowRight');
  await expect.poll(() => region.evaluate(el => el.scrollLeft)).toBeGreaterThan(0);
});

test('a late bootstrap from a prior identity cannot replace new diagnostic facts', async ({ page, request }) => {
  await setup(request, 'health-admin');
  let identityName = 'previous-admin';
  await page.route('**/api/auth/me', async route => {
    const response = await route.fetch();
    await route.fulfill({ response, json: { ...(await response.json()), name: identityName } });
  });
  let releaseOld!: () => void;
  const held = new Promise<void>(resolve => { releaseOld = resolve; });
  let oldSeen = false;
  let released = false;
  let first = true;
  await page.route('**/api/v1/dashboard', async route => {
    if (!first) { await route.continue(); return; }
    first = false;
    const response = await route.fetch();
    const body = await response.json();
    body.ingest_rejected = 888888;
    body.wal_files = 777777;
    oldSeen = true;
    await held;
    await route.fulfill({ response, json: body });
    released = true;
  });
  try {
    await page.goto('/settings/health');
    await diagnosticPhase(page, 'Live');
    await expect.poll(() => oldSeen).toBe(true);
    await page.evaluate(() => { (window as any).__identitySameDocument = true; });
    const navigateInApp = async (href: string) => page.evaluate(href => {
      const link = document.createElement('a');
      link.href = href;
      document.body.append(link);
      link.click();
      link.remove();
    }, href);
    // Router navigation drops the old shell without dropping the document or
    // its pending fetch. A full page reload would not exercise alive cleanup.
    await navigateInApp('/login');
    await expect(page).toHaveURL(/\/login$/);
    await expect.poll(async () => (await state(request)).dashboard.open).toBe(0);
    identityName = 'next-admin';
    await setup(request, 'health-admin', { dashboardSnapshot: { ingest_rejected: 909, wal_files: 303 } });
    await navigateInApp('/settings/health');
    await diagnosticPhase(page, 'Live');
    expect(await page.evaluate(() => (window as any).__identitySameDocument)).toBe(true);
    await fact(page.locator(SEL.healthIngestion), 'HTTP rejected events', '909');
    const lateResponse = page.waitForResponse(async response => response.url().endsWith('/api/v1/dashboard') && response.status() === 200 && (await response.json()).ingest_rejected === 888888);
    releaseOld();
    await lateResponse;
    await expect.poll(() => released).toBe(true);
    await page.evaluate(() => new Promise<void>(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
    await fact(page.locator(SEL.healthIngestion), 'HTTP rejected events', '909');
    await fact(page.locator(`${SEL.healthStorage} [data-source="wal"]`), 'Files', '303');
    await expect(page.locator(SEL.healthDiagnostics)).not.toContainText('888888');
    await expect(page.locator(SEL.healthDiagnostics)).not.toContainText('777777');
    expect((await state(request)).dashboard.open).toBe(1);
  } finally {
    releaseOld();
  }
});

test('the connected label names no version until health returns one', async ({ page, request }) => {
  await setup(request, 'health-viewer');
  let release!: () => void;
  const held = new Promise<void>(resolve => { release = resolve; });
  let intercepted!: () => void;
  const interception = new Promise<void>(resolve => { intercepted = resolve; });
  await page.route('**/api/v1/health', async route => {
    // Fetch first so the harness counter still sees the request.
    const response = await route.fetch();
    intercepted();
    await held;
    await route.fulfill({ response });
  });
  try {
    await page.goto('/search');
    await interception;
    const host = new URL(page.url()).host;
    const label = page.locator(SEL.statusLabel);
    await expect(label).toHaveText(`Connected (${host})`);
    release();
    await expect(label).toHaveText(`Connected (${host} vhealth-fixture-163)`);
    expect((await state(request)).healthHits.health).toBe(1);
  } finally {
    release();
  }
});

test('the connected label keeps the host alone when health fails', async ({ page, request }) => {
  await setup(request, 'health-viewer');
  let failed = false;
  // 502, not 503: a 503 body parses as a health report.
  await page.route('**/api/v1/health', async route => {
    await route.fulfill({ status: 502, json: { error: 'upstream unavailable' } });
    failed = true;
  });
  await page.goto('/search');
  await expect.poll(() => failed).toBe(true);
  const host = new URL(page.url()).host;
  const label = page.locator(SEL.statusLabel);
  // The label reads the same while pending, so wait for the settled failure.
  await expect(label).toHaveAttribute('data-health', 'error');
  await expect(label).toHaveText(`Connected (${host})`);
});

test('ingest refusal shows an amber chip and keeps the session connected', async ({ page, request }) => {
  await setup(request, 'health-ingest-refusing');
  await page.goto('/search');
  const host = new URL(page.url()).host;
  const chip = page.locator(SEL.statusIngestRefusing);
  await expect(chip).toBeVisible();
  await expect(chip).toHaveText('Ingest refusing');
  const label = page.locator(SEL.statusLabel);
  await expect(label).toHaveText(`Connected (${host} vhealth-fixture-163)`);
  await expect(label).toHaveAttribute('data-health', 'ok');
  await expect(page.locator('.auth-notice')).toHaveCount(0);
  await expect(page).toHaveURL(/\/search/);

  await page.goto('/settings/health');
  const health = page.locator(SEL.healthSection);
  await expect(health.getByRole('heading')).toHaveText('Server is degraded');
  const capacity = health.locator(SEL.healthCheck).filter({ hasText: 'Ingest capacity' });
  await expect(capacity.locator('.health-check-key')).toHaveText('ingest_capacity');
  const badge = capacity.locator('dd .bdg');
  await expect(badge).toHaveText('Refusing');
  await expect(badge).toHaveClass(/\bwarn\b/);
  await expect(capacity.locator('dd')).not.toHaveClass(/health-check-error/);
  await expect(chip).toBeVisible();
  await expect(page.locator(SEL.statusLabel)).toHaveText(`Connected (${host} vhealth-fixture-163)`);
});

test('the footer re-reads health every 30 s, one read at a time, and the chip clears', async ({ page, request }) => {
  await setup(request, 'health-ingest-refusing');
  await page.clock.install();
  let reads = 0;
  let inFlight = 0;
  let maxInFlight = 0;
  let release!: () => void;
  const held = new Promise<void>(resolve => { release = resolve; });
  await page.route('**/api/v1/health', async route => {
    const read = ++reads;
    inFlight += 1;
    maxInFlight = Math.max(maxInFlight, inFlight);
    try {
      const response = await route.fetch();
      if (read === 1) {
        await route.fulfill({ response });
        return;
      }
      if (read === 2) await held;
      const body = await response.json();
      body.status = 'ok';
      body.checks.ingest_capacity = 'ok';
      await route.fulfill({ response, json: body });
    } finally {
      inFlight -= 1;
    }
  });
  try {
    await page.goto('/search');
    const chip = page.locator(SEL.statusIngestRefusing);
    await expect(chip).toBeVisible();
    expect(reads).toBe(1);

    await page.clock.fastForward(30_000);
    await expect.poll(() => reads).toBe(2);
    await page.clock.fastForward(90_000);
    await page.evaluate(() => new Promise<void>(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
    expect(reads).toBe(2);
    await expect(chip).toBeVisible();

    release();
    await expect(chip).toHaveCount(0);
    await expect(page.locator(SEL.statusLabel)).toHaveAttribute('data-health', 'ok');

    await page.clock.fastForward(30_000);
    await expect.poll(() => reads).toBe(3);
    await expect(chip).toHaveCount(0);
    expect(maxInFlight).toBe(1);
  } finally {
    release();
  }
});


const capacity = (name: string) => JSON.parse(readFileSync(`${__dirname}/../harness/wire/health-capacity-${name}.json`, 'utf8'));

test('Disk and retention renders observed capacity readings for admin', async ({ page, request }) => {
  await setup(request, 'health-admin', { dashboardSnapshot: capacity('complete') });
  await page.goto('/settings/health');
  await diagnosticPhase(page, 'Live');
  const disk = page.locator(SEL.healthDisk);
  await expect(disk.getByRole('heading', { name: 'Disk and retention', exact: true })).toBeVisible();
  await expect(disk).toContainText('Observed: 7 days, 2026-09-19 to 2026-09-25.');
});
