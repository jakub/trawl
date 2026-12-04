const BUCKET_PREFIXES = new Set(['apt', 'symbols']);
const IMMUTABLE = 'public, max-age=31536000, immutable';
const REVALIDATE = 'no-cache';
const MAX_KEY_BYTES = 1024;
const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
const MONTH = `(${MONTHS.join('|')})`;
const TIME = '(\\d{2}):(\\d{2}):(\\d{2})';
const IMF_FIXDATE = new RegExp(`^(?:Mon|Tue|Wed|Thu|Fri|Sat|Sun), (\\d{2}) ${MONTH} (\\d{4}) ${TIME} GMT$`);
const RFC850_DATE = new RegExp(`^(?:Monday|Tuesday|Wednesday|Thursday|Friday|Saturday|Sunday), (\\d{2})-${MONTH}-(\\d{2}) ${TIME} GMT$`);
const ASCTIME_DATE = new RegExp(`^(?:Mon|Tue|Wed|Thu|Fri|Sat|Sun) ${MONTH} ( \\d|\\d{2}) ${TIME} (\\d{4})$`);

export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    if (!BUCKET_PREFIXES.has(url.pathname.split('/')[1])) {
      return env.ASSETS.fetch(request);
    }
    if (request.method !== 'GET' && request.method !== 'HEAD') {
      return plain(405, 'Method not allowed\n', request, { allow: 'GET, HEAD' });
    }
    const key = objectKey(url.pathname);
    if (key === null) {
      return notFound(request);
    }
    return serveObject(request, env.BUCKET, key);
  },
};

function objectKey(pathname) {
  let decoded;
  try {
    decoded = decodeURIComponent(pathname);
  } catch {
    return null;
  }
  const segments = decoded.split('/').slice(1);
  if (segments.length < 2) {
    return null;
  }
  if (segments.some((segment) => segment === '' || segment === '.' || segment === '..')) {
    return null;
  }
  const key = segments.join('/');
  return new TextEncoder().encode(key).length > MAX_KEY_BYTES ? null : key;
}

function contentType(key) {
  const name = key.slice(key.lastIndexOf('/') + 1);
  if (key.includes('/by-hash/')) return 'application/octet-stream';
  if (name.endsWith('.deb')) return 'application/vnd.debian.binary-package';
  if (name.endsWith('.gz')) return 'application/gzip';
  if (name.endsWith('.gpg')) return 'application/pgp-signature';
  if (name.endsWith('.sym') || name === 'InRelease' || name === 'Release' || name === 'Packages') {
    return 'text/plain; charset=utf-8';
  }
  return 'application/octet-stream';
}

function cacheControl(key) {
  if (key.startsWith('apt/pool/') || key.startsWith('symbols/') || key.includes('/by-hash/')) {
    return IMMUTABLE;
  }
  return REVALIDATE;
}

async function serveObject(request, bucket, key) {
  for (let attempt = 0; attempt < 2; attempt += 1) {
    const meta = await bucket.head(key);
    if (meta === null) {
      return notFound(request);
    }
    const validators = {
      etag: meta.httpEtag,
      'last-modified': new Date(lastModified(meta)).toUTCString(),
      'cache-control': cacheControl(key),
      'accept-ranges': 'bytes',
    };
    const precondition = evaluatePreconditions(request.headers, meta);
    if (precondition !== null) {
      if (precondition === 304) {
        return new Response(null, { status: 304, headers: validators });
      }
      return plain(412, 'Precondition failed\n', request);
    }

    const range = request.method === 'GET' ? selectRange(request.headers, meta) : null;
    if (range === 'unsatisfiable') {
      return plain(416, 'Range not satisfiable\n', request, {
        'content-range': `bytes */${meta.size}`,
        'accept-ranges': 'bytes',
      });
    }
    const headers = { ...validators, 'content-type': contentType(key) };
    const status = range === null ? 200 : 206;
    if (range === null) {
      headers['content-length'] = String(meta.size);
    } else {
      headers['content-length'] = String(range.length);
      headers['content-range'] = `bytes ${range.offset}-${range.offset + range.length - 1}/${meta.size}`;
    }
    if (request.method === 'HEAD') {
      return new Response(null, { status, headers });
    }

    const object = await bucket.get(key, {
      onlyIf: { etagMatches: meta.etag },
      ...(range === null ? {} : { range }),
    });
    if (object === null) {
      return notFound(request);
    }
    if ('body' in object) {
      return new Response(object.body, { status, headers });
    }
  }
  return plain(503, 'Object changed during the request\n', request, { 'retry-after': '1' });
}

function lastModified(meta) {
  return Math.floor(meta.uploaded.getTime() / 1000) * 1000;
}

const LIST_MEMBER = /^[ \t]*((?:W\/)?"[\x21\x23-\x7E\x80-\xFF]*")?[ \t]*(?:,|$)/;

function entityTagList(value) {
  if (value.trim() === '*') return '*';
  const tags = [];
  let rest = value;
  while (rest !== '') {
    const match = LIST_MEMBER.exec(rest);
    if (match === null || match[0] === '') return null;
    if (match[1] !== undefined) tags.push(match[1]);
    rest = rest.slice(match[0].length);
  }
  return tags.length === 0 ? null : tags;
}

function httpDate(value) {
  let parts;
  let match;
  if ((match = IMF_FIXDATE.exec(value)) !== null) {
    const [, day, month, year, ...clock] = match;
    parts = { year: Number(year), month, day, clock };
  } else if ((match = RFC850_DATE.exec(value)) !== null) {
    const [, day, month, twoDigitYear, ...clock] = match;
    const now = new Date().getUTCFullYear();
    let year = now - (now % 100) + Number(twoDigitYear);
    if (year > now + 50) year -= 100;
    parts = { year, month, day, clock };
  } else if ((match = ASCTIME_DATE.exec(value)) !== null) {
    const [, month, day, hour, minute, second, year] = match;
    parts = { year: Number(year), month, day, clock: [hour, minute, second] };
  } else {
    return null;
  }
  const month = MONTHS.indexOf(parts.month);
  const day = Number(parts.day);
  const [hour, minute, second] = parts.clock.map(Number);
  if (hour > 23 || minute > 59 || second > 60) return null;
  const time = Date.UTC(parts.year, month, day, hour, minute, second);
  const date = new Date(time);
  if (date.getUTCFullYear() !== parts.year || date.getUTCMonth() !== month || date.getUTCDate() !== day) {
    return null;
  }
  return time;
}

function evaluatePreconditions(headers, meta) {
  const modified = lastModified(meta);
  const ifMatch = headers.get('if-match');
  if (ifMatch !== null) {
    const tags = entityTagList(ifMatch);
    if (tags !== '*' && !(tags?.includes(meta.httpEtag) ?? false)) return 412;
  } else {
    const since = httpDate(headers.get('if-unmodified-since') ?? '');
    if (since !== null && modified > since) return 412;
  }

  const ifNoneMatch = headers.get('if-none-match');
  const noneMatchTags = ifNoneMatch === null ? null : entityTagList(ifNoneMatch);
  if (noneMatchTags !== null) {
    const weak = meta.httpEtag.replace(/^W\//, '');
    const matches = noneMatchTags === '*' || noneMatchTags.some((tag) => tag.replace(/^W\//, '') === weak);
    return matches ? 304 : null;
  }
  const since = httpDate(headers.get('if-modified-since') ?? '');
  if (since !== null && modified <= since) return 304;
  return null;
}

function ifRangeHolds(value, meta) {
  const trimmed = value.trim();
  if (trimmed.startsWith('"') || trimmed.startsWith('W/')) {
    return trimmed === meta.httpEtag;
  }
  const date = httpDate(trimmed);
  return date !== null && date === lastModified(meta);
}

function selectRange(headers, meta) {
  const header = headers.get('range');
  if (header === null) return null;
  const ifRange = headers.get('if-range');
  if (ifRange !== null && !ifRangeHolds(ifRange, meta)) return null;

  const match = /^bytes=(\d*)-(\d*)$/i.exec(header.trim());
  if (match === null) return null;
  const [, first, last] = match;
  const size = meta.size;
  if (first === '') {
    if (last === '') return null;
    const suffix = Number(last);
    if (suffix === 0 || size === 0) return 'unsatisfiable';
    const length = Math.min(suffix, size);
    return { offset: size - length, length };
  }
  const offset = Number(first);
  if (last !== '' && Number(last) < offset) return null;
  if (offset >= size) return 'unsatisfiable';
  const end = last === '' ? size - 1 : Math.min(Number(last), size - 1);
  return { offset, length: end - offset + 1 };
}

function notFound(request) {
  return plain(404, 'Not found\n', request);
}

function plain(status, body, request, extra = {}) {
  return new Response(request.method === 'HEAD' ? null : body, {
    status,
    headers: {
      'content-type': 'text/plain; charset=utf-8',
      'cache-control': 'no-store',
      ...extra,
    },
  });
}
