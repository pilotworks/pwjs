//! Compiles regular expressions, for early errors in the parser and for the runtime.

use std::cell::OnceCell;
use std::fmt;
use std::sync::atomic::{AtomicU8, Ordering};

pub use regress::{Match, Regex};

/// The flags of a regular expression.
/// <https://tc39.es/ecma262/#sec-get-regexp.prototype.flags>
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RegExpFlags {
    pub has_indices: bool,
    pub global: bool,
    pub ignore_case: bool,
    pub multiline: bool,
    pub dot_all: bool,
    pub unicode: bool,
    pub unicode_sets: bool,
    pub sticky: bool,
}

impl RegExpFlags {
    /// Returns `None` for unknown and repeated flags, and for `u` together with `v`.
    pub fn parse(units: impl IntoIterator<Item = u16>) -> Option<Self> {
        let mut flags = Self::default();
        for unit in units {
            let flag = match u8::try_from(unit).ok()? {
                b'd' => &mut flags.has_indices,
                b'g' => &mut flags.global,
                b'i' => &mut flags.ignore_case,
                b'm' => &mut flags.multiline,
                b's' => &mut flags.dot_all,
                b'u' => &mut flags.unicode,
                b'v' => &mut flags.unicode_sets,
                b'y' => &mut flags.sticky,
                _ => return None,
            };
            if std::mem::replace(flag, true) {
                return None;
            }
        }
        (!(flags.unicode && flags.unicode_sets)).then_some(flags)
    }

    /// Whether the pattern matches code points instead of UTF-16 units.
    pub fn has_code_points(self) -> bool {
        self.unicode || self.unicode_sets
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegExpError(String);

impl fmt::Display for RegExpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RegExpError {}

/// Matching ended early, because the byte that it watches was not 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stopped;

/// A compiled regular expression.
pub struct RegExp {
    pub flags: RegExpFlags,
    regex: Regex,
    /// The characters of the pattern, for `anchored`.
    pattern: Box<[u32]>,
    /// Also matches any single character where the pattern does not match, see
    /// [`Self::match_at`]. `None` if the pattern does not allow that.
    anchored: OnceCell<Option<Regex>>,
}

impl RegExp {
    pub fn new(pattern: &[u16], flags: RegExpFlags) -> Result<Self, RegExpError> {
        let pattern: Box<[u32]> = if flags.has_code_points() {
            char::decode_utf16(pattern.iter().copied())
                .map(|c| c.map_or_else(|err| u32::from(err.unpaired_surrogate()), u32::from))
                .collect()
        } else {
            units_of(pattern)
        };
        let regex = compile(&pattern, flags).map_err(|err| RegExpError(err.text))?;
        Ok(Self {
            flags,
            regex,
            pattern,
            anchored: OnceCell::new(),
        })
    }

    /// Finds the first match that starts at `start` or later. Fails if `stop` is not 0 at the
    /// end. As some patterns take practically forever, matching ends soon after that changes.
    pub fn find(
        &self,
        text: &[u16],
        start: usize,
        stop: &AtomicU8,
    ) -> Result<Option<Match>, Stopped> {
        self.run(&self.regex, text, start, stop)
    }

    /// Finds a match that starts exactly at `start`. Fails like [`Self::find`].
    pub fn match_at(
        &self,
        text: &[u16],
        start: usize,
        stop: &AtomicU8,
    ) -> Result<Option<Match>, Stopped> {
        // The library only searches. So that a failure does not search the whole rest of
        // the text, let the search succeed right there, with a group that tells the
        // difference.
        let Some(anchored) = self.anchored.get_or_init(|| self.compile_anchored()) else {
            let found = self.find(text, start, stop)?;
            return Ok(found.filter(|m| m.start() == start));
        };
        let Some(mut found) = self.run(anchored, text, start, stop)? else {
            return Ok(None);
        };
        let is_other = found.captures.pop().flatten().is_some();
        Ok((!is_other && found.start() == start).then_some(found))
    }

    fn compile_anchored(&self) -> Option<Regex> {
        // One more group can change the meaning of a decimal escape.
        let is_digit = |c: &u32| (u32::from(b'1')..=u32::from(b'9')).contains(c);
        let mut pairs = self.pattern.windows(2);
        if pairs.any(|pair| pair[0] == u32::from(b'\\') && is_digit(&pair[1])) {
            return None;
        }
        let ascii = |text: &str| text.bytes().map(u32::from).collect::<Vec<_>>();
        let pattern = [&ascii("(?:")[..], &self.pattern, &ascii(")|([^])")].concat();
        compile(&pattern, self.flags).ok()
    }

    fn run(
        &self,
        regex: &Regex,
        text: &[u16],
        start: usize,
        stop: &AtomicU8,
    ) -> Result<Option<Match>, Stopped> {
        let found = if self.flags.has_code_points() {
            regex.find_from_utf16(text, start, stop).next()
        } else {
            regex.find_from_ucs2(text, start, stop).next()
        };
        // The matcher does not tell whether it gave up, and could then even return a match, for
        // example after a negative lookahead. The byte stays set, so this cannot miss it.
        if stop.load(Ordering::Relaxed) != 0 {
            return Err(Stopped);
        }
        Ok(found)
    }
}

/// Returns the units of a pattern without `u` or `v`. The names of groups consist of code
/// points all the same.
fn units_of(pattern: &[u16]) -> Box<[u32]> {
    let mut out = Vec::with_capacity(pattern.len());
    let mut in_name = false;
    for (index, &unit) in pattern.iter().enumerate() {
        let follows = |text: &str| {
            let before = &pattern[..index];
            before.len() >= text.len()
                && before[before.len() - text.len()..]
                    .iter()
                    .copied()
                    .eq(text.encode_utf16())
        };
        if unit == u16::from(b'>') {
            in_name = false;
        } else if follows("(?<") || follows("\\k<") {
            // Not for a lookbehind.
            in_name = unit != u16::from(b'=') && unit != u16::from(b'!');
        }
        let before = index.checked_sub(1).map(|before| pattern[before]);
        if in_name
            && let Some(before) = before
            && let Some(Ok(c)) = char::decode_utf16([before, unit]).next()
            && c.len_utf16() == 2
        {
            *out.last_mut().expect("just added") = u32::from(c);
        } else {
            out.push(u32::from(unit));
        }
    }
    out.into()
}

fn compile(pattern: &[u32], flags: RegExpFlags) -> Result<Regex, regress::Error> {
    let flags = regress::Flags {
        icase: flags.ignore_case,
        multiline: flags.multiline,
        dot_all: flags.dot_all,
        no_opt: false,
        // The `v` flag has all the rules of `u`, apart from those for classes.
        unicode: flags.has_code_points(),
        unicode_sets: flags.unicode_sets,
    };
    Regex::from_unicode(pattern.iter().copied(), flags)
}

#[cfg(test)]
mod tests {
    use super::*;

    static NEVER: AtomicU8 = AtomicU8::new(0);

    fn units(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    fn regexp(pattern: &str, flags: &str) -> RegExp {
        let flags = RegExpFlags::parse(units(flags)).unwrap();
        RegExp::new(&units(pattern), flags).unwrap()
    }

    #[test]
    fn flags() {
        assert!(RegExpFlags::parse(units("dgimsuy")).is_some());
        for flags in ["gg", "x", "uv", "G", "\u{e9}"] {
            assert_eq!(RegExpFlags::parse(units(flags)), None, "{flags}");
        }
    }

    #[test]
    fn matches_at_a_position() {
        let ranges = |pattern: &str, flags, text: &str, start| {
            let found = regexp(pattern, flags).match_at(&units(text), start, &NEVER);
            let found = found.unwrap()?;
            Some((found.range(), found.captures))
        };
        assert_eq!(ranges("b", "", "ab", 0), None);
        assert_eq!(ranges("b", "", "ab", 1), Some((1..2, vec![])));
        assert_eq!(ranges("a|(b)", "", "ab", 1), Some((1..2, vec![Some(1..2)])));
        assert_eq!(ranges("", "", "ab", 2), Some((2..2, vec![])));
        assert_eq!(ranges("(?<=a)b", "", "ab", 1), Some((1..2, vec![])));
        // A decimal escape, which is an octal one if there are fewer groups.
        assert_eq!(ranges("\\1", "", "a\u{1}", 0), None);
        assert_eq!(ranges("\\1", "", "a\u{1}", 1), Some((1..2, vec![])));
    }

    #[test]
    fn units_and_code_points() {
        let emoji = "\u{1f4a9}";
        let end = |pattern: &str, flags| {
            let found = regexp(pattern, flags).find(&units(emoji), 0, &NEVER);
            found.unwrap().map(|found| found.end())
        };
        assert_eq!(end("^.", ""), Some(1));
        assert_eq!(end("^.", "u"), Some(2));
        assert_eq!(end(emoji, ""), Some(2));
        assert_eq!(end("^[\u{1f4a9}]$", ""), None);
        assert_eq!(end("^[\u{1f4a9}]$", "u"), Some(2));
    }

    #[test]
    fn stops() {
        let text = units(&"1".repeat(1000));
        let stop = AtomicU8::new(1);
        // Without the byte, some of them would take practically forever. In others, giving up
        // looks like a match.
        for pattern in ["(1*)*$^", "(?!(1*)*$^)1", "(?<!^(1*)*2)1", "^", "2"] {
            let regexp = regexp(pattern, "");
            assert_eq!(
                regexp.find(&text, 0, &stop).err(),
                Some(Stopped),
                "{pattern}"
            );
            let result = regexp.match_at(&text, 0, &stop);
            assert_eq!(result.err(), Some(Stopped), "{pattern}");
        }
    }

    #[test]
    fn errors() {
        for pattern in ["(", "a)|(b", "[b-a]", "a**", "(?<a>.)(?<a>.)"] {
            let result = RegExp::new(&units(pattern), RegExpFlags::default());
            assert!(result.is_err(), "{pattern}");
        }
    }
}
