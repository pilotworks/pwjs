//! The description at the start of each test:
//! <https://github.com/tc39/test262/blob/main/INTERPRETING.md>

#[derive(Debug, Default, PartialEq)]
pub struct Metadata {
    pub flags: Vec<String>,
    pub includes: Vec<String>,
    pub features: Vec<String>,
    pub negative: Option<Negative>,
}

/// The error that a test must end with.
#[derive(Debug, Default, PartialEq)]
pub struct Negative {
    pub phase: String,
    pub kind: String,
}

impl Metadata {
    /// Reads the YAML in the source of a test. Only handles the parts of YAML that
    /// test262 uses.
    pub fn parse(source: &str) -> Self {
        let mut metadata = Self::default();
        let yaml = source
            .split_once("/*---")
            .and_then(|(_, rest)| rest.split_once("---*/"));
        let Some((yaml, _)) = yaml else {
            return metadata;
        };
        // The key that indented lines belong to.
        let mut section = "";
        // Some tests use CR as their only line terminator.
        for line in yaml.split(['\n', '\r']) {
            let text = line.trim();
            if !line.starts_with([' ', '\t'])
                && !text.starts_with('-')
                && let Some((key, value)) = text.split_once(':')
            {
                section = key;
                let value = value.trim();
                let list = value.strip_prefix('[').and_then(|v| v.strip_suffix(']'));
                if let Some(items) = metadata.list(key) {
                    let entries = list.unwrap_or("").split(',').map(str::trim);
                    items.extend(entries.filter(|e| !e.is_empty()).map(str::to_owned));
                }
                continue;
            }
            if section == "negative"
                && let Some((key, value)) = text.split_once(':')
            {
                let negative = metadata.negative.get_or_insert_default();
                match key {
                    "phase" => negative.phase = value.trim().to_owned(),
                    "type" => negative.kind = value.trim().to_owned(),
                    _ => {}
                }
            } else if let Some(items) = metadata.list(section) {
                // A list with an entry on each line, or one in brackets that
                // continues.
                let entries = text.trim_start_matches(['-', '[']).trim_end_matches(']');
                let entries = entries.split(',').map(str::trim);
                items.extend(entries.filter(|e| !e.is_empty()).map(str::to_owned));
            }
        }
        metadata
    }

    fn list(&mut self, key: &str) -> Option<&mut Vec<String>> {
        match key {
            "flags" => Some(&mut self.flags),
            "includes" => Some(&mut self.includes),
            "features" => Some(&mut self.features),
            _ => None,
        }
    }

    pub fn has_flag(&self, flag: &str) -> bool {
        self.flags.iter().any(|f| f == flag)
    }

    /// Returns whether to run the test in strict mode, sloppy mode or both.
    pub fn modes(&self) -> &'static [bool] {
        if self.has_flag("onlyStrict") {
            &[true]
        } else if self.has_flag("noStrict") || self.has_flag("raw") || self.has_flag("module") {
            &[false]
        } else {
            &[false, true]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn parses_both_kinds_of_lists() {
        let source = "// Copyright
/*---
description: >
  Something: with a colon
flags: [onlyStrict, async]
includes:
  - compareArray.js
  - propertyHelper.js
features:
- Symbol
- let
negative:
  phase: parse
  type: SyntaxError
info: |
  type: not this one
---*/
$DONOTEVALUATE();";
        let expected = Metadata {
            flags: strings(&["onlyStrict", "async"]),
            includes: strings(&["compareArray.js", "propertyHelper.js"]),
            features: strings(&["Symbol", "let"]),
            negative: Some(Negative {
                phase: "parse".into(),
                kind: "SyntaxError".into(),
            }),
        };
        let metadata = Metadata::parse(source);
        assert_eq!(metadata, expected);
        assert_eq!(metadata.modes(), [true]);
        assert_eq!(Metadata::parse("1").modes(), [false, true]);
    }
}
