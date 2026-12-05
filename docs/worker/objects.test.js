import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { after, before, describe, test } from 'node:test';
import { distDir, startWorker } from './harness.js';

const IMMUTABLE = 'public, max-age=31536000, immutable, no-transform';
const REVALIDATE = 'no-cache, no-transform';
const NO_STORE = 'no-store, no-transform';
const TEXT = 'text/plain; charset=utf-8';
const DEB_KEY = 'apt/pool/trawl-cli_0.9.5_amd64.deb';
const DEB = randomBytes(1000);
const PLUS_KEY = 'apt/pool/trawl-cli_0.9.5+deb12_arm64.deb';

const classes = [
  { key: DEB_KEY, body: DEB, uploadType: 'text/html', type: 'application/vnd.debian.binary-package', cache: IMMUTABLE },
  { key: 'apt/dists/stable/InRelease', uploadType: 'application/octet-stream', type: TEXT, cache: REVALIDATE },
  { key: 'apt/dists/stable/Release', uploadType: 'text/html', type: TEXT, cache: REVALIDATE },
  { key: 'apt/dists/stable/Release.gpg', uploadType: 'text/plain', type: 'application/pgp-signature', cache: REVALIDATE },
  { key: 'apt/dists/stable/main/binary-amd64/Packages', uploadType: 'application/json', type: TEXT, cache: REVALIDATE },
  { key: 'apt/dists/stable/main/binary-arm64/Packages.gz', uploadType: 'text/plain', uploadEncoding: 'gzip', type: 'application/gzip', cache: REVALIDATE },
  { key: `apt/dists/stable/main/binary-amd64/by-hash/SHA256/${'ab'.repeat(32)}`, uploadType: 'text/html', type: 'application/octet-stream', cache: IMMUTABLE },
  { key: 'symbols/trawld/4C4C2B1E9A0B3F7D0000000000000000/trawld.sym', uploadType: 'application/octet-stream', type: TEXT, cache: IMMUTABLE },
  { key: 'symbols/libduckdb.so/0A1B2C3D4E5F60718293A4B5C6D7E8F90/libduckdb.so.sym', uploadType: 'text/html', type: TEXT, cache: IMMUTABLE },
].map((entry, index) => ({ body: Buffer.from(`object ${index} ${entry.key}\n`), ...entry }));

const TRAP_KEYS = [
  'apt', 'symbols', 'apt/', 'symbols/', 'apt/pool/',
  'apt//pool/trawl-cli_0.9.5_amd64.deb',
  'apt/pool//trawl-cli_0.9.5_amd64.deb',
  'apt/dists/../pool/trawl-cli_0.9.5_amd64.deb',
  'apt/../apt/pool/trawl-cli_0.9.5_amd64.deb',
  'apt/pool/./trawl-cli_0.9.5_amd64.deb',
];

const LONGEST_KEY = `apt/pool/x${'\u00e9'.repeat(505)}.deb`;
const TOO_LONG_KEY = `apt/pool/xx${'\u00e9'.repeat(505)}.deb`;

const objects = [
  ...classes,
  { key: LONGEST_KEY, body: Buffer.from('longest\n'), uploadType: 'text/plain' },
  { key: PLUS_KEY, body: Buffer.from('plus\n'), uploadType: 'text/html' },
  ...TRAP_KEYS.map((key) => ({ key, body: Buffer.from('trap\n'), uploadType: 'text/plain' })),
];

function encodedPath(key) {
  return `/${key.split('/').map(encodeURIComponent).join('/')}`;
}

const DAYS = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday'];
const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];

function obsoleteDate(imfFixdate, form) {
  const date = new Date(Date.parse(imfFixdate));
  const time = date.toISOString().slice(11, 19);
  const day = DAYS[date.getUTCDay()];
  const month = MONTHS[date.getUTCMonth()];
  if (form === 'rfc850') {
    const dd = String(date.getUTCDate()).padStart(2, '0');
    const yy = String(date.getUTCFullYear() % 100).padStart(2, '0');
    return `${day}, ${dd}-${month}-${yy} ${time} GMT`;
  }
  return `${day.slice(0, 3)} ${month} ${String(date.getUTCDate()).padStart(2, ' ')} ${time} ${date.getUTCFullYear()}`;
}

function rfc850AroundFiftyYears(days) {
  const date = new Date();
  date.setUTCHours(0, 0, 0, 0);
  date.setUTCFullYear(date.getUTCFullYear() + 50);
  date.setUTCDate(date.getUTCDate() + days);
  if (days > 0) date.setUTCFullYear(date.getUTCFullYear() - 100);
  return obsoleteDate(date.toUTCString(), 'rfc850');
}

let worker;
let etag;
let lastModified;

before(async () => {
  worker = await startWorker(objects);
  const response = await worker.get(`/${DEB_KEY}`, { method: 'HEAD' });
  etag = response.headers.etag;
  lastModified = response.headers['last-modified'];
});

after(async () => {
  await worker?.stop();
});

describe('200 and HEAD', () => {
  test('GET answers 200 with the object bytes and its validators', async () => {
    const response = await worker.get(`/${DEB_KEY}`);
    assert.equal(response.status, 200);
    assert.deepEqual(response.body, DEB);
    assert.equal(response.headers['content-length'], '1000');
    assert.match(response.headers.etag, /^"[^"]+"$/);
    assert.ok(!Number.isNaN(Date.parse(response.headers['last-modified'])));
    assert.equal(response.headers['accept-ranges'], 'bytes');
  });

  test('HEAD sends the GET headers and no body', async () => {
    const getResponse = await worker.get(`/${DEB_KEY}`);
    const response = await worker.get(`/${DEB_KEY}`, { method: 'HEAD' });
    assert.equal(response.status, 200);
    assert.equal(response.body.length, 0);
    for (const name of ['content-length', 'etag', 'last-modified', 'accept-ranges', 'content-type', 'cache-control']) {
      assert.equal(response.headers[name], getResponse.headers[name], name);
    }
  });

  test('a key with a plus sign answers both raw and percent-encoded', async () => {
    for (const target of ['/apt/pool/trawl-cli_0.9.5+deb12_arm64.deb', '/apt/pool/trawl-cli_0.9.5%2Bdeb12_arm64.deb']) {
      const response = await worker.get(target);
      assert.equal(response.status, 200, target);
      assert.equal(response.body.toString(), 'plus\n');
    }
  });
});

describe('content type and cache control come from the key, not the upload', () => {
  for (const entry of classes) {
    test(`${entry.key} uploaded as ${entry.uploadType}`, async () => {
      for (const method of ['GET', 'HEAD']) {
        const response = await worker.get(`/${entry.key}`, { method });
        assert.equal(response.status, 200, method);
        assert.equal(response.headers['content-type'], entry.type, method);
        assert.equal(response.headers['cache-control'], entry.cache, method);
        assert.equal(response.headers['content-encoding'], undefined, method);
        assert.equal(response.headers['content-length'], String(entry.body.length), method);
        if (method === 'GET') assert.deepEqual(response.body, entry.body);
      }
    });
  }
});

describe('Accept-Encoding: gzip', () => {
  for (const entry of classes) {
    test(`${entry.key} carries no-transform when the client accepts gzip`, async () => {
      const response = await worker.get(`/${entry.key}`, { headers: { 'accept-encoding': 'gzip, br' } });
      assert.equal(response.status, 200);
      assert.match(response.headers['cache-control'], /, no-transform$/);
    });
  }

  for (const entry of classes.filter(({ type }) => type !== TEXT)) {
    test(`${entry.key} keeps Content-Length, its strong ETag and identity bytes`, async () => {
      const plainResponse = await worker.get(`/${entry.key}`);
      const response = await worker.get(`/${entry.key}`, { headers: { 'accept-encoding': 'gzip, br' } });
      assert.equal(response.status, 200);
      assert.equal(response.headers['content-encoding'], undefined);
      assert.equal(response.headers['content-length'], String(entry.body.length));
      assert.match(response.headers.etag, /^"[^"]+"$/);
      assert.equal(response.headers.etag, plainResponse.headers.etag);
      assert.deepEqual(response.body, entry.body);
    });
  }
});

describe('conditional requests', () => {
  test('304 on a matching If-None-Match', async () => {
    const response = await worker.get(`/${DEB_KEY}`, { headers: { 'if-none-match': etag } });
    assert.equal(response.status, 304);
    assert.equal(response.body.length, 0);
    assert.equal(response.headers.etag, etag);
    assert.equal(response.headers['cache-control'], IMMUTABLE);
  });

  test('304 on a weak If-None-Match in a list', async () => {
    const response = await worker.get(`/${DEB_KEY}`, { headers: { 'if-none-match': `"other", W/${etag}` } });
    assert.equal(response.status, 304);
  });

  test('304 on an If-None-Match list with OWS, empty elements and a comma inside a tag', async () => {
    const response = await worker.get(`/${DEB_KEY}`, { headers: { 'if-none-match': `"a,b" ,, \t${etag}\t,` } });
    assert.equal(response.status, 304);
  });

  for (const [name, value] of [
    ['a lowercase weak prefix', () => `w/${etag}`],
    ['text around the tag', () => `garbage${etag}garbage`],
    ['a malformed member after a match', () => `${etag}, garbage`],
    ['an unquoted tag', () => etag.slice(1, -1)],
    ['a star inside a list', () => `"other", *`],
  ]) {
    test(`a malformed If-None-Match with ${name} is ignored`, async () => {
      const response = await worker.get(`/${DEB_KEY}`, { headers: { 'if-none-match': value() } });
      assert.equal(response.status, 200);
      assert.deepEqual(response.body, DEB);
    });
  }

  test('a malformed If-None-Match is ignored, so If-Modified-Since still applies', async () => {
    const response = await worker.get(`/${DEB_KEY}`, {
      headers: { 'if-none-match': `w/${etag}`, 'if-modified-since': lastModified },
    });
    assert.equal(response.status, 304);
  });

  test('200 on a different If-None-Match, which also overrides If-Modified-Since', async () => {
    const response = await worker.get(`/${DEB_KEY}`, {
      headers: { 'if-none-match': '"other"', 'if-modified-since': lastModified },
    });
    assert.equal(response.status, 200);
    assert.deepEqual(response.body, DEB);
  });

  test('304 on If-Modified-Since equal to Last-Modified', async () => {
    const response = await worker.get(`/${DEB_KEY}`, { headers: { 'if-modified-since': lastModified } });
    assert.equal(response.status, 304);
  });

  test('200 on If-Modified-Since before Last-Modified', async () => {
    const earlier = new Date(Date.parse(lastModified) - 1000).toUTCString();
    const response = await worker.get(`/${DEB_KEY}`, { headers: { 'if-modified-since': earlier } });
    assert.equal(response.status, 200);
  });

  for (const form of ['rfc850', 'asctime']) {
    test(`304 on If-Modified-Since equal to Last-Modified in ${form} form`, async () => {
      const response = await worker.get(`/${DEB_KEY}`, { headers: { 'if-modified-since': obsoleteDate(lastModified, form) } });
      assert.equal(response.status, 304);
    });
  }

  for (const value of ['2099', '2099-01-01', 'Fri, 01 Jan 2100 00:00:00 UTC', 'Fri, 1 Jan 2100 00:00:00 GMT', 'Fri, 31 Feb 2100 00:00:00 GMT']) {
    test(`If-Modified-Since ${value} is not an HTTP-date and is ignored`, async () => {
      const response = await worker.get(`/${DEB_KEY}`, { headers: { 'if-modified-since': value } });
      assert.equal(response.status, 200);
    });
  }

  for (const value of ['2000', '2000-01-01T00:00:00Z']) {
    test(`If-Unmodified-Since ${value} is not an HTTP-date and is ignored`, async () => {
      const response = await worker.get(`/${DEB_KEY}`, { headers: { 'if-unmodified-since': value } });
      assert.equal(response.status, 200);
    });
  }

  for (const [form, right, wrong] of [
    ['IMF-fixdate', 'Sat, 01 Jan 2000 00:00:00 GMT', 'Thu, 01 Jan 2000 00:00:00 GMT'],
    ['RFC 850', 'Saturday, 01-Jan-00 00:00:00 GMT', 'Thursday, 01-Jan-00 00:00:00 GMT'],
    ['asctime', 'Sat Jan  1 00:00:00 2000', 'Thu Jan  1 00:00:00 2000'],
  ]) {
    test(`412 on an ${form} If-Unmodified-Since whose weekday matches its date`, async () => {
      const response = await worker.get(`/${DEB_KEY}`, { headers: { 'if-unmodified-since': right } });
      assert.equal(response.status, 412);
    });

    test(`an ${form} If-Unmodified-Since whose weekday is wrong is ignored`, async () => {
      const response = await worker.get(`/${DEB_KEY}`, { headers: { 'if-unmodified-since': wrong } });
      assert.equal(response.status, 200);
    });
  }

  test('an RFC 850 date just over 50 years ahead means the previous century', async () => {
    const response = await worker.get(`/${DEB_KEY}`, { headers: { 'if-unmodified-since': rfc850AroundFiftyYears(2) } });
    assert.equal(response.status, 412);
  });

  test('an RFC 850 date just under 50 years ahead stays in the future', async () => {
    const response = await worker.get(`/${DEB_KEY}`, { headers: { 'if-unmodified-since': rfc850AroundFiftyYears(-2) } });
    assert.equal(response.status, 200);
  });

  test('412 on a mismatched If-Match', async () => {
    const response = await worker.get(`/${DEB_KEY}`, { headers: { 'if-match': '"other"' } });
    assert.equal(response.status, 412);
  });

  for (const [name, value] of [
    ['a lowercase weak prefix', () => `w/${etag}`],
    ['an uppercase weak prefix, which never matches strongly', () => `W/${etag}`],
    ['text around the tag', () => `garbage${etag}garbage`],
    ['a malformed member beside a match', () => `${etag}, garbage`],
    ['an unquoted tag', () => etag.slice(1, -1)],
    ['a star inside a list', () => `${etag}, *`],
    ['only commas', () => ' , ,'],
  ]) {
    test(`412 on an If-Match with ${name}`, async () => {
      const response = await worker.get(`/${DEB_KEY}`, { headers: { 'if-match': value() } });
      assert.equal(response.status, 412);
    });
  }

  test('200 on an If-Match list holding the ETag', async () => {
    const response = await worker.get(`/${DEB_KEY}`, { headers: { 'if-match': `"other", ${etag}` } });
    assert.equal(response.status, 200);
  });

  test('200 on If-Match *', async () => {
    const response = await worker.get(`/${DEB_KEY}`, { headers: { 'if-match': '*' } });
    assert.equal(response.status, 200);
  });

  test('a lowercase weak If-Range is not a strong match, so the answer is a full 200', async () => {
    const response = await worker.get(`/${DEB_KEY}`, { headers: { range: 'bytes=0-9', 'if-range': `w/${etag}` } });
    assert.equal(response.status, 200);
    assert.deepEqual(response.body, DEB);
  });

  test('200 on a matching If-Match', async () => {
    const response = await worker.get(`/${DEB_KEY}`, { headers: { 'if-match': etag } });
    assert.equal(response.status, 200);
  });

  test('412 on If-Unmodified-Since before Last-Modified', async () => {
    const response = await worker.get(`/${DEB_KEY}`, {
      headers: { 'if-unmodified-since': 'Mon, 01 Jan 2024 00:00:00 GMT' },
    });
    assert.equal(response.status, 412);
  });
});

describe('ranges', () => {
  const cases = [
    { range: 'bytes=10-19', start: 10, end: 19 },
    { range: 'bytes=990-', start: 990, end: 999 },
    { range: 'bytes=-100', start: 900, end: 999 },
    { range: 'bytes=995-5000', start: 995, end: 999 },
    { range: 'bytes=0-0', start: 0, end: 0 },
    { range: 'Bytes=0-0', start: 0, end: 0 },
    { range: 'BYTES=-10', start: 990, end: 999 },
  ];
  for (const { range, start, end } of cases) {
    test(`206 with an exact Content-Range for ${range}`, async () => {
      const response = await worker.get(`/${DEB_KEY}`, { headers: { range } });
      assert.equal(response.status, 206);
      assert.equal(response.headers['content-range'], `bytes ${start}-${end}/1000`);
      assert.equal(response.headers['content-length'], String(end - start + 1));
      assert.deepEqual(response.body, DEB.subarray(start, end + 1));
    });
  }

  for (const range of ['bytes=1000-', 'bytes=5000-6000', 'bytes=-0']) {
    test(`416 with bytes */size for unsatisfiable ${range}`, async () => {
      const response = await worker.get(`/${DEB_KEY}`, { headers: { range } });
      assert.equal(response.status, 416);
      assert.equal(response.headers['content-range'], 'bytes */1000');
    });
  }

  test('a multi-range request answers a full 200', async () => {
    const response = await worker.get(`/${DEB_KEY}`, { headers: { range: 'bytes=0-9,20-29' } });
    assert.equal(response.status, 200);
    assert.deepEqual(response.body, DEB);
  });

  test('206 when If-Range matches the ETag', async () => {
    const response = await worker.get(`/${DEB_KEY}`, { headers: { range: 'bytes=0-9', 'if-range': etag } });
    assert.equal(response.status, 206);
  });

  test('206 when If-Range equals Last-Modified in asctime form', async () => {
    const response = await worker.get(`/${DEB_KEY}`, { headers: { range: 'bytes=0-9', 'if-range': obsoleteDate(lastModified, 'asctime') } });
    assert.equal(response.status, 206);
  });

  test('206 when If-Range equals Last-Modified', async () => {
    const response = await worker.get(`/${DEB_KEY}`, { headers: { range: 'bytes=0-9', 'if-range': lastModified } });
    assert.equal(response.status, 206);
  });

  const stale = [
    ['a stale ETag', () => '"stale"'],
    ['a weak ETag', () => `W/${etag}`],
    ['a stale date', () => new Date(Date.parse(lastModified) - 1000).toUTCString()],
    ['an unparseable value', () => 'yesterday'],
    ['an ISO date', () => '2025-01-01'],
    ['an ISO form of Last-Modified', () => new Date(Date.parse(lastModified)).toISOString()],
  ];
  for (const [name, value] of stale) {
    test(`full 200 when If-Range carries ${name}`, async () => {
      const response = await worker.get(`/${DEB_KEY}`, { headers: { range: 'bytes=0-9', 'if-range': value() } });
      assert.equal(response.status, 200);
      assert.equal(response.headers['content-range'], undefined);
      assert.deepEqual(response.body, DEB);
    });
  }

  test('HEAD ignores Range, which is defined only for GET', async () => {
    const response = await worker.get(`/${DEB_KEY}`, { method: 'HEAD', headers: { range: 'bytes=0-9' } });
    assert.equal(response.status, 200);
    assert.equal(response.headers['content-length'], '1000');
  });
});

describe('methods', () => {
  for (const method of ['POST', 'PUT', 'DELETE']) {
    test(`405 with Allow for ${method}`, async () => {
      for (const target of [`/${DEB_KEY}`, '/apt', '/symbols/missing']) {
        const response = await worker.get(target, { method });
        assert.equal(response.status, 405, target);
        assert.equal(response.headers.allow, 'GET, HEAD');
        assert.equal(response.headers['cache-control'], NO_STORE);
      }
    });
  }
});

describe('plain-text 404 with no-store', () => {
  const cases = [
    ['a missing object', '/apt/pool/missing_1.0_amd64.deb'],
    ['a missing symbol file', '/symbols/trawld/0000/trawld.sym'],
    ['the bare /apt', '/apt'],
    ['the bare /symbols', '/symbols'],
    ['/apt/', '/apt/'],
    ['/symbols/', '/symbols/'],
    ['a directory path with a trailing slash', '/apt/pool/'],
    ['a directory path without a trailing slash', '/apt/dists/stable'],
    ['an empty segment', '/apt//pool/trawl-cli_0.9.5_amd64.deb'],
    ['an encoded slash before an empty segment', '/apt/pool%2F/trawl-cli_0.9.5_amd64.deb'],
    ['an encoded dot-dot between encoded slashes', '/apt/dists%2F..%2Fpool/trawl-cli_0.9.5_amd64.deb'],
    ['an encoded dot-dot joined to an encoded slash', '/apt/%2e%2e%2Fapt/pool/trawl-cli_0.9.5_amd64.deb'],
    ['an encoded dot joined to an encoded slash', '/apt/pool/%2e%2Ftrawl-cli_0.9.5_amd64.deb'],
    ['an invalid percent escape', '/apt/pool/%zz.deb'],
    ['a key of 1025 UTF-8 bytes', encodedPath(TOO_LONG_KEY)],
  ];
  for (const [name, target] of cases) {
    test(`${name}: ${target.length > 80 ? `${target.slice(0, 80)}...` : target}`, async () => {
      const response = await worker.get(target);
      assert.equal(response.status, 404);
      assert.equal(response.headers['content-type'], TEXT);
      assert.equal(response.headers['cache-control'], NO_STORE);
      assert.equal(response.body.toString(), 'Not found\n');
      const head = await worker.get(target, { method: 'HEAD' });
      assert.equal(head.status, 404);
      assert.equal(head.headers['cache-control'], NO_STORE);
      assert.equal(head.body.length, 0);
    });
  }

  test('a key of exactly 1024 UTF-8 bytes is served', async () => {
    assert.equal(Buffer.byteLength(LONGEST_KEY), 1024);
    assert.equal(Buffer.byteLength(TOO_LONG_KEY), 1025);
    const response = await worker.get(encodedPath(LONGEST_KEY));
    assert.equal(response.status, 200);
    assert.equal(response.body.toString(), 'longest\n');
  });

  test('raw and %2e dot segments are normalized by the runtime before the Worker sees the path', async () => {
    for (const target of ['/apt/../apt/pool/trawl-cli_0.9.5_amd64.deb', '/apt/%2e%2e/apt/pool/trawl-cli_0.9.5_amd64.deb', '/apt/./pool/trawl-cli_0.9.5_amd64.deb']) {
      const response = await worker.get(target);
      assert.equal(response.status, 200, target);
      assert.deepEqual(response.body, DEB);
    }
  });

  test('a path that only starts with a prefix name is a docs path', async () => {
    const page = readFileSync(path.join(distDir, '404.html'));
    for (const target of ['/aptitude', '/symbolsx/y']) {
      const response = await worker.get(target);
      assert.equal(response.status, 404, target);
      assert.deepEqual(response.body, page, target);
    }
  });
});
