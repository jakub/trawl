import assert from 'node:assert/strict';
import { test } from 'node:test';
import { httpDate } from './http-date.js';

const NOW = Date.UTC(2026, 11, 4, 12, 0, 0);

test('the three HTTP-date forms parse to the same instant', () => {
  const expected = Date.UTC(1994, 10, 6, 8, 49, 37);
  for (const value of ['Sun, 06 Nov 1994 08:49:37 GMT', 'Sunday, 06-Nov-94 08:49:37 GMT', 'Sun Nov  6 08:49:37 1994']) {
    assert.equal(httpDate(value, NOW), expected, value);
  }
});

test('a weekday that does not match the date is invalid in every form', () => {
  for (const value of [
    'Thu, 04 Dec 2026 14:00:00 GMT',
    'Thursday, 04-Dec-26 14:00:00 GMT',
    'Thu Dec  4 14:00:00 2026',
  ]) {
    assert.equal(httpDate(value, NOW), null, value);
  }
  assert.equal(httpDate('Fri, 04 Dec 2026 14:00:00 GMT', NOW), Date.UTC(2026, 11, 4, 14, 0, 0));
});

test('an RFC 850 year more than 50 years ahead of now, by full timestamp, is the previous century', () => {
  assert.equal(httpDate('Friday, 31-Dec-76 00:00:00 GMT', NOW), Date.UTC(1976, 11, 31));
  assert.equal(httpDate('Saturday, 04-Dec-76 12:00:01 GMT', NOW), Date.UTC(1976, 11, 4, 12, 0, 1));
  assert.equal(httpDate('Friday, 04-Dec-76 12:00:00 GMT', NOW), Date.UTC(2076, 11, 4, 12, 0, 0));
  assert.equal(httpDate('Saturday, 04-Dec-76 12:00:00 GMT', NOW - 1000), Date.UTC(1976, 11, 4, 12, 0, 0));
  assert.equal(httpDate('Wednesday, 02-Dec-76 00:00:00 GMT', NOW), Date.UTC(2076, 11, 2));
  assert.equal(httpDate('Friday, 01-Jan-27 00:00:00 GMT', NOW), Date.UTC(2027, 0, 1));
  assert.equal(httpDate('Friday, 31-Dec-99 00:00:00 GMT', NOW), Date.UTC(1999, 11, 31));
});

test('the RFC 850 century follows the injected now', () => {
  const later = Date.UTC(2027, 0, 1);
  assert.equal(httpDate('Thursday, 31-Dec-76 00:00:00 GMT', later), Date.UTC(2076, 11, 31));
});
