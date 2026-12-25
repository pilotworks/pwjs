//! Source text from JS strings.

/// Source text as UTF-8, with the surrogates that UTF-8 cannot represent on the side.
///
/// Scripts can pass any string to `eval`. A surrogate without a partner is U+FFFD in `text`.
/// Neither can be a part of a name or an operator, so only the values of literals and the
/// source of functions need the original.
#[derive(Debug, Clone, Copy, Default)]
pub struct SourceText<'a> {
    pub text: &'a str,
    /// The offsets in `text` of the surrogates, in order.
    pub surrogates: &'a [(u32, u16)],
}

impl<'a> From<&'a str> for SourceText<'a> {
    fn from(text: &'a str) -> Self {
        let surrogates = &[];
        Self { text, surrogates }
    }
}

impl<'a> From<&'a String> for SourceText<'a> {
    fn from(text: &'a String) -> Self {
        text.as_str().into()
    }
}

impl<'a> From<&'a SourceString> for SourceText<'a> {
    fn from(source: &'a SourceString) -> Self {
        Self {
            text: &source.text,
            surrogates: &source.surrogates,
        }
    }
}

impl SourceText<'_> {
    /// Returns the surrogate at `offset`, if there is one.
    pub fn surrogate_at(self, offset: usize) -> Option<u16> {
        let key = |(offset, _): &(u32, u16)| *offset as usize;
        let index = self.surrogates.binary_search_by_key(&offset, key).ok()?;
        Some(self.surrogates[index].1)
    }

    /// Returns the original UTF-16 units of a part of the text.
    pub fn units(self, start: usize, end: usize) -> Vec<u16> {
        let first = self.surrogates.partition_point(|s| (s.0 as usize) < start);
        let mut out = Vec::with_capacity(end - start);
        let mut from = start;
        for &(offset, unit) in &self.surrogates[first..] {
            let offset = offset as usize;
            if offset >= end {
                break;
            }
            out.extend(self.text[from..offset].encode_utf16());
            out.push(unit);
            from = offset + char::REPLACEMENT_CHARACTER.len_utf8();
        }
        out.extend(self.text[from..end].encode_utf16());
        out
    }
}

/// The owned form of [`SourceText`].
#[derive(Debug, Clone, Default)]
pub struct SourceString {
    text: String,
    surrogates: Vec<(u32, u16)>,
}

impl SourceString {
    pub fn from_units(units: &[u16]) -> Self {
        let mut source = Self {
            text: String::with_capacity(units.len()),
            surrogates: Vec::new(),
        };
        for c in char::decode_utf16(units.iter().copied()) {
            let c = c.unwrap_or_else(|err| {
                // The lexer rejects text that is too long for these offsets.
                let offset = source.text.len() as u32;
                source.surrogates.push((offset, err.unpaired_surrogate()));
                char::REPLACEMENT_CHARACTER
            });
            source.text.push(c);
        }
        source
    }
}

impl From<&str> for SourceString {
    fn from(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            surrogates: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_surrogates() {
        let mut units: Vec<u16> = "a\u{fffd}\u{1f4a9}".encode_utf16().collect();
        units.extend([0xD83D, 0x62, 0xDCA9, 0xD83D]);
        let source = SourceString::from_units(&units);
        let source = SourceText::from(&source);
        assert_eq!(source.units(0, source.text.len()), units);
        assert_eq!(source.surrogate_at(1), None);
        assert_eq!(source.surrogate_at(8), Some(0xD83D));
        // `b` and what follows.
        assert_eq!(source.units(11, 15), [0x62, 0xDCA9]);
        assert_eq!(source.units(0, 4), [0x61, 0xFFFD]);
    }
}
