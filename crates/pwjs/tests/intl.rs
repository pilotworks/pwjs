//! `Intl`. test262 covers the options, so this is about what formats look like. The expected
//! texts are those of Node 24, unless there is a comment.

#![cfg(feature = "intl")]

use pwjs::Runtime;

#[track_caller]
fn assert_text(source: &str, expected: &str) {
    let result = Runtime::new().eval(source);
    let text = result.map(|value| value.to_string());
    assert_eq!(text.as_deref(), Ok(expected), "{source}");
}

#[test]
fn numbers() {
    assert_text("(-1234567.891).toLocaleString('de')", "-1.234.567,891");
    assert_text(
        "1234567.toLocaleString('en-IN')"
            .replace("1234567.", "(1234567).")
            .as_str(),
        "12,34,567",
    );
    let currency = |locale: &str, options: &str| {
        format!(
            "new Intl.NumberFormat('{locale}', {{ style: 'currency', {options} }}).format(-1234.5)"
        )
    };
    assert_text(
        &currency("en", "currency: 'USD', currencySign: 'accounting'"),
        "($1,234.50)",
    );
    assert_text(&currency("de", "currency: 'EUR'"), "-1.234,50\u{a0}€");
    assert_text(&currency("nl", "currency: 'EUR'"), "€\u{a0}-1.234,50");
    assert_text(&currency("en", "currency: 'JPY'"), "-¥1,235");
    let unit = "(l, u, n) => new Intl.NumberFormat(l, { style: 'unit', unit: u, unitDisplay: 'long' }).format(n)";
    assert_text(
        &format!("({unit})('de', 'kilometer-per-hour', 1)"),
        "1 Kilometer pro Stunde",
    );
    assert_text(&format!("({unit})('ru', 'day', 3)"), "3 дня");
    // The word means two hours, so there is no number.
    assert_text(&format!("({unit})('ar', 'hour', 2)"), "ساعتان");
    assert_text(
        "new Intl.NumberFormat('en', { notation: 'compact' }).format(1234567)",
        "1.2M",
    );
}

#[test]
fn dates() {
    let date = |locale: &str, options: &str| {
        format!(
            "new Intl.DateTimeFormat('{locale}', {{ timeZone: 'UTC', {options} }})
                .format(Date.UTC(2024, 2, 5, 15, 4, 9))"
        )
    };
    assert_text(&date("en", ""), "3/5/2024");
    assert_text(&date("de", ""), "5.3.2024");
    assert_text(&date("fr", ""), "05/03/2024");
    assert_text(&date("vi", ""), "5/3/2024");
    assert_text(
        &date("en", "dateStyle: 'full', timeStyle: 'short'"),
        "Tuesday, March 5, 2024 at 3:04 PM",
    );
    assert_text(
        &date("es", "year: 'numeric', month: 'short', day: 'numeric'"),
        "5 mar 2024",
    );
    assert_text(
        &date("de", "hour: 'numeric', timeZoneName: 'shortOffset'"),
        "15 Uhr GMT",
    );
    assert_text(
        &date("ja", "calendar: 'japanese', year: 'numeric', era: 'long'"),
        "令和6年",
    );
    assert_text(
        &date("en", "hour: 'numeric', dayPeriod: 'short'"),
        "3 in the afternoon",
    );
    assert_text(
        "new Intl.DateTimeFormat('en', { timeZone: 'America/New_York', timeStyle: 'long' })
            .format(Date.UTC(2024, 2, 10, 7))",
        "3:00:00 AM EDT",
    );
    let range = |locale: &str| {
        format!(
            "new Intl.DateTimeFormat('{locale}', {{ timeZone: 'UTC', dateStyle: 'long' }})
                .formatRange(Date.UTC(2024, 2, 5), Date.UTC(2024, 2, 9))"
        )
    };
    assert_text(&range("en"), "March 5\u{2009}–\u{2009}9, 2024");
    assert_text(&range("de"), "5.–9. März 2024");
}

#[test]
fn texts() {
    assert_text(
        "new Intl.ListFormat('en').format(['a', 'b', 'c'])",
        "a, b, and c",
    );
    assert_text(
        "new Intl.RelativeTimeFormat('de').format(-3, 'day')",
        "vor 3 Tagen",
    );
    assert_text(
        "new Intl.DisplayNames('vi', { type: 'region' }).of('JP')",
        "Nhật Bản",
    );
    assert_text(
        "new Intl.DurationFormat('en', { style: 'digital' }).format({ hours: 2, seconds: 5 })",
        "2:00:05",
    );
    assert_text(
        "[...new Intl.Segmenter('en').segment('e\\u0301👨‍👩‍👧!')].length",
        "3",
    );
    assert_text(
        "['z', 'ä', 'a', 'Z'].sort(new Intl.Collator('sv').compare).join('')",
        "azZä",
    );
    assert_text(
        "['z', 'ä', 'a', 'Z'].sort((a, b) => a.localeCompare(b, 'de')).join('')",
        "aäzZ",
    );
    assert_text("'TITLE I'.toLocaleLowerCase('tr')", "tıtle ı");
}

/// The strings of the result once were in a vector, where the GC did not see them.
#[test]
fn options_survive_collections() {
    let mut runtime = Runtime::new();
    runtime.set_gc_stress(Some(1));
    let source = "
        const all = [new Intl.NumberFormat('de', { style: 'unit', unit: 'mile', notation: 'compact' }),
            new Intl.DateTimeFormat('fr', { dateStyle: 'long' }), new Intl.PluralRules('ar'),
            new Intl.DurationFormat('en', { style: 'long' }), new Intl.DisplayNames('en', { type: 'language' })];
        all.map(format => Object.values(format.resolvedOptions()).join()).join(' ')
            + JSON.stringify(new Intl.RelativeTimeFormat('en').formatToParts(5, 'day'))";
    let first = runtime.eval(source).unwrap().to_string();
    assert!(first.starts_with("de,latn,unit,mile,short,1,0,0,1,2,min2,compact,short,auto,1,halfExpand,morePrecision,auto fr,gregory,latn,"), "{first}");
    assert!(first.ends_with(r#"[{"type":"literal","value":"in "},{"type":"integer","value":"5","unit":"day"},{"type":"literal","value":" days"}]"#), "{first}");
}
