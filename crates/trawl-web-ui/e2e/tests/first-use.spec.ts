// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { test, expect, lastCapturedQuery, capturedQueryCount } from '../fixtures';
import { SEL } from '../selectors';

test('login explains personal keys and links operators to provisioning', async ({ page }) => {
  await page.goto('/login');
  await expect(page.getByLabel('API key', { exact: true })).toBeVisible();
  await expect(page.getByText('Ask your Trawl operator for a personal API key.')).toBeVisible();
  const help = page.getByRole('link', { name: 'Create your first API key' });
  await expect(help).toHaveAttribute('href', 'https://trawl.sh/operate/access/#create-roles-and-keys');
  await expect(help).toHaveAttribute('rel', 'noopener noreferrer');
  await page.setViewportSize({ width: 375, height: 667 });
  await expect(help).toBeInViewport();
  await expect(page.getByRole('button', { name: 'Sign in', exact: true })).toBeInViewport();
});

const NEXT_STEP = 'Widen the time range or remove a filter, then Haul again.';

test('quick start runs an example within the selected relative range', async ({ page, request }) => {
  const title = 'Explore events';
  const query = '* | head 20';
  await page.goto('/search?r=1h&page=2');
  await expect(page.getByRole('heading', { name: 'Quick start', exact: true })).toBeVisible();
  expect(await capturedQueryCount(request)).toBe(0);
  const run = page.getByRole('button', { name: `Run ${title}`, exact: true });
  await run.focus();
  await page.keyboard.press('Enter');
  expect((await lastCapturedQuery(request, 1)).query).toBe(`last=1h ${query}`);
  const params = new URL(page.url()).searchParams;
  expect(params.get('r')).toBe('1h');
  expect(params.get('q')).toBe(query);
  expect(params.get('page')).toBe('0');
  await expect(page.locator(SEL.cmContent)).toHaveText(query);
  const results = page.locator('#search-results:not(.search-quick-start)');
  await expect(results).toBeVisible();
  await expect(results).toBeFocused();
  await expect(page.getByText(`No events match last=1h ${query}.`, { exact: true })).toBeVisible();
  await expect(page.getByText(NEXT_STEP, { exact: true })).toBeVisible();
  await expect(page.locator('.search-quick-start')).toHaveCount(0);
});

test('quick start preserves an absolute range and active filter', async ({ page, request }) => {
  const range = '2026-01-01T00:00:00Z..2026-01-01T00:15:00Z';
  const filter = 'v1.W3sib3AiOiIrIiwiZmllbGQiOiJob3N0IiwidmFsdWUiOiJ3ZWItMDEifV0';
  await page.goto(`/search?r=${range}&f=${filter}`);
  await page.getByRole('button', { name: 'Run Explore events', exact: true }).click();
  expect((await lastCapturedQuery(request, 1)).query).toBe(
    'host="web-01" _time>="2026-01-01T00:00:00Z" _time<="2026-01-01T00:15:00Z" * | head 20',
  );
  const params = new URL(page.url()).searchParams;
  expect(params.get('r')).toBe(range);
  expect(params.get('f')).toBe(filter);
  await expect(page.locator(`${SEL.scopeStrip} ${SEL.filterChip}`)).toContainText('web-01');
});

test('a direct zero-match search quotes the query it ran and gives range and filter guidance', async ({ page }) => {
  await page.goto('/search?q=service%3Dmissing');
  await expect(page.getByText('No events match last=15m service=missing.', { exact: true })).toBeVisible();
  await expect(page.getByText(NEXT_STEP, { exact: true })).toBeVisible();
  await expect(page.locator('.search-quick-start')).toHaveCount(0);
  await page.getByRole('tab', { name: 'Visualization', exact: true }).click();
  await expect(page.locator('.search-quick-start')).toHaveCount(0);
});

test('an empty later page does not claim that the query has no matches', async ({ page }) => {
  await page.route('**/api/v1/query', async (route) => {
    await route.fulfill({ json: {
      columns: [{ name: '_raw', type: 'string' }], rows: [],
      pagination: { limit: 50, offset: 50, returned: 0, total: 0 },
      degraded_fields: [], severity_columns: [],
    } });
  });
  await page.goto('/search?q=service%3Dmissing&page=1');
  await expect(page.getByText('No events on this page. Try the previous page or check the time range and filters.')).toBeVisible();
  await expect(page.getByText('No events match')).toHaveCount(0);
  await expect(page.getByText(NEXT_STEP, { exact: true })).toHaveCount(0);
});

const EDITOR_HINT = 'Type a query, for example service=api _severity>=warn.';

test('an empty editor hints an example query and the Haul chord until it holds text', async ({ page }) => {
  await page.goto('/search?r=1h');
  const hint = page.locator('.editor-hint');
  await expect(hint).toHaveText(`${EDITOR_HINT} Ctrl+Enter hauls.`);
  await expect(hint).toHaveAttribute('aria-hidden', 'true');
  await page.locator(SEL.cmContent).click();
  await page.keyboard.type('*');
  await expect(hint).toHaveCount(0);
  await page.keyboard.press('Backspace');
  await expect(hint).toBeVisible();
});
