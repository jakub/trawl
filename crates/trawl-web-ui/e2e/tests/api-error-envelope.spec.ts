// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { Locator, Page, Route } from '@playwright/test';
import { test, expect, resetScenario } from '../fixtures';
import { SEL, COPY } from '../selectors';

type Reply = Parameters<Route['fulfill']>[0];

const REFUSAL = 'Trawl is rebuilding its catalog; try again in a minute.';
const RAW_HTML = 'RAW-HTML-SENTINEL upstream stack at /srv/trawl/worker.rs';
const RAW_UNKNOWN = 'RAW-UNKNOWN-CODE-SENTINEL';

const envelope = (status: number, code: string, message: string): Reply =>
  ({ status, json: { error: { code, message } } });
const refusal = envelope(503, 'service_unavailable', REFUSAL);
const htmlPage: Reply = {
  status: 500,
  contentType: 'text/html; charset=utf-8',
  body: `<!doctype html><html><body><h1>Internal Server Error</h1><p>${RAW_HTML}</p></body></html>`,
};
const unknownCode = envelope(503, 'flux_capacitor_offline', RAW_UNKNOWN);

async function expectNoRawText(page: Page) {
  for (const raw of [RAW_HTML, RAW_UNKNOWN, 'Internal Server Error', 'flux_capacitor_offline']) {
    await expect(page.locator('body')).not.toContainText(raw);
    expect(await page.content()).not.toContain(raw);
  }
}

async function failReads(page: Page, pathname: string, reply: Reply) {
  await page.route(url => url.pathname === pathname, route =>
    route.request().method() === 'GET' ? route.fulfill(reply) : route.fallback());
}

const reads = [
  {
    name: 'history',
    path: '/api/v1/history',
    open: '/search/history',
    scenario: 'default',
    shown: (page: Page) => page.locator(SEL.historyPage).locator('.load-hint.error'),
    says: (detail: string) => `Couldn't load history: ${detail}`,
  },
  {
    name: 'health capacity',
    path: '/api/v1/stats',
    open: '/settings/health',
    scenario: 'health-admin',
    shown: (page: Page) => page.locator(SEL.healthCapacity).getByRole('alert'),
    says: (detail: string) => detail === REFUSAL
      ? `Report unavailable: ${detail}`
      : `Report unavailable, ${detail}. Refresh to try again.`,
  },
] as const;

for (const read of reads) {
  test(`a ${read.name} refusal shows the server's sentence`, async ({ page, request }) => {
    await resetScenario(request, read.scenario);
    await failReads(page, read.path, refusal);
    await page.goto(read.open);
    await expect(read.shown(page)).toContainText(read.says(REFUSAL));
    await expect(page).toHaveURL(url => url.pathname === read.open);
  });

  test(`a ${read.name} failure with an HTML error page reads as generic copy without its raw text`, async ({ page, request }) => {
    await resetScenario(request, read.scenario);
    await failReads(page, read.path, htmlPage);
    await page.goto(read.open);
    await expect(read.shown(page)).toContainText(read.says('server returned 500'));
    await expectNoRawText(page);
  });
}

async function clearHistory(page: Page) {
  await page.getByRole('button', { name: COPY.historyClear, exact: true }).click();
  await page.locator(SEL.healthConfirm)
    .getByRole('button', { name: COPY.historyClearConfirm, exact: true }).click();
}

test('clear history answered with an unknown code toasts generic copy without leaking raw text', async ({ page, request }) => {
  await resetScenario(request, 'history-ready');
  let deletes = 0;
  await page.route(url => url.pathname === '/api/v1/history', route => {
    if (route.request().method() !== 'DELETE') return route.fallback();
    deletes += 1;
    return route.fulfill(unknownCode);
  });
  await page.goto('/search/history');
  await expect(page.locator(SEL.historyPage).locator(SEL.rowStretch)).toHaveCount(3);
  await clearHistory(page);
  const toast = page.locator(SEL.toastAny);
  await expect(toast).toHaveCount(1);
  await expect(toast.locator('.title')).toHaveText(COPY.historyClearFailed);
  await expect(toast.locator('.detail')).toHaveText('server returned 503');
  await expectNoRawText(page);
  expect(deletes).toBe(1);
});

test('cancel query answered with an enveloped refusal shows the server sentence', async ({ page, request }) => {
  await resetScenario(request, 'health-cancel');
  let cancels = 0;
  await page.route(url => url.pathname === '/api/v1/queries/101', route => {
    if (route.request().method() !== 'DELETE') return route.fallback();
    cancels += 1;
    return route.fulfill(envelope(409, 'bad_request', REFUSAL));
  });
  await page.goto('/settings/health');
  await expect(page.locator(SEL.healthRow)).toHaveCount(4);
  await page.locator(`${SEL.healthRow}[data-query-id="101"]`).getByRole('button', { name: 'Cancel', exact: true }).click();
  await page.locator(SEL.healthConfirm).getByRole('button', { name: 'Cancel query', exact: true }).click();
  await expect(page.locator('.health-cancel-outcome')).toHaveText(`Cancellation failed: ${REFUSAL}`);
  await expectNoRawText(page);
  expect(cancels).toBe(1);
});

test('the field case file shows its missing state for an enveloped 404', async ({ page }) => {
  await failReads(page, '/api/v1/schema/field', envelope(404, 'not_found', 'no pin for duration'));
  await page.goto('/search/schema?field=duration');
  const drawer = page.locator('.fc-case');
  await expect(drawer).toContainText('No pin for duration.');
  await expect(page.getByRole('dialog', { name: 'duration' }).getByRole('alert')).toHaveCount(0);
});

test('the field case file shows the store sentence for an enveloped 503', async ({ page }) => {
  await failReads(page, '/api/v1/schema/field', envelope(503, 'service_unavailable', RAW_UNKNOWN));
  await page.goto('/search/schema?field=duration');
  await expect(page.getByRole('dialog', { name: 'duration' }).getByRole('alert'))
    .toHaveText("Couldn't load field: the catalog store is unavailable");
  await expect(page.getByText('No pin for', { exact: false })).toHaveCount(0);
  await expectNoRawText(page);
});

const BOARD = '5f0c1a2b3c4d5e6f7a8b9c0d1e2f3a4b';
const BOARD_TITLE = '502s on checkout since 09:00';
const NOW = new Date('2026-10-24T09:45:00Z');
const LIMIT = 'The server is at its request limit and did not process this request.';

type Answer = 'lost' | 'request limit';
const answers: Answer[] = ['lost', 'request limit'];

async function answerWrite(route: Route, answer: Answer) {
  switch (answer) {
    case 'lost': return route.abort('failed');
    case 'request limit': return route.fulfill(envelope(503, 'request_limit_reached', LIMIT));
  }
}

async function oneWrite(page: Page, matches: (url: URL, method: string) => boolean, answer: Answer) {
  const sent = { count: 0 };
  await page.route(url => url.pathname.startsWith('/api/v1/'), route => {
    const req = route.request();
    if (!matches(new URL(req.url()), req.method())) return route.fallback();
    sent.count += 1;
    return answerWrite(route, answer);
  });
  return sent;
}

async function openBoard(page: Page) {
  await page.clock.install({ time: NOW.getTime() - 10_000 });
  await page.clock.pauseAt(NOW);
  await page.goto(`/investigations/${BOARD}`);
  const main = page.locator('.inv-page');
  await expect(main.getByText('Every entry is loaded.')).toBeVisible();
  return main;
}

async function sentOnce(page: Page, sent: { count: number }) {
  expect(sent.count).toBe(1);
  for (let slice = 0; slice < 6; slice += 1) {
    await page.clock.runFor(10_000);
  }
  await page.waitForTimeout(100);
  expect(sent.count).toBe(1);
}

for (const answer of answers) {
  test(`a close answered ${answer} is ${answer === 'request limit' ? 'refused' : 'unknown'} and sent once`, async ({ page, request }) => {
    await resetScenario(request, 'investigations-writer');
    const sent = await oneWrite(page, (url, method) =>
      method === 'PATCH' && url.pathname === `/api/v1/investigations/${BOARD}`, answer);
    const main = await openBoard(page);
    const close = main.getByRole('button', { name: 'Close investigation' });
    await close.click();
    const note = main.locator('.inv-write-note [role="status"]');
    if (answer === 'request limit') {
      await expect(note).toHaveText(`Could not close the investigation. ${LIMIT}`);
      await expect(close).toBeEnabled();
    } else {
      await expect(note).toHaveText(
        "The answer to your close was lost, so it may or may not have taken effect. Refresh to see the investigation's status before you act again.",
      );
      await expect(close).toBeDisabled();
    }
    await expectNoRawText(page);
    await sentOnce(page, sent);
  });

  test(`a capture answered ${answer} is ${answer === 'request limit' ? 'refused' : 'unknown'} and sent once`, async ({ page, request }) => {
    const reset = await request.post('/__ctl/reset', { data: { scenario: 'investigations-writer', investigationSearch: true } });
    expect(reset.ok()).toBe(true);
    const sent = await oneWrite(page, (url, method) => method === 'POST' && url.pathname === '/api/v1/results', answer);
    await page.clock.install();
    await page.goto('/search?q=status%3E%3D500&r=2026-09-15T12:00:00Z..2026-09-15T12:30:00Z');
    await expect(page.locator('#search-results table.results-table > tbody > tr:not(:has(td.detail))')).toHaveCount(7);
    await page.locator('.tabs-actions').getByRole('button', { name: 'Send to investigation' }).click();
    const dialog = page.getByRole('dialog', { name: 'Send to investigation' });
    await dialog.getByRole('radio', { name: `${BOARD_TITLE} 5f0c1a2b` }).check();
    await dialog.getByRole('button', { name: 'Send', exact: true }).click();
    const alert: Locator = dialog.getByRole('alert');
    if (answer === 'request limit') {
      await expect(alert).toHaveText(`Nothing was sent: ${LIMIT}`);
      await expect(dialog.getByRole('button', { name: 'Send', exact: true })).toBeEnabled();
    } else {
      await expect(alert).toHaveText(
        'The answer was lost on the way back, so it is not known whether the search reached the investigation. '
        + 'Open its board to check before you send it again.');
      await expect(dialog.getByRole('button', { name: 'Send', exact: true })).toHaveCount(0);
    }
    await expectNoRawText(page);
    await sentOnce(page, sent);
  });
}
