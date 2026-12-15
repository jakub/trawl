// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import path from 'node:path';
import type { Page } from '@playwright/test';
import { expect, test, resetScenario } from '../fixtures';
import { expectFocusRing } from '../a11y';
import { SEL } from '../selectors';

const api = '/api/v1/skill-publications';
const route = '/settings/agent-skills';
const skill = 'trawl-compare';
const reminder = 'During nightly backups, compare with the same window yesterday.';
const bundle = `---
name: trawl-compare
description: "Compare event rates across two windows."
---

# Compare rates across windows

Call \`orient\` first. Check the time zone and capture span limit. Choose a baseline that accounts for recurring jobs.
`;
const read = (page: Page) => page.getByRole('textbox', { name: 'Local guidance' });
const button = (page: Page, name: string) => page.getByRole('button', { name, exact: true });
const file = (page: Page) => page.getByLabel('SKILL.md preview', { exact: true });
const link = (page: Page) => page.locator(`nav.rail a[href="${route}"]`);
const choose = async (page: Page) => {
  await page.goto(route);
  await page.getByRole('combobox', { name: 'Skill', exact: true }).selectOption(skill);
};

type Draft = { name: string; operation: 'publish' | 'reset'; guidance: string; expected_revision: number };
type Commit = { draft: Draft; preview_id: string; proof: string };

function change(revision: number, preview_id: string, operation: Draft['operation'] = 'publish') {
  return {
    revision, preview_id, operation, digest: 'sha256:abc',
    actor: { name: 'Night shift', prefix: 'a1b2c3d4' }, at: '2026-11-01T11:35:00Z',
  };
}

async function publisher(page: Page, initial = '') {
  const state = {
    previews: [] as Draft[], commits: [] as Commit[], reads: 0, receipts: 0,
    guidance: initial, last: initial ? change(1, 'initial') : null,
    receipt: null as ReturnType<typeof change> | null,
    outcome: 'save' as 'save' | 'conflict' | 'lost' | 'revoked',
  };
  const publication = () => ({
    name: skill, bundled: bundle, guidance: state.guidance,
    revision: state.last?.revision ?? 0, last_change: state.last,
  });
  await page.route('**/api/auth/me', r => r.fulfill({ json: {
    name: 'Publisher', permissions: ['skill_write'], roles: ['publisher'], exp: 2000000000,
  } }));
  await page.route(`**${api}`, r => {
    state.reads++;
    return r.fulfill({ json: { skills: [
      { name: 'trawl-search', bundled: '# Search\n', guidance: '', revision: 0, last_change: null },
      publication(),
    ] } });
  });
  // The custom section loads beside the bundled editor. Its own spec covers it.
  await page.route(url => url.pathname.startsWith(`${api}/custom`), r => r.fulfill({
    json: { names: [], next_after: null },
  }));
  await page.route(`**${api}/preview`, r => {
    const draft: Draft = r.request().postDataJSON();
    const n = state.previews.push(draft);
    const text = draft.operation === 'reset' ? bundle : bundle + '\n## Local guidance\n\n' + draft.guidance;
    return r.fulfill({ json: { text, digest: 'sha256:abc', proof: 'proof-' + n, preview_id: 'p' + n } });
  });
  await page.route(`**${api}/commit`, r => {
    const commit: Commit = r.request().postDataJSON();
    state.commits.push(commit);
    switch (state.outcome) {
      case 'conflict':
        state.guidance = 'Another publisher chose a weekly baseline.';
        state.last = change(commit.draft.expected_revision + 1, 'other');
        return r.fulfill({ status: 409, json: { error: { code: 'skill_conflict', message: 'stale' } } });
      case 'lost':
        return r.abort();
      case 'revoked':
        return r.fulfill({ status: 403, json: { error: { code: 'forbidden', message: 'forbidden' } } });
      case 'save':
        state.guidance = commit.draft.guidance;
        state.last = change(commit.draft.expected_revision + 1, commit.preview_id, commit.draft.operation);
        return r.fulfill({ json: publication() });
    }
  });
  await page.route(`**${api}/${skill}/1`, r => {
    state.receipts++;
    return state.receipt ? r.fulfill({ json: state.receipt })
      : r.fulfill({ status: 404, json: { error: { code: 'not_found', message: 'no receipt' } } });
  });
  return state;
}

async function capture(page: Page, name: string) {
  const dir = process.env.SKILL_CAPTURES;
  if (dir) await page.screenshot({ path: path.join(dir, name + '.png'), animations: 'disabled' });
}

for (const [device, width, height] of [['desktop', 1440, 900], ['phone', 390, 844]] as const) {
  test(`Agent skills · ${device} publisher uses only the keyboard to review, publish and reset`, async ({ page, request }) => {
    await page.setViewportSize({ width, height });
    await resetScenario(request, 'health-no-query');
    const state = await publisher(page);
    await page.goto('/settings');
    await expect(page.locator(SEL.healthPage)).toBeVisible();
    if (device === 'phone') await page.locator(SEL.navToggle).press('Enter');
    await link(page).press('Enter');
    await expect(page).toHaveURL(route);
    const picker = page.getByRole('combobox', { name: 'Skill', exact: true });
    await picker.press('End');
    await expect(picker).toHaveValue(skill);
    await expect(page.getByLabel('Bundled definition')).toHaveJSProperty('textContent', bundle);
    await page.keyboard.press('Tab');
    await expectFocusRing(read(page));
    const warning = 'Unsaved drafts disappear when your session expires.';
    await expect(page.getByText(warning, { exact: true })).toBeInViewport();
    await expect(read(page)).toHaveAccessibleDescription(new RegExp(warning));
    await page.keyboard.insertText(reminder);
    await expect(page.locator('#skill-audience')).toContainText('Every key with query access');
    await expect(page.locator('#skill-audience')).toContainText('keep a copy after reset');
    await capture(page, device + '-focus');
    await page.keyboard.press('Tab');
    await expectFocusRing(button(page, 'Preview'));
    await page.keyboard.press('Enter');
    await expect(file(page)).toHaveJSProperty('textContent', bundle + '\n## Local guidance\n\n' + reminder);
    await expectFocusRing(file(page));
    expect(state.commits).toHaveLength(0);
    await page.keyboard.press('Tab');
    await expectFocusRing(button(page, 'Publish'));
    await capture(page, device + '-publish');
    await page.keyboard.press('Enter');
    await expect(page.getByText('Guidance published.')).toBeVisible();
    await expect(page.locator('.bundled-skills .skill-picker')).toContainText('Published by Night shift (a1b2c3d4) · 2026-11-01 11:35 UTC · Revision 1');
    await expectFocusRing(read(page));
    await expect(read(page)).toBeInViewport();
    await page.keyboard.press('Tab');
    await expectFocusRing(button(page, 'Preview'));
    await page.keyboard.press('Tab');
    await expectFocusRing(button(page, 'Preview reset'));
    await page.keyboard.press('Enter');
    await expect(file(page)).toHaveJSProperty('textContent', bundle);
    expect(state.commits).toHaveLength(1);
    await page.keyboard.press('Tab');
    await expectFocusRing(button(page, 'Reset'));
    await capture(page, device + '-reset');
    expect(await page.locator('.skills-page').evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true);
    await page.keyboard.press('Enter');
    await expect(page.getByText('Reset to the bundled definition.')).toBeVisible();
    await expectFocusRing(read(page));
    await expect(read(page)).toBeInViewport();
    await expect(read(page)).toHaveValue('');
    await expect(button(page, 'Preview reset')).toBeDisabled();
    expect(state.commits).toEqual([
      { draft: { name: skill, expected_revision: 0, operation: 'publish', guidance: reminder }, preview_id: 'p1', proof: 'proof-1' },
      { draft: { name: skill, expected_revision: 1, operation: 'reset', guidance: '' }, preview_id: 'p2', proof: 'proof-2' },
    ]);
  });

  test(`Agent skills · ${device} Cancel returns focus to the draft and a new preview replaces the proof`, async ({ page }) => {
    await page.setViewportSize({ width, height });
    const state = await publisher(page);
    await choose(page);
    await read(page).fill(reminder);
    await button(page, 'Preview').press('Enter');
    await expectFocusRing(file(page));
    await page.keyboard.press('Tab');
    await expectFocusRing(button(page, 'Publish'));
    await page.keyboard.press('Tab');
    await expectFocusRing(button(page, 'Cancel'));
    await page.keyboard.press('Enter');
    await expect(file(page)).toHaveCount(0);
    await expect(read(page)).toHaveValue(reminder);
    expect(state.commits).toHaveLength(0);
    await capture(page, device + '-cancel');
    await expectFocusRing(read(page));
    await expect(read(page)).toBeInViewport();
    await page.keyboard.press('Tab');
    await expectFocusRing(button(page, 'Preview'));
    await page.keyboard.press('Enter');
    await expectFocusRing(file(page));
    await page.keyboard.press('Tab');
    await expectFocusRing(button(page, 'Publish'));
    await page.keyboard.press('Enter');
    await expect(page.getByText('Guidance published.')).toBeVisible();
    expect(state.commits).toEqual([{
      draft: { name: skill, expected_revision: 0, operation: 'publish', guidance: reminder },
      preview_id: 'p2', proof: 'proof-2',
    }]);
  });

  test(`Agent skills · ${device} denied navigation, palette and direct route issue no publisher requests`, async ({ page, request }) => {
    await page.setViewportSize({ width, height });
    await resetScenario(request, 'health-admin');
    const seen: string[] = [];
    page.on('request', req => { if (req.url().includes(api) && !req.url().includes(`${api}/custom`)) seen.push(req.url()); });
    const custom: string[] = [];
    page.on('request', req => { if (req.url().includes(`${api}/custom`)) custom.push(req.url()); });
    await page.goto(route);
    await expect(page.getByRole('alert')).toContainText('skill_write');
    await expect(read(page)).toHaveCount(0);
    if (device === 'phone') await page.locator(SEL.navToggle).click();
    await expect(page.locator(SEL.railHealthLink)).toBeVisible();
    await expect(link(page)).toHaveCount(0);
    await capture(page, device + '-denied-nav');
    if (device === 'phone') await page.keyboard.press('Escape');
    await capture(page, device + '-denied');
    await page.keyboard.press('Control+k');
    await expect(page.locator(SEL.paletteDialog)).toBeVisible();
    await expect(page.locator(SEL.paletteLabel).filter({ hasText: 'Agent skills' })).toHaveCount(0);
    expect(seen).toEqual([]);
    expect(custom).toEqual([]);

    await publisher(page);
    await choose(page);
    await expect(read(page)).toBeVisible();
    expect(seen).toEqual([new URL(api, page.url()).href]);
    await expect.poll(() => custom.map(u => new URL(u).search)).toEqual(['?retired=false', '?retired=true']);
  });

  test(`Agent skills · ${device} failed save keeps the draft and requires a fresh preview after conflict`, async ({ page }) => {
    await page.setViewportSize({ width, height });
    const state = await publisher(page);
    state.outcome = 'conflict';
    await choose(page);
    await read(page).fill(reminder);
    await button(page, 'Preview').click();
    await button(page, 'Publish').click();
    await expect(page.getByText(/skill or preview changed/)).toBeVisible();
    await expect(read(page)).toHaveValue(reminder);
    await expect(button(page, 'Publish')).toHaveCount(0);
    await page.getByText('Current published guidance').click();
    await expect(page.getByText(state.guidance)).toBeVisible();
    await capture(page, device + '-failed-save');
    await button(page, 'Preview').click();
    await expect(file(page)).toBeVisible();
    expect(state.previews.at(-1)).toEqual({ name: skill, expected_revision: 1, operation: 'publish', guidance: reminder });
    expect(state.commits).toHaveLength(1);
  });

  test(`Agent skills · ${device} exposes hidden characters without changing the file`, async ({ page, request }) => {
    await page.setViewportSize({ width, height });
    await resetScenario(request, 'health-no-query');
    const state = await publisher(page);
    await choose(page);
    const plain = 'Compare\tcafé counts on 日本語 hosts.';
    const text = plain + '\nWeek \u202eABC\u202c\nRate\u200b by host\u{e0061}';
    await read(page).fill(text);
    await button(page, 'Preview').press('Enter');
    const prefix = bundle + '\n## Local guidance\n\n';
    await expect(file(page)).toHaveJSProperty('textContent', prefix + text);
    await expectFocusRing(file(page));
    await page.keyboard.press('Tab');
    await capture(page, device + '-unicode');
    await expect(file(page)).toHaveAccessibleDescription(/hide or reorder/);
    const lines = page.getByLabel('Affected lines');
    await expectFocusRing(lines);
    const first = prefix.split('\n').length + 1;
    await expect(lines).toHaveJSProperty('textContent',
      first + '  Week \\u{202e}ABC\\u{202c}\n' + (first + 1) + '  Rate\\u{200b} by host\\u{e0061}');
    await expect(lines).toBeInViewport();
    await expect(lines.locator('*')).toHaveCount(0);
    await page.keyboard.press('Tab');
    const confirm = button(page, 'Publish with hidden characters');
    await expectFocusRing(confirm);
    await expect(confirm).toHaveAccessibleDescription(/hide or reorder/);
    expect(await page.locator('.skills-page').evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true);
    expect(state.commits).toHaveLength(0);
    await page.keyboard.press('Enter');
    await expect(page.getByText('Guidance published.')).toBeVisible();
    expect(state.commits[0].draft.guidance).toBe(text);
    await button(page, 'Preview reset').click();
    await expect(button(page, 'Reset')).toBeEnabled();
    await expect(lines).toHaveCount(0);

    await read(page).fill('<img> \\u{200b}\u{e0100}\ufe0f\u3164\u2063\u034f\u2028');
    await button(page, 'Preview').click();
    await expect(lines).toHaveJSProperty('textContent',
      (first - 1) + '  <img> \\\\u{200b}\\u{e0100}\\u{fe0f}\\u{3164}\\u{2063}\\u{34f}\\u{2028}');
    await expect(lines.locator('*')).toHaveCount(0);
    await read(page).fill(plain);
    await expect(lines).toHaveCount(0);
    await expect(confirm).toHaveCount(0);
    await button(page, 'Preview').click();
    await expect(button(page, 'Publish')).toBeEnabled();
    await expect(lines).toHaveCount(0);
  });
}

test('Agent skills · literal markup stays inert, edits invalidate preview and drafts live only on this page', async ({ page }) => {
  const state = await publisher(page);
  const attempts: string[] = [];
  page.on('request', req => { if (req.url().includes('tripwire')) attempts.push(req.url()); });
  await choose(page);
  await read(page).fill('💡'.repeat(4097));
  await expect(button(page, 'Preview')).toBeDisabled();
  await read(page).fill('💡'.repeat(4096));
  await expect(button(page, 'Preview')).toBeEnabled();
  const text = '---\nname: renamed\n---\n<img src="https://tripwire.invalid/a" onerror="throw Error()">\n![test](/tripwire)\n\n';
  await read(page).fill(text);
  await button(page, 'Preview').click();
  await expect(file(page)).toHaveJSProperty('textContent', bundle + '\n## Local guidance\n\n' + text);
  await expect(file(page).locator('*')).toHaveCount(0);
  await read(page).fill(text + 'edit');
  await expect(file(page)).toHaveCount(0);
  await expect(button(page, 'Publish')).toHaveCount(0);
  const picker = page.getByRole('combobox', { name: 'Skill', exact: true });
  await picker.selectOption('trawl-search');
  await expect(read(page)).toHaveValue('');
  await picker.selectOption(skill);
  await expect(read(page)).toHaveValue(text + 'edit');
  expect(await page.evaluate(() => JSON.stringify([localStorage, sessionStorage, location.href]))).not.toContain('tripwire');
  await page.reload();
  await picker.selectOption(skill);
  await expect(read(page)).toHaveValue('');
  expect(attempts).toEqual([]);
  expect(state.commits).toHaveLength(0);

  await page.route('**/tripwire', r => r.fulfill({
    contentType: 'image/svg+xml', body: '<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"/>',
  }));
  await page.evaluate(async () => {
    const image = new Image();
    image.src = '/tripwire';
    await image.decode();
  });
  expect(attempts).toEqual([new URL('/tripwire', page.url()).href]);
});

test('Agent skills · untouched CRLF survives preview and an edit uses the textarea’s exact LF text', async ({ page }) => {
  const original = '  Left\r\nRight  \r\n';
  const state = await publisher(page, original);
  await choose(page);
  await button(page, 'Preview').click();
  await expect(file(page)).toHaveJSProperty('textContent', bundle + '\n## Local guidance\n\n' + original);
  await read(page).press('Control+End');
  await page.keyboard.insertText('More');
  await button(page, 'Preview').click();
  await expect(file(page)).toBeVisible();
  expect(state.previews.map(p => p.guidance)).toEqual([original, '  Left\nRight  \nMore']);
});

for (const source of ['preview', 'commit', 'receipt', 'footer'] as const) {
  test(`Agent skills · a 401 from the ${source} discards the draft and returns only to the editor`, async ({ page }) => {
    const state = await publisher(page);
    const endpoint = {
      preview: `${api}/preview`, commit: `${api}/commit`, receipt: `${api}/${skill}/1`, footer: '/api/v1/health',
    }[source];
    if (source === 'receipt') state.outcome = 'lost';
    // The footer can end the session with no editor action. Hold its first response until we have a draft.
    let expire!: () => void;
    const expired = new Promise<void>(resolve => { expire = resolve; });
    await page.route(`**${endpoint}`, async r => {
      await expired;
      await r.fulfill({ status: 401, json: { error: { code: 'auth_error', message: 'expired' } } });
    }, { times: 1 });
    await page.goto(route, { waitUntil: 'domcontentloaded' });
    await page.getByRole('combobox', { name: 'Skill', exact: true }).selectOption(skill);
    await read(page).fill(reminder);
    await expect(read(page)).toHaveValue(reminder);
    expire();
    if (source !== 'footer') await button(page, 'Preview').click();
    if (source === 'commit' || source === 'receipt') await button(page, 'Publish').click();
    await expect(page).toHaveURL(`/login?return_to=${encodeURIComponent(route)}`);
    expect(await page.evaluate(() => JSON.stringify([localStorage, sessionStorage]))).not.toContain(reminder);
    const next = { name: 'Next publisher', roles: [], permissions: ['skill_write'], exp: 2000000000 };
    await page.route('**/api/auth/login', r => r.fulfill({ json: next }));
    await page.route('**/api/auth/me', r => r.fulfill({ json: next }));
    await page.getByLabel('API key', { exact: true }).fill('disposable-test-key');
    await button(page, 'Sign in').click();
    await expect(page).toHaveURL(route);
    await page.getByRole('combobox', { name: 'Skill', exact: true }).selectOption(skill);
    await expect(read(page)).toHaveValue('');
    await expect(file(page)).toHaveCount(0);
    expect(state.previews).toHaveLength(source === 'commit' || source === 'receipt' ? 1 : 0);
    expect(state.commits).toHaveLength(source === 'receipt' ? 1 : 0);
  });
}

test('Agent skills · a live 403 removes the editor and link while leaving unsaved input available to copy', async ({ page }) => {
  const state = await publisher(page);
  await choose(page);
  state.outcome = 'revoked';
  await read(page).fill(reminder);
  await button(page, 'Preview').click();
  await button(page, 'Publish').click();
  await expect(page.getByRole('alert')).toContainText('skill_write');
  await expect(link(page)).toHaveCount(0);
  await expect(read(page)).toHaveCount(0);
  await expect(page.getByText(reminder, { exact: true })).toBeVisible();
  await expect(button(page, 'Publish')).toHaveCount(0);
  expect(state.commits).toHaveLength(1);
});

for (const outcome of ['saved', 'superseded', 'absent', 'unavailable', 'other'] as const) {
  test(`Agent skills · lost reply checks the exact revision and never resends the write (${outcome})`, async ({ page }) => {
    const state = await publisher(page);
    await choose(page);
    await read(page).fill(reminder);
    await button(page, 'Preview').click();
    await expect(file(page)).toBeVisible();
    state.outcome = 'lost';
    if (outcome !== 'absent') {
      state.receipt = change(1, outcome === 'other' ? 'other' : 'p1');
      state.last = outcome === 'superseded' ? change(2, 'later') : state.receipt;
      state.guidance = outcome === 'superseded' || outcome === 'other' ? 'New instructions' : reminder;
    }
    if (outcome === 'unavailable') {
      await page.route(`**${api}/${skill}/1`, r => r.fulfill({ status: 503 }), { times: 1 });
    }
    await button(page, 'Publish').click();
    if (outcome === 'unavailable') {
      await expect(button(page, 'Check again')).toBeVisible();
      await expect(button(page, 'Preview')).toBeDisabled();
      await button(page, 'Check again').click();
    }
    const message = {
      saved: /Guidance published/, superseded: /saved at revision 1 and later replaced/,
      unavailable: /Guidance published/, absent: /No change recorded yet/, other: /skill or preview changed/,
    }[outcome];
    await expect(page.getByText(message)).toBeVisible();
    await expect(read(page)).toHaveValue(reminder);
    expect(state.receipts).toBe(1);
    expect(state.reads).toBeGreaterThan(1);
    expect(state.commits).toHaveLength(1);
    if (outcome === 'absent') {
      state.outcome = 'save';
      await button(page, 'Preview').click();
      await button(page, 'Publish').click();
      await expect(page.getByText('Guidance published.')).toBeVisible();
      expect(state.commits.map(c => c.draft.expected_revision)).toEqual([0, 0]);
    }
  });
}

test('Agent skills · an older preview arriving last cannot authorize a different edit', async ({ page }) => {
  const state = await publisher(page);
  let release!: () => void;
  const held = new Promise<void>(resolve => { release = resolve; });
  await page.route(`**${api}/preview`, async r => {
    await held;
    await r.fulfill({ json: { text: 'Old file', digest: 'sha256:old', proof: 'obsolete', preview_id: 'old' } });
  }, { times: 1 });
  await choose(page);
  await read(page).fill('Old guidance');
  const sent = page.waitForRequest(`**${api}/preview`);
  await button(page, 'Preview').click();
  const older = await sent;
  await read(page).fill(reminder);
  await button(page, 'Preview').click();
  await expect(file(page)).toContainText(reminder);
  release();
  await (await older.response())!.finished();
  await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  await expect(file(page)).toContainText(reminder);
  await button(page, 'Publish').click();
  await expect(page.getByText('Guidance published.')).toBeVisible();
  expect(state.commits).toEqual([{
    draft: { name: skill, expected_revision: 0, operation: 'publish', guidance: reminder },
    preview_id: 'p1', proof: 'proof-1',
  }]);
});

test('Agent skills · reset has a separate preview and leaves an unrelated unsaved edit in the page', async ({ page }) => {
  const state = await publisher(page, 'Published guidance');
  await choose(page);
  await read(page).fill(reminder);
  await button(page, 'Preview').click();
  await expect(button(page, 'Publish')).toBeVisible();
  await button(page, 'Preview reset').click();
  await expect(button(page, 'Publish')).toHaveCount(0);
  await expect(file(page)).toHaveJSProperty('textContent', bundle);
  await button(page, 'Cancel').click();
  expect(state.commits).toHaveLength(0);
  await expect(button(page, 'Reset')).toHaveCount(0);
  await expect(read(page)).toHaveValue(reminder);
  await button(page, 'Preview reset').click();
  await button(page, 'Reset').click();
  await expect(page.getByText('Reset to the bundled definition.')).toBeVisible();
  await expect(read(page)).toHaveValue(reminder);
  await expect(button(page, 'Preview reset')).toBeDisabled();
  expect(state.guidance).toBe('');
  expect(state.commits).toHaveLength(1);
});
