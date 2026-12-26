//! Loads modules from files.

use std::path::{Component, Path, PathBuf};

use pwjs_runtime::ModuleLoader;

/// Finds modules by their path, relative to the file that imports them. The names of modules
/// are paths.
#[derive(Debug, Default)]
pub struct FileLoader(());

impl FileLoader {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the name of the module in a file, which has to be the name for running it.
    /// Otherwise it would run again if another module imports it.
    pub fn name(path: &Path) -> String {
        normalize(&std::path::absolute(path).unwrap_or_else(|_| path.to_owned()))
    }
}

/// Removes `.` and `..` from an absolute path.
fn normalize(path: &Path) -> String {
    let mut result = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                result.pop();
            }
            _ => result.push(part),
        }
    }
    result.to_string_lossy().into_owned()
}

impl ModuleLoader for FileLoader {
    fn resolve(&mut self, specifier: &str, referrer: &str) -> Result<String, String> {
        let path = Path::new(specifier);
        if !path.is_absolute() && !specifier.starts_with("./") && !specifier.starts_with("../") {
            return Err("only paths that start with `/`, `./` or `../` are supported".to_owned());
        }
        let directory = Path::new(referrer).parent().unwrap_or(Path::new(""));
        Ok(Self::name(&directory.join(path)))
    }

    fn load(&mut self, name: &str) -> Result<String, String> {
        std::fs::read_to_string(name).map_err(|err| err.to_string())
    }

    fn load_bytes(&mut self, name: &str) -> Result<Vec<u8>, String> {
        std::fs::read(name).map_err(|err| err.to_string())
    }

    fn url(&self, name: &str) -> String {
        let mut url = "file://".to_owned();
        for byte in name.bytes() {
            match byte {
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' => url.push(char::from(byte)),
                b'/' | b'-' | b'_' | b'.' | b'~' | b':' | b'@' => url.push(char::from(byte)),
                _ => url.push_str(&format!("%{byte:02X}")),
            }
        }
        url
    }
}
