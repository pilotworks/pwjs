// Some of the types and conversions of Temporal. test262 has the details. Node 24 only has a
// part of this, behind a flag, so the results from `gregory` on were worked out by hand.
const d = Temporal.PlainDate.from('2024-01-31');
print(d.add({ months: 1 }), d.subtract('P1Y2M'), d.dayOfWeek, d.weekOfYear, d.inLeapYear);
print(d.until('2025-03-01', { largestUnit: 'months' }), d.with({ day: 5 }).equals('2024-01-05'));
print(JSON.stringify({ d, t: Temporal.PlainTime.from('09:05'), m: d.toPlainMonthDay() }));

const t = Temporal.ZonedDateTime.from('2026-03-29T01:30[Europe/Vienna]');
print(t.add({ hours: 1 }), t.hoursInDay, t.offset);
print(t.withTimeZone('America/St_Johns'), t.epochNanoseconds);
print(t.startOfDay().toInstant());

const gregory = d.withCalendar('gregory');
print(gregory, gregory.era, gregory.eraYear, d.withCalendar('hebrew').monthCode);

const duration = Temporal.Duration.from({ hours: 49, minutes: 30 });
print(duration.round({ largestUnit: 'days' }), duration.total('minutes'), duration.negated());
print(Temporal.Duration.compare('P1M', 'P30D', { relativeTo: '2024-02-01' }));
print(new Temporal.Instant(1_000_000_000_123_456_789n).round('millisecond'));
print(new Date(5).toTemporalInstant());

for (const f of [
    () => Temporal.PlainDate(2024, 1, 1),
    () => Temporal.PlainDate.from({ year: 2024, day: 1 }),
    () => Temporal.PlainDate.from({ year: 2024, month: 13, day: 1 }, { overflow: 'reject' }),
    () => Temporal.PlainTime.from('1200') + 1,
    () => Temporal.PlainDate.from('2024-01-01[Not/A/0]'),
    () => Temporal.Duration.from('P1M2M'),
    () => new Temporal.ZonedDateTime(0n, 'Nowhere'),
]) {
    try { print(f()) } catch (e) { print(e.name) }
}
