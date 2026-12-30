//! The `prefix_roots` entry that would resolve a missing reference.

use std::collections::{BTreeMap, HashMap};

use super::{Site, shorthand};
use crate::diagnostic::RepoPath;
use crate::workspace::{PathIndex, PathKind, directories_of};

/// Finds the `prefix_roots` entries for the missing references of one run.
///
/// Directories come from the index in memory. The disk is asked once about each distinct
/// path, and only for a reference whose leading directories exist in one other place.
pub(super) struct Mappings<'a> {
    index: &'a PathIndex,
    /// Directory name → directories a remedy may suggest, gathered on first use.
    by_name: Option<HashMap<String, Vec<RepoPath>>>,
    /// What each path asked about names, or `None` when the lookup failed.
    kinds: BTreeMap<RepoPath, Option<PathKind>>,
}

impl<'a> Mappings<'a> {
    pub(super) const fn new(index: &'a PathIndex) -> Self {
        Self {
            index,
            by_name: None,
            kinds: BTreeMap::new(),
        }
    }

    /// The entry that makes the missing `site` resolve, as TOML: its shortest leading part
    /// that is nothing at the lint root, mapped to the only directory that ends in the
    /// leading directories of the reference.
    ///
    /// `None` when there is no such directory or several, when the reference does not
    /// exist there either, when a lookup fails, and when the entry could redirect a
    /// reference that resolves today.
    pub(super) fn entry_for(&mut self, site: &Site<'_>) -> Option<String> {
        let path = site.written.strip_prefix("./").unwrap_or(site.written);
        // Any other spelling that needs normalizing, `..` included, is no plain prefix.
        let plain = path.trim_end_matches('/') == site.path.target.as_str();
        if !plain || shorthand(site.written, site.rule).is_some() {
            return None;
        }
        let leading = site.path.target.parent()?;
        let found = self.only_directory(&leading)?;
        let mut parts = leading.as_str().match_indices('/').map(|(at, _)| at);
        let prefix = loop {
            let end = parts.next().unwrap_or(leading.as_str().len());
            let part = RepoPath::parse(&leading.as_str()[..end]).ok()?;
            if self.kind(&part)? == PathKind::Missing {
                break part;
            }
            if part == leading {
                return None;
            }
        };
        // Beside another document, a second directory of that name may resolve references
        // that a shorthand would take over.
        if site.rule.doc_relative {
            self.only_directory(&prefix)?;
        }
        let there = found.join(site.path.target.file_name()).ok()?;
        let kind = self.kind(&there)?;
        if !site.path.spelling.accepts(kind) {
            return None;
        }
        let below_prefix = &leading.as_str()[prefix.as_str().len()..];
        let root = found.as_str().strip_suffix(below_prefix)?;
        let dot = &site.written[..site.written.len() - path.len()];
        Some(format!("\"{dot}{prefix}\" = \"{root}\""))
    }

    /// The directory that ends in the components of `path`, when there is exactly one.
    fn only_directory(&mut self, path: &RepoPath) -> Option<RepoPath> {
        let by_name = self.by_name.get_or_insert_with(|| {
            let mut by_name: HashMap<String, Vec<RepoPath>> = HashMap::new();
            for dir in directories_of(self.index.remedy_files()) {
                by_name
                    .entry(dir.file_name().to_owned())
                    .or_default()
                    .push(dir);
            }
            by_name
        });
        let named = by_name.get(path.file_name())?.iter();
        let mut found = named.filter(|dir| {
            let above = dir.as_str().strip_suffix(path.as_str());
            above.is_some_and(|above| above.is_empty() || above.ends_with('/'))
        });
        let only = found.next()?;
        found.next().is_none().then(|| only.clone())
    }

    fn kind(&mut self, path: &RepoPath) -> Option<PathKind> {
        if let Some(&known) = self.kinds.get(path) {
            return known;
        }
        let kind = self.index.kind(path).ok();
        self.kinds.insert(path.clone(), kind);
        kind
    }
}
