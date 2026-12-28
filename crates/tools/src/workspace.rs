//! The folder an agent may look at.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use ignore::WalkBuilder;
use ignore::overrides::OverrideBuilder;

use crate::secrets;

/// Larger files are data, not something to read.
const MAX_FILE: u64 = 10 * 1024 * 1024;

pub struct Workspace {
    root: PathBuf,
    /// Whether to leave out what `.gitignore` leaves out.
    skip_ignored: bool,
    /// Names that another folder has too, and that count only there.
    hidden: Vec<String>,
}

impl Workspace {
    pub fn project(root: &Path) -> io::Result<Self> {
        Ok(Self {
            // Resolved, so that links cannot lead out of it unnoticed.
            root: root.canonicalize()?,
            skip_ignored: true,
            hidden: Vec::new(),
        })
    }

    /// Notes count even if the user keeps them out of git. A folder may not
    /// exist. A note hides the ones with the same name in the folders after.
    pub fn notes(roots: &[PathBuf]) -> Vec<Self> {
        let mut hidden = Vec::new();
        let mut folders = Vec::new();
        for root in roots {
            let folder = Self {
                root: root.canonicalize().unwrap_or_else(|_| root.clone()),
                skip_ignored: false,
                hidden: hidden.clone(),
            };
            hidden.extend(folder.names());
            folders.push(folder);
        }
        folders
    }

    fn names(&self) -> Vec<String> {
        let Ok(walk) = self.walk(&self.root, None) else {
            return Vec::new();
        };
        let files = walk.build().filter_map(Result::ok);
        files
            .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
            .map(|entry| self.show(entry.path()))
            .collect()
    }

    /// Finds a path given by the agent, which must exist inside the folder.
    pub fn find(&self, path: Option<&str>) -> Result<PathBuf, String> {
        let path = path.unwrap_or(".");
        let full = self
            .root
            .join(path)
            .canonicalize()
            .map_err(|_| format!("there is no \"{path}\" in the project"))?;
        if !full.starts_with(&self.root) {
            return Err(format!("\"{path}\" is outside the project"));
        }
        Ok(full)
    }

    /// The path as agents see it: from the root, with `/` on every system.
    pub fn show(&self, path: &Path) -> String {
        path.strip_prefix(&self.root)
            .unwrap_or(path)
            .components()
            .filter_map(|part| match part {
                Component::Normal(name) => Some(name.to_string_lossy()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("/")
    }

    /// Prepares to go through the files under `path` that match `glob`.
    pub fn walk(&self, path: &Path, glob: Option<&str>) -> Result<WalkBuilder, String> {
        let mut only = OverrideBuilder::new(&self.root);
        if let Some(glob) = glob {
            only.add(glob)
                .map_err(|error| format!("wrong glob: {error}"))?;
        }
        // An exclusion wins over the glob because it comes last.
        only.add("!.git").map_err(|error| error.to_string())?;
        for name in &self.hidden {
            only.add(&format!("!/{name}"))
                .map_err(|error| error.to_string())?;
        }
        let mut walk = WalkBuilder::new(path);
        walk.standard_filters(self.skip_ignored)
            .hidden(false)
            // `.gitignore` counts in projects without git too.
            .require_git(false)
            .overrides(only.build().map_err(|error| error.to_string())?);
        Ok(walk)
    }

    /// The text of a file, without its secrets and with the same lines.
    pub fn text(&self, path: &Path) -> Result<String, String> {
        let name = self.show(path);
        if secrets::is_private(path) {
            return Err(format!("\"{name}\" holds passwords, so it cannot be read"));
        }
        let explain = |error: io::Error| format!("cannot read \"{name}\": {error}");
        let metadata = fs::metadata(path).map_err(explain)?;
        if metadata.is_dir() {
            return Err(format!("\"{name}\" is a folder"));
        }
        if metadata.len() > MAX_FILE {
            return Err(format!("\"{name}\" is too large to read"));
        }
        let mut bytes = Vec::new();
        File::open(path)
            .and_then(|mut file| file.read_to_end(&mut bytes))
            .map_err(explain)?;
        if bytes.contains(&0) {
            return Err(format!("\"{name}\" is not a text file"));
        }
        Ok(secrets::remove(path, &String::from_utf8_lossy(&bytes)))
    }
}

/// Cuts a long line at a character boundary.
pub fn crop(line: &str, max: usize) -> String {
    match line.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.to_owned(),
    }
}
