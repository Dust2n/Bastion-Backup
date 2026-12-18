// Translate only schedules we can round-trip without changing their meaning.
const days = ['Sonntag', 'Montag', 'Dienstag', 'Mittwoch', 'Donnerstag', 'Freitag', 'Samstag'];
export const frequencies = {
  daily: 'Täglich', weekdays: 'Montag bis Freitag', weekly: 'Wöchentlich', monthly: 'Monatlich am 1.',
  four: 'Alle 4 Stunden', hourly: 'Stündlich', manual: 'Nur manuell', custom: 'Eigener Cron-Ausdruck',
};
export const weekdays = days;

export function readSchedule(cron = '') {
  const special = new Map([['', 'manual'], ['0 */4 * * *', 'four'], ['0 * * * *', 'hourly']]);
  const match = /^(\d{1,2}) (\d{1,2}) ([*1]) \* (\*|1-5|[0-6])$/.exec(cron);
  if (!match || +match[1] > 59 || +match[2] > 23 || (match[3] === '1' && match[4] !== '*')) {
    return { type: special.get(cron) || 'custom', time: '22:00', day: '0' };
  }
  const [, minutes, hours, date, week] = match;
  const type = date === '1' ? 'monthly' : week === '1-5' ? 'weekdays' : week === '*' ? 'daily' : 'weekly';
  return { type, time: hours.padStart(2, '0') + ':' + minutes.padStart(2, '0'), day: type === 'weekly' ? week : '0' };
}
export function writeSchedule(type, time, day, custom) {
  if (type === 'custom') return custom.trim();
  if (type === 'manual') return '';
  if (type === 'four') return '0 */4 * * *';
  if (type === 'hourly') return '0 * * * *';
  const [hours, minutes] = time.split(':').map(Number);
  const week = type === 'weekly' ? day : type === 'weekdays' ? '1-5' : '*';
  return `${minutes} ${hours} ${type === 'monthly' ? '1' : '*'} * ${week}`;
}
export function describeSchedule(cron) {
  const { type, time, day } = readSchedule(cron);
  if (type === 'custom') return null;
  if (type === 'weekly') return days[day] + ' · ' + time;
  return frequencies[type] + (['daily', 'weekdays', 'monthly'].includes(type) ? ' · ' + time : '');
}
