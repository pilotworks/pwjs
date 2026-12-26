import d from 'dayjs'; import u from 'dayjs/plugin/utc'; d.extend(u); show(d.utc('2024-02-29').add(1,'month').format('YYYY-MM-DD dddd'),d.utc('2024-02-29').diff('2023-01-01','day'));
