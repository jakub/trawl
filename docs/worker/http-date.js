const DAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
const MONTH = `(${MONTHS.join('|')})`;
const TIME = '(\\d{2}):(\\d{2}):(\\d{2})';
const IMF_FIXDATE = new RegExp(`^(${DAYS.join('|')}), (\\d{2}) ${MONTH} (\\d{4}) ${TIME} GMT$`);
const RFC850_DATE = new RegExp(`^(Monday|Tuesday|Wednesday|Thursday|Friday|Saturday|Sunday), (\\d{2})-${MONTH}-(\\d{2}) ${TIME} GMT$`);
const ASCTIME_DATE = new RegExp(`^(${DAYS.join('|')}) ${MONTH} ( \\d|\\d{2}) ${TIME} (\\d{4})$`);

function instant(year, month, day, [hour, minute, second]) {
  return Date.UTC(year, month, day, hour, minute, second);
}

function fiftyYearsAfter(now) {
  const limit = new Date(now);
  limit.setUTCFullYear(limit.getUTCFullYear() + 50);
  return limit.getTime();
}

export function httpDate(value, now = Date.now()) {
  let weekday;
  let month;
  let day;
  let clock;
  let year;
  let match;
  if ((match = IMF_FIXDATE.exec(value)) !== null) {
    [, weekday, day, month, year, ...clock] = match;
    year = Number(year);
  } else if ((match = ASCTIME_DATE.exec(value)) !== null) {
    [, weekday, month, day, ...clock] = match;
    year = Number(clock.pop());
  } else if ((match = RFC850_DATE.exec(value)) !== null) {
    let twoDigitYear;
    [, weekday, day, month, twoDigitYear, ...clock] = match;
    const nowYear = new Date(now).getUTCFullYear();
    year = nowYear - (nowYear % 100) + Number(twoDigitYear);
    const candidate = instant(year, MONTHS.indexOf(month), Number(day), clock.map(Number));
    if (candidate > fiftyYearsAfter(now)) year -= 100;
  } else {
    return null;
  }

  const monthIndex = MONTHS.indexOf(month);
  const dayOfMonth = Number(day);
  const [hour, minute, second] = clock.map(Number);
  if (hour > 23 || minute > 59 || second > 60) return null;
  const time = instant(year, monthIndex, dayOfMonth, [hour, minute, second]);
  const date = new Date(time);
  if (date.getUTCFullYear() !== year || date.getUTCMonth() !== monthIndex || date.getUTCDate() !== dayOfMonth) {
    return null;
  }
  if (DAYS[date.getUTCDay()] !== weekday.slice(0, 3)) return null;
  return time;
}
