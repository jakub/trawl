import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { after, before, describe, test } from 'node:test';
import { distDir, docsDir, startWorker } from './harness.js';

const NOT_UPLOADED = new Set(['CNAME', '.nojekyll', '.assetsignore', '_headers']);

let worker;

before(async () => {
  worker = await startWorker();
});

after(async () => {
  await worker?.stop();
});

function distFiles(dir = distDir) {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) return distFiles(full);
    const relative = path.relative(distDir, full).split(path.sep);
    return NOT_UPLOADED.has(relative.join('/')) ? [] : [relative];
  });
}

function urlPath(segments) {
  return `/${segments.map(encodeURIComponent).join('/')}`;
}

async function follow(target, headers = {}) {
  const hops = [];
  let current = target;
  for (let hop = 0; hop < 4; hop += 1) {
    const response = await worker.get(current, { headers });
    if (response.status < 300 || response.status >= 400) {
      return { ...response, url: current, hops };
    }
    hops.push(response.status);
    current = new URL(response.headers.location, 'http://worker').pathname;
  }
  throw new Error(`${target} redirected more than 4 times`);
}

describe('every docs path resolves to its file', () => {
  const files = distFiles();
  const pageNotFound = readFileSync(path.join(distDir, '404.html'));

  test('dist holds the pages the walk relies on', () => {
    const names = new Set(files.map((segments) => segments.join('/')));
    for (const name of ['index.html', '404.html', 'release.json', 'gpg.key', 'sitemap-index.xml']) {
      assert.ok(names.has(name), name);
    }
    assert.ok(files.filter((segments) => segments.at(-1) === 'index.html').length > 10);
  });

  test('each directory URL, with and without its trailing slash', async () => {
    const indexes = files.filter((segments) => segments.at(-1) === 'index.html');
    for (const segments of indexes) {
      const expected = readFileSync(path.join(distDir, ...segments));
      const dir = segments.slice(0, -1);
      const slashed = dir.length === 0 ? '/' : `${urlPath(dir)}/`;
      const direct = await worker.get(slashed);
      assert.equal(direct.status, 200, slashed);
      assert.deepEqual(direct.body, expected, slashed);
      if (dir.length > 0) {
        const bare = await follow(urlPath(dir));
        assert.equal(bare.status, 200, urlPath(dir));
        assert.equal(bare.url, slashed);
        assert.deepEqual(bare.body, expected, urlPath(dir));
      }
    }
  });

  test('every other file at its own path', async () => {
    const others = files.filter((segments) => segments.at(-1) !== 'index.html' && segments.join('/') !== '404.html');
    assert.ok(others.length > 0);
    for (const segments of others) {
      const target = urlPath(segments);
      const response = await worker.get(target);
      assert.equal(response.status, 200, target);
      assert.deepEqual(response.body, readFileSync(path.join(distDir, ...segments)), target);
    }
  });

  test('/404.html ends at the not-found page', async () => {
    const response = await follow('/404.html');
    assert.deepEqual(response.body, pageNotFound);
    assert.equal(response.url, '/404');
    assert.equal(response.status, 200);
  });

  for (const navigate of [false, true]) {
    test(`a missing docs path answers 404.html with status 404 (Sec-Fetch-Mode navigate: ${navigate})`, async () => {
      const headers = navigate ? { 'sec-fetch-mode': 'navigate' } : {};
      for (const target of ['/no-such-page', '/no-such-page/', '/reference/no-such-page', '/no-such-file.png']) {
        const response = await worker.get(target, { headers });
        assert.equal(response.status, 404, target);
        assert.deepEqual(response.body, pageNotFound, target);
      }
    });
  }
});

describe('upload exclusions', () => {
  for (const target of ['/CNAME', '/.nojekyll']) {
    test(`${target} is not served`, async () => {
      const response = await worker.get(target);
      assert.equal(response.status, 404);
    });
  }

  test('positive control: a sibling file from docs/public is served', async () => {
    const response = await worker.get('/favicon.svg');
    assert.equal(response.status, 200);
    assert.deepEqual(response.body, readFileSync(path.join(docsDir, 'public', 'favicon.svg')));
  });
});

describe('asset headers', () => {
  test('/gpg.key is the committed key, served as application/pgp-keys with a short revalidating cache', async () => {
    const response = await worker.get('/gpg.key');
    assert.equal(response.status, 200);
    assert.equal(response.headers['content-type'], 'application/pgp-keys');
    assert.equal(response.headers['cache-control'], 'public, max-age=300, must-revalidate');
    assert.deepEqual(response.body, readFileSync(path.join(docsDir, 'public', 'gpg.key')));
  });

  test('/_astro/* is immutable', async () => {
    const astro = readdirSync(path.join(distDir, '_astro'));
    assert.ok(astro.length > 0);
    const response = await worker.get(`/_astro/${encodeURIComponent(astro[0])}`);
    assert.equal(response.status, 200);
    assert.equal(response.headers['cache-control'], 'public, max-age=31536000, immutable');
  });

  test('HTML, /release.json and /pagefind/* keep the default revalidation', async () => {
    const pagefind = readdirSync(path.join(distDir, 'pagefind')).find((name) => name.endsWith('.js'));
    for (const target of ['/', '/release.json', `/pagefind/${pagefind}`]) {
      const response = await worker.get(target);
      assert.equal(response.status, 200, target);
      assert.doesNotMatch(response.headers['cache-control'] ?? '', /immutable/, target);
      assert.doesNotMatch(response.headers['cache-control'] ?? '', /max-age=[1-9]/, target);
    }
  });

  test('no HSTS or CSP from the Worker', async () => {
    for (const target of ['/', '/gpg.key']) {
      const response = await worker.get(target);
      assert.equal(response.headers['strict-transport-security'], undefined, target);
      assert.equal(response.headers['content-security-policy'], undefined, target);
    }
  });
});
