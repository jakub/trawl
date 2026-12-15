// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import path from 'node:path';
import type { Page } from '@playwright/test';
import { expect, test, resetScenario } from '../fixtures';
import { expectFocusRing } from '../a11y';

const api = '/api/v1/skill-publications';
const custom = `${api}/custom`;
const route = '/settings/agent-skills';
const name = 'investigate-failed-backups';
const description = 'Use when a nightly backup job reports a failure or never reports at all.';
const body = '# Investigate a failed backup\n\nSearch `service:backup` for the last run, then compare with the previous night.\n';

type Operation = 'create' | 'edit' | 'retire' | 'restore';
type Draft = { name: string; expected_revision: number; operation: Operation; description: string; body: string };
type Commit = { draft: Draft; preview_id: string; proof: string };
type Change = { revision: number; operation: Operation; actor: { name: string; prefix: string }; at: string; digest: string; preview_id: string };
type Skill = { name: string; description: string; body: string; retired: boolean; revision: number; last_change: Change };

const section = (page: Page) => page.getByRole('region', { name: 'Custom skills' });
const button = (page: Page, label: string) => section(page).getByRole('button', { name: label, exact: true });
const picker = (page: Page) => page.getByRole('combobox', { name: 'Custom skill', exact: true });
const nameBox = (page: Page) => page.getByRole('textbox', { name: 'Name', exact: true });
const describeBox = (page: Page) => page.getByRole('textbox', { name: 'Description', exact: true });
const bodyBox = (page: Page) => page.getByRole('textbox', { name: 'Instructions', exact: true });
const file = (page: Page) => page.getByLabel('Custom SKILL.md', { exact: true });
const status = (page: Page) => section(page).locator('.custom-feedback');
const retiredList = (page: Page) => page.getByRole('list', { name: 'Retired custom skills' });

function render(d: { name: string; description: string; body: string }) {
  return `---\nname: ${JSON.stringify(d.name)}\ndescription: ${JSON.stringify(d.description)}\n---\n\n${d.body}`;
}

function change(revision: number, operation: Operation, preview_id: string, actor = 'Night shift'): Change {
  return { revision, operation, preview_id, actor: { name: actor, prefix: 'a1b2c3d4' }, at: '2026-11-01T11:35:00Z', digest: 'sha256:abc' };
}

/** A stateful stand-in for the publishing API. Capacity counts five bundled skills. */
async function publisher(page: Page, seed: Skill[] = []) {
  const state = {
    skills: new Map(seed.map(s => [s.name, s])),
    receipts: new Map<string, Change>(),
    previews: [] as Draft[], commits: [] as Commit[], reads: [] as string[],
    outcome: 'save' as 'save' | 'conflict' | 'lost' | 'revoked',
    onCommit: null as null | ((c: Commit) => void),
    capacity: 95,
  };
  for (const s of seed) state.receipts.set(`${s.name}/${s.revision}`, s.last_change);
  const active = () => [...state.skills.values()].filter(s => !s.retired);
  const apply = (c: Commit): Skill | string => {
    const d = c.draft;
    const old = state.skills.get(d.name);
    if (d.operation === 'create' ? old || d.expected_revision !== 0 : !old || old.revision !== d.expected_revision) return 'conflict';
    if (d.operation === 'edit' && old!.retired) return 'conflict';
    if (d.operation === 'retire' && old!.retired) return 'conflict';
    if (d.operation === 'restore' && !old!.retired) return 'conflict';
    if ((d.operation === 'create' || d.operation === 'restore') && active().length >= state.capacity) {
      return 'validation failed: The catalog is full (100 active skills including bundled skills). Retire a skill to make room.';
    }
    const revision = d.expected_revision + 1;
    const last = change(revision, d.operation, c.preview_id);
    const content = d.operation === 'create' || d.operation === 'edit' ? d : old!;
    const skill: Skill = {
      name: d.name, description: content.description, body: content.body,
      retired: d.operation === 'retire' ? true : d.operation === 'restore' ? false : old?.retired ?? false,
      revision, last_change: last,
    };
    state.skills.set(d.name, skill);
    state.receipts.set(`${d.name}/${revision}`, last);
    return skill;
  };
  await page.route('**/api/auth/me', r => r.fulfill({ json: {
    name: 'Publisher', permissions: ['skill_write'], roles: ['publisher'], exp: 2000000000,
  } }));
  await page.route(`**${api}`, r => r.fulfill({ json: { skills: [
    'trawl-environment', 'trawl-search', 'trawl-correlate', 'trawl-compare', 'trawl-investigate',
  ].map(n => ({ name: n, bundled: `# ${n}\n`, guidance: '', revision: 0, last_change: null })) } }));
  await page.route(url => url.pathname.startsWith(custom), async r => {
    const url = new URL(r.request().url());
    const rest = url.pathname.slice(custom.length);
    state.reads.push(rest + url.search);
    const missing = () => r.fulfill({ status: 404, json: { error: { code: 'not_found', message: 'not found' } } });
    if (rest === '') {
      const retired = url.searchParams.get('retired') === 'true';
      const after = url.searchParams.get('after');
      let names = [...state.skills.values()].filter(s => s.retired === retired).map(s => s.name).sort();
      if (!retired) return r.fulfill({ json: { names, next_after: null } });
      if (after) names = names.filter(n => n > after);
      const page = names.slice(0, 25);
      return r.fulfill({ json: { names: page, next_after: names.length > 25 ? page.at(-1) : null } });
    }
    if (rest === '/preview' && r.request().method() === 'POST') {
      const d: Draft = r.request().postDataJSON();
      const n = state.previews.push(d);
      const old = state.skills.get(d.name);
      const content = d.operation === 'create' || d.operation === 'edit' ? d : old ?? d;
      const text = render({ ...content, name: d.name });
      if (Buffer.byteLength(text) > 32768) {
        return r.fulfill({ status: 400, json: { error: { code: 'bad_request', message: 'The complete SKILL.md exceeds 32768 UTF-8 bytes. Shorten the description or body.' } } });
      }
      return r.fulfill({ json: { text, digest: 'sha256:abc', proof: 'proof-' + n, preview_id: 'p' + n } });
    }
    if (rest === '/commit' && r.request().method() === 'POST') {
      const c: Commit = r.request().postDataJSON();
      state.commits.push(c);
      state.onCommit?.(c);
      switch (state.outcome) {
        case 'revoked':
          return r.fulfill({ status: 403, json: { error: { code: 'forbidden', message: 'forbidden' } } });
        case 'conflict':
          return r.fulfill({ status: 409, json: { error: { code: 'skill_conflict', message: 'stale' } } });
        case 'lost':
          apply(c);
          return r.abort();
        case 'save': {
          const result = apply(c);
          if (result === 'conflict') return r.fulfill({ status: 409, json: { error: { code: 'skill_conflict', message: 'stale' } } });
          if (typeof result === 'string') return r.fulfill({ status: 400, json: { error: { code: 'bad_request', message: result } } });
          return r.fulfill({ json: result });
        }
      }
    }
    const [, skillName, revision] = rest.split('/').map(decodeURIComponent);
    if (revision !== undefined) {
      const receipt = state.receipts.get(`${skillName}/${revision}`);
      return receipt ? r.fulfill({ json: receipt }) : missing();
    }
    const skill = state.skills.get(skillName);
    return skill ? r.fulfill({ json: skill }) : missing();
  });
  return state;
}

function seeded(n: string, retired = false, revision = 1): Skill {
  return { name: n, description: `Use for ${n}.`, body: `# ${n}\n`, retired, revision, last_change: change(revision, retired ? 'retire' : 'create', 'seed') };
}

async function capture(page: Page, label: string) {
  const dir = process.env.SKILL_CAPTURES;
  if (dir) await page.screenshot({ path: path.join(dir, 'custom-' + label + '.png'), animations: 'disabled', fullPage: true });
}

async function fill(page: Page, n: string, d = description, b = body) {
  await nameBox(page).fill(n);
  await describeBox(page).fill(d);
  await bodyBox(page).fill(b);
}

const noOverflow = (page: Page) => page.locator('.skills-page').evaluate(el => el.scrollWidth <= el.clientWidth);

for (const [device, width, height] of [['desktop', 1440, 900], ['phone', 390, 844]] as const) {
  test(`Agent skills · custom · ${device} publisher without log access creates, edits, retires and restores one identity`, async ({ page, request }) => {
    await page.setViewportSize({ width, height });
    await resetScenario(request, 'health-no-query');
    const state = await publisher(page);
    await page.goto(route);
    await expect(section(page).locator('#custom-capacity')).toHaveText('0 of 95 custom slots in use');
    await expect(picker(page)).toHaveValue('');
    await expect(retiredList(page).locator('li')).toHaveCount(0);

    await nameBox(page).focus();
    await expectFocusRing(nameBox(page));
    await page.keyboard.insertText(name);
    if (device === 'phone') {
      if (process.env.SKILL_CAPTURES) {
        await section(page).locator('#custom-current').evaluate(el => el.scrollIntoView({ block: 'start' }));
        await capture(page, 'phone-name');
      }
      await expect(nameBox(page)).toHaveCSS('font-size', '16px');
    }
    await page.keyboard.press('Tab');
    await expectFocusRing(describeBox(page));
    await page.keyboard.insertText(description);
    await page.keyboard.press('Tab');
    await expectFocusRing(bodyBox(page));
    await page.keyboard.insertText(body);
    await expect(bodyBox(page)).toHaveAccessibleDescription(/Unsaved drafts disappear/);
    await expect(section(page).locator('#custom-audience')).toContainText('Every key with query access');
    await capture(page, device + '-create-draft');
    await page.keyboard.press('Tab');
    await expectFocusRing(button(page, 'Preview new skill'));
    await page.keyboard.press('Enter');
    await expect(file(page)).toHaveJSProperty('textContent', render({ name, description, body }));
    await expectFocusRing(file(page));
    expect(state.commits).toHaveLength(0);
    await page.keyboard.press('Tab');
    await expectFocusRing(button(page, 'Create'));
    await capture(page, device + '-create-preview');
    expect(await noOverflow(page)).toBe(true);
    await page.keyboard.press('Enter');
    await expect(status(page)).toHaveText('Custom skill created.');
    await expect(picker(page)).toHaveValue(name);
    await expect(section(page).locator('#custom-current')).toHaveText(name);
    await expect(section(page)).toContainText('Active · Created by Night shift (a1b2c3d4) · 2026-11-01 11:35 UTC · Revision 1');
    await expect(section(page).locator('#custom-capacity')).toHaveText('1 of 95 custom slots in use');
    await expect(nameBox(page)).toHaveCount(0);
    await expect(bodyBox(page)).toHaveValue(body);

    const edited = body + '\nEscalate to storage if two nights fail in a row.\n';
    await bodyBox(page).fill(edited);
    await expect(button(page, 'Preview changes')).toBeEnabled();
    await button(page, 'Preview changes').press('Enter');
    await expect(file(page)).toHaveJSProperty('textContent', render({ name, description, body: edited }));
    await button(page, 'Publish changes').click();
    await expect(status(page)).toHaveText('Changes published.');
    await expect(button(page, 'Preview changes')).toBeDisabled();

    await page.reload();
    await expect(section(page).locator('#custom-capacity')).toHaveText('1 of 95 custom slots in use');
    await picker(page).selectOption(name);
    await expect(describeBox(page)).toHaveValue(description);
    await expect(bodyBox(page)).toHaveValue(edited);
    await expect(section(page)).toContainText('Active · Edited by Night shift (a1b2c3d4) · 2026-11-01 11:35 UTC · Revision 2');
    await expect(button(page, 'Preview changes')).toBeDisabled();

    await button(page, 'Preview retirement').click();
    await expect(section(page)).toContainText('Clients can no longer discover or read this file, but may keep copies.');
    await capture(page, device + '-retire-preview');
    await button(page, 'Retire').click();
    await expect(status(page)).toHaveText('Custom skill retired. Clients may keep earlier copies.');
    await expect(section(page).locator('#custom-current')).toBeFocused();
    await expect(retiredList(page).getByRole('button', { name: `Open retired ${name}` })).toBeVisible();
    await expect(section(page).locator('#custom-capacity')).toHaveText('0 of 95 custom slots in use');
    await expect(picker(page).locator('option:checked')).toHaveText(`${name} (retired)`);
    await expect(bodyBox(page)).toHaveCount(0);
    await capture(page, device + '-retired');
    expect(await noOverflow(page)).toBe(true);

    await page.reload();
    await retiredList(page).getByRole('button', { name: `Open retired ${name}` }).click();
    await expect(section(page)).toContainText('Retired · Retired by Night shift');
    await button(page, 'Preview restore').click();
    await expect(file(page)).toHaveJSProperty('textContent', render({ name, description, body: edited }));
    await button(page, 'Restore').click();
    await expect(status(page)).toHaveText('Custom skill restored.');
    await expect(picker(page)).toHaveValue(name);
    await expect(bodyBox(page)).toHaveValue(edited);
    await expect(retiredList(page).locator('li')).toHaveCount(0);

    expect(state.commits.map(c => [c.draft.operation, c.draft.expected_revision, c.preview_id, c.proof])).toEqual([
      ['create', 0, 'p1', 'proof-1'], ['edit', 1, 'p2', 'proof-2'],
      ['retire', 2, 'p3', 'proof-3'], ['restore', 3, 'p4', 'proof-4'],
    ]);
    expect(state.commits[0].draft).toEqual({ name, expected_revision: 0, operation: 'create', description, body });
    for (const c of state.commits.slice(2)) expect([c.draft.description, c.draft.body]).toEqual(['', '']);
  });
}

test('Agent skills · custom · preview and commit are also legal record names', async ({ page }) => {
  const state = await publisher(page, [seeded('preview'), seeded('commit')]);
  await page.goto(route);
  for (const target of ['preview', 'commit']) {
    await picker(page).selectOption(target);
    await expect(bodyBox(page)).toHaveValue(seeded(target).body);
    await bodyBox(page).fill(body);
    await button(page, 'Preview changes').click();
    await button(page, 'Publish changes').click();
    await expect(status(page)).toHaveText('Changes published.');
    expect(state.skills.get(target)?.body).toBe(body);
  }
});

test('Agent skills · custom · a create conflict keeps the new draft and never becomes an edit', async ({ page }) => {
  const state = await publisher(page);
  await page.goto(route);
  await fill(page, name);
  await button(page, 'Preview new skill').click();
  await expect(file(page)).toBeVisible();
  // Another publisher wins the name between preview and commit.
  state.skills.set(name, { ...seeded(name), description: 'Theirs', body: 'Their body\n' });
  await button(page, 'Create').click();
  await expect(status(page)).toHaveText(`${name} already exists. Names are never reused. Choose another name.`);
  await expect(picker(page)).toHaveValue('');
  await expect(nameBox(page)).toHaveValue(name);
  await expect(bodyBox(page)).toHaveValue(body);
  await expect(section(page).locator('#custom-name-rule')).toHaveText('This name is already in use or retired. Names are never reused.');
  await expect(button(page, 'Preview new skill')).toBeDisabled();
  expect(state.commits.map(c => c.draft.operation)).toEqual(['create']);
  expect(state.skills.get(name)!.body).toBe('Their body\n');
  await nameBox(page).fill(name + '-v2');
  await button(page, 'Preview new skill').click();
  await button(page, 'Create').click();
  await expect(status(page)).toHaveText('Custom skill created.');
  expect(state.commits.map(c => [c.draft.name, c.draft.operation])).toEqual([[name, 'create'], [name + '-v2', 'create']]);
});

test('Agent skills · custom · names follow the portable rule, reserve trawl- and include retired names', async ({ page }) => {
  await publisher(page, [seeded('old-runbook', true)]);
  await page.goto(route);
  await expect(retiredList(page).locator('li')).toHaveCount(1);
  await describeBox(page).fill(description);
  await bodyBox(page).fill(body);
  const rule = section(page).locator('#custom-name-rule');
  for (const bad of ['Upper', 'two--hyphens', '-lead', 'trail-', 'trawl-mine', 'under_score']) {
    await nameBox(page).fill(bad);
    await expect(rule).toHaveText(/lowercase letters, digits and single hyphens/);
    await expect(nameBox(page)).toHaveAttribute('aria-invalid', 'true');
    await expect(button(page, 'Preview new skill')).toBeDisabled();
  }
  await nameBox(page).fill('old-runbook');
  await expect(rule).toHaveText(/already in use or retired/);
  await expect(button(page, 'Preview new skill')).toBeDisabled();
  await nameBox(page).fill('a'.repeat(64));
  await expect(button(page, 'Preview new skill')).toBeEnabled();
  await describeBox(page).fill('   ');
  await expect(button(page, 'Preview new skill')).toBeDisabled();
  await describeBox(page).fill('é'.repeat(1025));
  await expect(describeBox(page)).toHaveAttribute('aria-invalid', 'true');
  await expect(button(page, 'Preview new skill')).toBeDisabled();
  await describeBox(page).fill('é'.repeat(1024));
  await expect(button(page, 'Preview new skill')).toBeEnabled();
  await bodyBox(page).fill('💡'.repeat(8192));
  await expect(bodyBox(page)).toHaveAttribute('aria-invalid', 'true');
  await expect(button(page, 'Preview new skill')).toBeDisabled();
});

test('Agent skills · custom · a full catalog refuses visibly and a retirement frees the slot for a restore', async ({ page }) => {
  const seed = Array.from({ length: 95 }, (_, i) => seeded(`runbook-${String(i).padStart(2, '0')}`));
  const state = await publisher(page, [...seed, seeded('old-runbook', true)]);
  await page.goto(route);
  await expect(section(page).locator('#custom-capacity')).toHaveText('95 of 95 custom slots in use');
  await expect(picker(page).locator('option')).toHaveCount(96);
  await expect(section(page)).toContainText('All custom slots are in use. Retire a custom skill before creating another.');
  await fill(page, 'one-more');
  await button(page, 'Preview new skill').click();
  await button(page, 'Create').click();
  await expect(status(page)).toHaveText(/Could not apply this change\. validation failed: The catalog is full \(100 active skills/);
  await expect(nameBox(page)).toHaveValue('one-more');
  await capture(page, 'capacity-refused');

  await retiredList(page).getByRole('button', { name: 'Open retired old-runbook' }).click();
  await expect(section(page)).toContainText('Retire another custom skill before restoring this one.');
  await button(page, 'Preview restore').click();
  await button(page, 'Restore').click();
  await expect(status(page)).toHaveText(/validation failed: The catalog is full \(100 active skills/);

  await picker(page).selectOption('runbook-00');
  await button(page, 'Preview retirement').click();
  await button(page, 'Retire').click();
  await expect(status(page)).toHaveText(/Custom skill retired/);
  await expect(section(page).locator('#custom-capacity')).toHaveText('94 of 95 custom slots in use');
  await retiredList(page).getByRole('button', { name: 'Open retired old-runbook' }).click();
  await button(page, 'Preview restore').click();
  await button(page, 'Restore').click();
  await expect(status(page)).toHaveText('Custom skill restored.');
  await expect(section(page).locator('#custom-capacity')).toHaveText('95 of 95 custom slots in use');
  expect(state.commits.map(c => [c.draft.name, c.draft.operation])).toEqual([
    ['one-more', 'create'], ['old-runbook', 'restore'], ['runbook-00', 'retire'], ['old-runbook', 'restore'],
  ]);
});

test('Agent skills · custom · retired names page past the first 25 and every one opens', async ({ page }) => {
  const seed = Array.from({ length: 30 }, (_, i) => seeded(`gone-${String(i).padStart(2, '0')}`, true));
  const state = await publisher(page, seed);
  await page.goto(route);
  await expect(retiredList(page).locator('li')).toHaveCount(25);
  await button(page, 'Show more retired skills').click();
  await expect(retiredList(page).locator('li')).toHaveCount(30);
  await expect(button(page, 'Show more retired skills')).toHaveCount(0);
  expect(state.reads).toContain('?retired=true&after=gone-24');
  await retiredList(page).getByRole('button', { name: 'Open retired gone-29' }).click();
  await expect(section(page).locator('#custom-current')).toHaveText('gone-29');
  await section(page).getByText('Retained content').click();
  await expect(page.getByLabel('Retained instructions')).toHaveJSProperty('textContent', '# gone-29\n');
});

test('Agent skills · custom · an edit racing retirement keeps the draft and cannot republish', async ({ page }) => {
  const state = await publisher(page, [seeded(name)]);
  await page.goto(route);
  await picker(page).selectOption(name);
  await bodyBox(page).fill('My edit\n');
  await button(page, 'Preview changes').click();
  await expect(file(page)).toBeVisible();
  state.skills.set(name, { ...seeded(name, true, 2) });
  await button(page, 'Publish changes').click();
  await expect(status(page)).toHaveText(`${name} is retired. Restore it before editing. Your unsaved text is still here.`);
  await expect(bodyBox(page)).toHaveCount(0);
  await section(page).getByText('Your unsaved edit').click();
  await expect(section(page).getByText(/My edit/)).toBeVisible();
  await expect(button(page, 'Preview restore')).toBeEnabled();
  expect(state.skills.get(name)!.retired).toBe(true);
  expect(state.commits).toHaveLength(1);
});

test('Agent skills · custom · a stale edit reloads the winner and requires a fresh preview', async ({ page }) => {
  const state = await publisher(page, [seeded(name)]);
  await page.goto(route);
  await picker(page).selectOption(name);
  await bodyBox(page).fill('Mine\n');
  await button(page, 'Preview changes').click();
  state.skills.set(name, { ...seeded(name, false, 2), body: 'Theirs\n', last_change: change(2, 'edit', 'other', 'Day shift') });
  await button(page, 'Publish changes').click();
  await expect(status(page)).toHaveText(`${name} or its preview changed. Review the current version and preview again.`);
  await expect(bodyBox(page)).toHaveValue('Mine\n');
  await expect(section(page)).toContainText('Edited by Day shift');
  await section(page).getByText('Current published version').click();
  await expect(page.getByLabel('Published instructions')).toHaveJSProperty('textContent', 'Theirs\n');
  await button(page, 'Preview changes').click();
  await button(page, 'Publish changes').click();
  await expect(status(page)).toHaveText('Changes published.');
  expect(state.commits.map(c => c.draft.expected_revision)).toEqual([1, 2]);
});

for (const outcome of ['saved', 'absent', 'taken'] as const) {
  test(`Agent skills · custom · a lost create reply checks revision 1 and never resends (${outcome})`, async ({ page }) => {
    const state = await publisher(page);
    await page.goto(route);
    await fill(page, name);
    await button(page, 'Preview new skill').click();
    await expect(file(page)).toBeVisible();
    state.outcome = 'lost';
    if (outcome === 'taken') {
      state.onCommit = () => { state.skills.set(name, seeded(name)); state.receipts.set(`${name}/1`, change(1, 'create', 'theirs')); };
    }
    await page.route(url => url.pathname === `${custom}/commit`, async r => {
      const c: Commit = r.request().postDataJSON();
      state.commits.push(c);
      state.onCommit?.(c);
      if (outcome === 'saved') {
        state.skills.set(name, { name, description, body, retired: false, revision: 1, last_change: change(1, 'create', c.preview_id) });
        state.receipts.set(`${name}/1`, change(1, 'create', c.preview_id));
      }
      await r.abort();
    });
    await button(page, 'Create').click();
    const message = {
      saved: 'Custom skill created.',
      absent: 'No change recorded yet. Preview again to retry.',
      taken: `${name} already exists. Names are never reused. Choose another name.`,
    }[outcome];
    await expect(status(page)).toHaveText(message);
    expect(state.commits).toHaveLength(1);
    expect(state.reads).toContain(`/${name}/1`);
    if (outcome === 'saved') {
      await expect(picker(page)).toHaveValue(name);
    } else {
      await expect(nameBox(page)).toHaveValue(name);
      await expect(bodyBox(page)).toHaveValue(body);
    }
  });
}

test('Agent skills · custom · an unconfirmed outcome locks the draft until a read-back succeeds', async ({ page }) => {
  const state = await publisher(page, [seeded(name)]);
  await page.goto(route);
  await picker(page).selectOption(name);
  await bodyBox(page).fill('Mine\n');
  await button(page, 'Preview changes').click();
  state.outcome = 'lost';
  await page.route(url => url.pathname === `${custom}/${name}/2`, r => r.fulfill({ status: 503 }), { times: 1 });
  await button(page, 'Publish changes').click();
  await expect(button(page, 'Check the revision again')).toBeVisible();
  await picker(page).selectOption('');
  await picker(page).selectOption(name);
  await expect(bodyBox(page)).toHaveAttribute('readonly', '');
  await expect(button(page, 'Preview changes')).toBeDisabled();
  await button(page, 'Check the revision again').click();
  await expect(status(page)).toHaveText('Changes published.');
  expect(state.commits).toHaveLength(1);
});

test('Agent skills · custom · a 400 shows the server reason and keeps the draft editable', async ({ page }) => {
  const state = await publisher(page);
  await page.goto(route);
  // The fields alone fit. Only the server can measure the generated file.
  const long = 'x'.repeat(32768 - Buffer.byteLength(description));
  await fill(page, name, description, long);
  await button(page, 'Preview new skill').click();
  await expect(status(page)).toHaveText('Could not apply this change. The complete SKILL.md exceeds 32768 UTF-8 bytes. Shorten the description or body.');
  await expect(bodyBox(page)).toHaveValue(long);
  expect(state.commits).toHaveLength(0);
  await bodyBox(page).fill(body);
  await button(page, 'Preview new skill').click();
  await expect(button(page, 'Create')).toBeEnabled();
});

test('Agent skills · custom · a live 403 removes the editor and leaves unsaved text to copy', async ({ page }) => {
  const state = await publisher(page);
  await page.goto(route);
  await fill(page, name);
  await button(page, 'Preview new skill').click();
  state.outcome = 'revoked';
  await page.getByRole('button', { name: 'Create', exact: true }).click();
  await expect(page.getByRole('alert')).toContainText('skill_write');
  await expect(bodyBox(page)).toHaveCount(0);
  await expect(page.locator(`nav.rail a[href="${route}"]`)).toHaveCount(0);
  await expect(page.getByText(/Unsaved custom skill draft/)).toContainText(name);
  await expect(page.locator('pre').filter({ hasText: description })).toContainText('Search `service:backup`');
  expect(state.commits).toHaveLength(1);
});

test('Agent skills · custom · delimiters and markup stay inert data in the draft and preview', async ({ page }) => {
  const state = await publisher(page);
  const attempts: string[] = [];
  page.on('request', req => { if (req.url().includes('tripwire')) attempts.push(req.url()); });
  await page.goto(route);
  const sneaky = 'Quote " and colon: ok\nname: injected\n日本語';
  const text = '---\nname: renamed\nallowed-tools: Bash\n---\n<img src="https://tripwire.invalid/a" onerror="throw Error()">\n![x](/tripwire)\n<script>throw Error()</script>\n';
  await fill(page, name, sneaky, text);
  await button(page, 'Preview new skill').click();
  await expect(file(page)).toHaveJSProperty('textContent', render({ name, description: sneaky, body: text }));
  await expect(file(page).locator('*')).toHaveCount(0);
  expect(state.previews[0]).toEqual({ name, expected_revision: 0, operation: 'create', description: sneaky, body: text });
  await bodyBox(page).fill(text + 'edit');
  await expect(file(page)).toHaveCount(0);
  await expect(button(page, 'Create')).toHaveCount(0);
  await picker(page).selectOption('');
  expect(await page.evaluate(() => JSON.stringify([localStorage, sessionStorage, location.href]))).not.toContain('tripwire');
  await page.reload();
  await expect(bodyBox(page)).toHaveValue('');
  expect(attempts).toEqual([]);
  expect(state.commits).toHaveLength(0);
  const control = new URL('/tripwire', page.url()).href;
  await page.route(control, r => r.fulfill({ status: 204 }), { times: 1 });
  expect(await page.evaluate(url => fetch(url).then(r => r.status), control)).toBe(204);
  expect(attempts).toEqual([control]);
});

test('Agent skills · custom · an older preview arriving last cannot authorize a different draft', async ({ page }) => {
  const state = await publisher(page);
  let release!: () => void;
  const held = new Promise<void>(resolve => { release = resolve; });
  await page.route(url => url.pathname === `${custom}/preview`, async r => {
    await held;
    await r.fulfill({ json: { text: 'Old file', digest: 'sha256:old', proof: 'obsolete', preview_id: 'old' } });
  }, { times: 1 });
  await page.goto(route);
  await fill(page, name, description, 'Old body\n');
  const sent = page.waitForRequest(req => new URL(req.url()).pathname === `${custom}/preview`);
  await button(page, 'Preview new skill').click();
  const older = await sent;
  await bodyBox(page).fill(body);
  await button(page, 'Preview new skill').click();
  await expect(file(page)).toContainText('Search `service:backup`');
  release();
  await (await older.response())!.finished();
  await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  await expect(file(page)).toContainText('Search `service:backup`');
  await button(page, 'Create').click();
  await expect(status(page)).toHaveText('Custom skill created.');
  expect(state.commits).toEqual([{ draft: { name, expected_revision: 0, operation: 'create', description, body }, preview_id: 'p1', proof: 'proof-1' }]);
});

test('Agent skills · custom · drafts for several skills survive switching and a 401 discards them', async ({ page }) => {
  await publisher(page, [seeded('first-runbook'), seeded('second-runbook')]);
  await page.goto(route);
  await picker(page).selectOption('first-runbook');
  await bodyBox(page).fill('First draft\n');
  await picker(page).selectOption('second-runbook');
  await expect(bodyBox(page)).toHaveValue('# second-runbook\n');
  await picker(page).selectOption('');
  await nameBox(page).fill('third-runbook');
  await picker(page).selectOption('first-runbook');
  await expect(bodyBox(page)).toHaveValue('First draft\n');
  await picker(page).selectOption('');
  await expect(nameBox(page)).toHaveValue('third-runbook');

  await page.route(url => url.pathname === `${custom}/preview`, r => r.fulfill({ status: 401, json: { error: { code: 'auth_error', message: 'expired' } } }));
  await picker(page).selectOption('first-runbook');
  await button(page, 'Preview changes').click();
  await expect(page).toHaveURL(`/login?return_to=${encodeURIComponent(route)}`);
  expect(await page.evaluate(() => JSON.stringify([localStorage, sessionStorage]))).not.toContain('First draft');
});

for (const operation of ['retire', 'restore'] as const) {
  test(`Agent skills · custom · opening a cached skill after a remote ${operation}`, async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    const retiring = operation === 'retire';
    const initial = seeded(name, !retiring, retiring ? 1 : 2);
    const state = await publisher(page, [initial, seeded('other')]);
    await page.goto(route);
    const openRetired = () => button(page, 'Open retired ' + name).click();
    if (retiring) {
      await picker(page).selectOption(name);
      await bodyBox(page).fill('My private edit');
    } else {
      await openRetired();
      await expect(button(page, 'Preview restore')).toBeEnabled();
    }
    await picker(page).selectOption('other');
    await bodyBox(page).fill('Change another skill to refresh the lists');
    const revision = initial.revision + 1;
    state.skills.set(name, {
      ...initial, retired: retiring, revision,
      last_change: change(revision, operation, 'elsewhere', 'Day shift'),
    });
    await button(page, 'Preview changes').click();
    await button(page, 'Publish changes').click();
    await expect(status(page)).toHaveText('Changes published.');
    if (retiring) await openRetired();
    else await picker(page).selectOption(name);
    await expect(section(page).locator('#custom-current')).toHaveText(name);
    await expect(section(page)).toContainText(/Revision [0-9]/);
    if (process.env.SKILL_CAPTURES) {
      await picker(page).evaluate(el => el.scrollIntoView({ block: 'start' }));
      await capture(page, 'reopen-' + operation);
    }
    await expect(section(page)).toContainText('Day shift');
    await expect(section(page)).toContainText('Revision ' + revision);
    if (retiring) {
      await expect(picker(page).locator('option:checked')).toHaveText(name + ' (retired)');
      await expect(button(page, 'Preview restore')).toBeEnabled();
      await expect(bodyBox(page)).toHaveCount(0);
      await section(page).getByText('Your unsaved edit', { exact: true }).click();
      await expect(section(page).getByText('My private edit')).toBeVisible();
    } else {
      await expect(bodyBox(page)).toHaveValue(initial.body);
      await expect(button(page, 'Preview retirement')).toBeEnabled();
      await expect(button(page, 'Preview restore')).toHaveCount(0);
    }
    expect(state.commits.map(c => c.draft.name)).toEqual(['other']);
  });
}

test('Agent skills · custom · reopening after a read failure preserves the private draft and checks the new revision', async ({ page }) => {
  const state = await publisher(page, [seeded(name)]);
  await page.goto(route);
  await picker(page).selectOption(name);
  await bodyBox(page).fill('My version');
  await picker(page).selectOption('');
  state.skills.set(name, { ...seeded(name, false, 2), body: 'A newer version', last_change: change(2, 'edit', 'remote', 'Day shift') });
  await page.route(url => url.pathname === `${custom}/${name}`, r => r.fulfill({ status: 503 }), { times: 1 });
  await picker(page).selectOption(name);
  await expect(bodyBox(page)).toHaveCount(0);
  await button(page, 'Retry loading').click();
  await expect(bodyBox(page)).toHaveValue('My version');
  await expect(status(page)).toContainText('changed');
  await section(page).getByText('Current published version').click();
  await expect(page.getByLabel('Published instructions')).toHaveText('A newer version');
  await button(page, 'Preview changes').click();
  await expect(file(page)).toContainText('My version');
  expect(state.previews.at(-1)?.expected_revision).toBe(2);
  expect(state.commits).toHaveLength(0);
});

test('Agent skills · custom · a late read cannot undo a newer retirement on reopen', async ({ page }) => {
  const first = seeded(name);
  const state = await publisher(page, [first]);
  let release!: () => void;
  const held = new Promise<void>(resolve => { release = resolve; });
  const path = `${custom}/${name}`;
  await page.route(url => url.pathname === path, async r => {
    await held;
    await r.fulfill({ json: first });
  }, { times: 1 });
  await page.goto(route);
  const sent = page.waitForRequest(req => new URL(req.url()).pathname === path);
  await picker(page).selectOption(name);
  const older = await sent;
  await picker(page).selectOption('');
  state.skills.set(name, seeded(name, true, 2));
  await picker(page).selectOption(name);
  await expect(button(page, 'Preview restore')).toBeEnabled();
  await expect(button(page, 'Open retired ' + name)).toBeVisible();
  release();
  await (await older.response())!.finished();
  await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  await expect(section(page)).toContainText('Revision 2');
  await expect(bodyBox(page)).toHaveCount(0);
  await expect(button(page, 'Preview restore')).toBeEnabled();
});

for (const winner of ['edit', 'retire', 'edit then retire'] as const) {
  test(`Agent skills · custom · untouched retirement conflict after a competing ${winner} shows no draft`, async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    const initial = seeded(name);
    const state = await publisher(page, [initial]);
    await page.goto(route);
    await picker(page).selectOption(name);
    await button(page, 'Preview retirement').click();
    await expect(file(page)).toBeVisible();
    const retired = winner !== 'edit';
    const revision = winner === 'edit then retire' ? 3 : 2;
    const current = {
      ...initial, retired, revision,
      ...(winner === 'retire' ? {} : { description: 'Use the new procedure for a failed job.', body: 'Check the new snapshot first.' }),
      last_change: change(revision, retired ? 'retire' : 'edit', 'theirs', 'Day shift'),
    };
    state.skills.set(name, current);
    await button(page, 'Retire').click();
    await expect(section(page)).toContainText('Day shift');
    await expect(section(page)).toContainText('Revision ' + revision);
    if (retired) {
      await expect(section(page).getByText('Your unsaved edit', { exact: true })).toHaveCount(0);
      await expect(status(page)).toHaveText(`${name} is retired. Restore it before editing.`);
      await section(page).getByText('Retained content', { exact: true }).click();
      await expect(page.getByLabel('Retained instructions')).toHaveJSProperty('textContent', current.body);
      await expect(button(page, 'Preview restore')).toBeEnabled();
    } else {
      if (process.env.SKILL_CAPTURES) {
        await picker(page).evaluate(el => el.scrollIntoView({ block: 'start' }));
        await capture(page, 'retirement-conflict');
      }
      await expect(describeBox(page)).toHaveValue(current.description);
      await expect(bodyBox(page)).toHaveValue(current.body);
      await expect(button(page, 'Preview changes')).toBeDisabled();
      await picker(page).selectOption('');
      await picker(page).selectOption(name);
      await expect(bodyBox(page)).toHaveValue(current.body);
      await expect(button(page, 'Preview changes')).toBeDisabled();
    }
    expect(state.commits).toHaveLength(1);
  });
}

for (const operation of ['restore', 'edit'] as const) {
  test(`Agent skills · custom · a superseded ${operation} with a lost reply keeps only real local edits`, async ({ page }) => {
    const restoring = operation === 'restore';
    const initial = seeded(name, restoring, restoring ? 2 : 1);
    const state = await publisher(page, [initial]);
    await page.goto(route);
    if (restoring) {
      await button(page, 'Open retired ' + name).click();
    } else {
      await picker(page).selectOption(name);
      await bodyBox(page).fill('My procedure');
    }
    await button(page, restoring ? 'Preview restore' : 'Preview changes').click();
    await expect(file(page)).toBeVisible();
    const ours = initial.revision + 1;
    state.outcome = 'lost';
    // A second publisher commits between our write and the recovery read.
    await page.route(url => url.pathname === `${custom}/${name}`, async r => {
      state.skills.set(name, {
        ...initial, description, body, retired: false, revision: ours + 1,
        last_change: change(ours + 1, 'edit', 'theirs', 'Day shift'),
      });
      await r.fallback();
    }, { times: 1 });
    await button(page, restoring ? 'Restore' : 'Publish changes').click();
    await expect(status(page)).toContainText(`saved at revision ${ours} and later replaced`);
    await expect(section(page)).toContainText('Edited by Day shift');
    if (restoring) {
      await expect(describeBox(page)).toHaveValue(description);
      await expect(bodyBox(page)).toHaveValue(body);
      await expect(button(page, 'Preview changes')).toBeDisabled();
    } else {
      await expect(describeBox(page)).toHaveValue(description);
      await expect(bodyBox(page)).toHaveValue('My procedure');
      await section(page).getByText('Current published version').click();
      await expect(page.getByLabel('Published instructions')).toHaveJSProperty('textContent', body);
    }
    expect(state.commits).toHaveLength(1);
    expect(state.reads).toContain(`/${name}/${ours}`);
  });
}

for (const trigger of ['conflict', 'reopen after failure'] as const) {
  test(`Agent skills · custom · ${trigger} keeps only the edited field on the next publish`, async ({ page }) => {
    const state = await publisher(page, [seeded(name)]);
    await page.goto(route);
    await picker(page).selectOption(name);
    const localBody = trigger === 'conflict';
    if (localBody) {
      await bodyBox(page).fill(body);
      await button(page, 'Preview changes').click();
      await expect(file(page)).toBeVisible();
    } else {
      await describeBox(page).fill(description);
      await picker(page).selectOption('');
    }
    state.skills.set(name, {
      ...seeded(name, false, 2), ...(localBody ? { description } : { body }),
      last_change: change(2, 'edit', 'theirs', 'Day shift'),
    });
    if (localBody) {
      await button(page, 'Publish changes').click();
    } else {
      await page.route(url => url.pathname === `${custom}/${name}`, r => r.fulfill({ status: 503 }), { times: 1 });
      await picker(page).selectOption(name);
      await button(page, 'Retry loading').click();
    }
    await expect(section(page)).toContainText('Revision 2');
    if (process.env.SKILL_CAPTURES) {
      await picker(page).evaluate(el => el.scrollIntoView({ block: 'start' }));
      await capture(page, localBody ? 'mixed-conflict' : 'mixed-reopen');
    }
    await expect(describeBox(page)).toHaveValue(description);
    await expect(bodyBox(page)).toHaveValue(body);
    await button(page, 'Preview changes').click();
    await expect(file(page)).toHaveJSProperty('textContent', render({ name, description, body }));
    await button(page, 'Publish changes').click();
    await expect(status(page)).toHaveText('Changes published.');
    expect(state.skills.get(name)).toMatchObject({ revision: 3, description, body });
  });
}

test('Agent skills · custom · retired list reports empty only after a successful read', async ({ page }) => {
  await publisher(page);
  let release!: () => void;
  const held = new Promise<void>(resolve => { release = resolve; });
  const retiredRequest = (url: URL) => url.pathname === custom && url.searchParams.get('retired') === 'true';
  await page.route(retiredRequest, async r => {
    await held;
    await r.fulfill({ status: 503 });
  }, { times: 1 });
  await Promise.all([page.waitForRequest(req => retiredRequest(new URL(req.url()))), page.goto(route)]);
  const empty = section(page).getByText('No retired custom skills.', { exact: true });
  await expect(retiredList(page)).toBeAttached();
  try {
    await expect(section(page).getByText('Loading retired skills…')).toBeVisible();
    await expect(empty).toHaveCount(0);
  } finally {
    release();
  }
  await expect(button(page, 'Reload lists')).toBeVisible();
  if (process.env.SKILL_CAPTURES) {
    await section(page).evaluate(el => el.scrollIntoView({ block: 'end' }));
    await capture(page, 'retired-error');
  }
  await expect(section(page)).toContainText('Could not refresh retired skills.');
  await expect(empty).toHaveCount(0);
  await button(page, 'Reload lists').click();
  await expect(empty).toBeVisible();
  await expect(button(page, 'Reload lists')).toHaveCount(0);
});

for (const [operation, preview, commit] of [
  ['create', 'Preview new skill', 'Create'],
  ['retire', 'Preview retirement', 'Retire'],
  ['restore', 'Preview restore', 'Restore'],
] as const) {
  for (const list of ['active', 'retired']) {
    test(`Agent skills · custom · ${operation} stays visible through a delayed and failed ${list} list refresh`, async ({ page }) => {
      const seed = operation === 'create' ? [] : [seeded(name, operation === 'restore', operation === 'restore' ? 2 : 1)];
      const state = await publisher(page, seed);
      await page.goto(route);
      const capacity = section(page).locator('#custom-capacity');
      await expect(capacity).toContainText('custom slots in use');
      if (operation === 'create') await fill(page, name);
      else if (operation === 'restore') await button(page, 'Open retired ' + name).click();
      else await picker(page).selectOption(name);
      await button(page, preview).click();
      await expect(file(page)).toBeVisible();

      const matches = (url: URL) => url.pathname === custom && url.searchParams.get('retired') === String(list === 'retired');
      let release!: () => void;
      const held = new Promise<void>(resolve => { release = resolve; });
      await page.route(matches, async r => {
        await held;
        await r.fulfill({ status: 503 });
      }, { times: 1 });
      const retired = operation === 'retire';
      const check = async () => {
        await expect(section(page)).toContainText(retired ? 'Retired ·' : 'Active ·');
        await expect(picker(page).locator('option:checked')).toHaveText(retired ? name + ' (retired)' : name);
        await expect(capacity).toHaveText(`${retired ? 0 : 1} of 95 custom slots in use`);
        await expect(button(page, 'Open retired ' + name)).toHaveCount(retired ? 1 : 0);
        expect(state.commits).toHaveLength(1);
      };
      try {
        await Promise.all([page.waitForRequest(req => matches(new URL(req.url()))), button(page, commit).click()]);
        await expect(section(page)).toContainText('Loading retired skills…');
        await check();
      } finally {
        release();
      }
      await expect(button(page, 'Reload lists')).toBeVisible();
      await check();
      if (process.env.SKILL_CAPTURES) {
        await section(page).locator('#custom-heading').evaluate(el => el.scrollIntoView({ block: 'start' }));
        await capture(page, `${operation}-failed-${list}`);
      }
      // Only a successful reload can reveal another publisher's retirement.
      const other = seeded('retired-elsewhere', true, 2);
      state.skills.set(other.name, other);
      await button(page, 'Reload lists').click();
      await expect(button(page, 'Open retired ' + other.name)).toBeVisible();
      await expect(button(page, 'Reload lists')).toHaveCount(0);
      await check();
    });
  }
}

for (const initial of ['unavailable', 'full']) {
  test(`Agent skills · custom · creation keeps the new name without guessing a count when the list was ${initial}`, async ({ page }) => {
    const full = initial === 'full';
    const others = Array.from({ length: full ? 95 : 1 }, (_, i) => seeded('other-' + i));
    const state = await publisher(page, others);
    const capacity = section(page).locator('#custom-capacity');
    const failList = (times: number) => page.route(
      url => url.pathname === custom && url.searchParams.get('retired') === 'false',
      r => r.fulfill({ status: 503 }), { times },
    );
    if (!full) await failList(2);
    await page.goto(route);
    if (full) {
      await expect(capacity).toHaveText('95 of 95 custom slots in use');
      state.skills.set('other-0', seeded('other-0', true, 2));
      await failList(1);
    } else {
      await expect(button(page, 'Reload lists')).toBeVisible();
    }
    await fill(page, name);
    await button(page, 'Preview new skill').click();
    await button(page, 'Create').click();
    await expect(status(page)).toHaveText('Custom skill created.');
    await expect(button(page, 'Reload lists')).toBeVisible();
    await expect(picker(page).locator('option:checked')).toHaveText(name);
    await expect(capacity).toBeEmpty();
    await picker(page).selectOption('');
    await picker(page).selectOption(name);
    await expect(bodyBox(page)).toHaveValue(body);
    await button(page, 'Reload lists').click();
    await expect(capacity).toHaveText(`${full ? 95 : 2} of 95 custom slots in use`);
    expect(state.commits).toHaveLength(1);
  });
}
