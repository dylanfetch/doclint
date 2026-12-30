//! The `prefix_roots` entry that would resolve a missing reference.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::{Site, shorthand};
use crate::config::Settings;
use crate::diagnostic::RepoPath;
use crate::workspace::{Listing, PathIndex, PathKind, WorkspaceError, directories_of, is_document};

/// Finds the `prefix_roots` entries for the missing references of one run.
///
/// Directories come from the index in memory. The disk is asked once about each distinct
/// path.
pub(super) struct Mappings<'a> {
    settings: &'a Settings,
    index: &'a PathIndex,
    /// Directory name → directories a remedy may suggest, gathered on first use.
    by_name: Option<HashMap<String, Vec<RepoPath>>>,
    /// What each path asked about names, or `None` when the lookup failed.
    kinds: BTreeMap<RepoPath, Option<PathKind>>,
    /// Whether mapping a prefix to a directory leaves every document's own paths alone.
    safe: BTreeMap<(RepoPath, RepoPath), bool>,
}

impl<'a> Mappings<'a> {
    pub(super) const fn new(settings: &'a Settings, index: &'a PathIndex) -> Self {
        Self {
            settings,
            index,
            by_name: None,
            kinds: BTreeMap::new(),
            safe: BTreeMap::new(),
        }
    }

    /// The entry that makes the missing `site` resolve, as TOML: its shortest leading part
    /// that is nothing at the lint root, mapped to the only directory that ends in the
    /// leading directories of the reference.
    ///
    /// `None` when there is no such directory or several, when the reference does not
    /// exist there either, when a lookup fails, and when the entry could redirect a
    /// reference that resolves today. Fails when the whole tree cannot be listed.
    pub(super) fn entry_for(&mut self, site: &Site<'_>) -> Result<Option<String>, WorkspaceError> {
        // Most references rule an entry out without the file list.
        let Some((leading, prefix)) = self.unmapped(site) else {
            return Ok(None);
        };
        Ok(self.entry(site, &leading, prefix, self.index.full()?))
    }

    /// The leading directories of the missing `site`, and their shortest leading part that
    /// is nothing at the lint root; `None` when there is none or no entry could name it.
    fn unmapped(&mut self, site: &Site<'_>) -> Option<(RepoPath, RepoPath)> {
        let path = site.written.strip_prefix("./").unwrap_or(site.written);
        // Any other spelling that needs normalizing, `..` included, is no plain prefix.
        let plain = path.trim_end_matches('/') == site.path.target.as_str();
        if !plain || shorthand(site.written, site.rule).is_some() {
            return None;
        }
        let leading = site.path.target.parent()?;
        let mut parts = leading.as_str().match_indices('/').map(|(at, _)| at);
        loop {
            let end = parts.next().unwrap_or(leading.as_str().len());
            let part = RepoPath::parse(&leading.as_str()[..end]).ok()?;
            if self.kind(&part)? == PathKind::Missing {
                return Some((leading, part));
            }
            if part == leading {
                return None;
            }
        }
    }

    fn entry(
        &mut self,
        site: &Site<'_>,
        leading: &RepoPath,
        prefix: RepoPath,
        files: &Listing,
    ) -> Option<String> {
        let path = site.written.strip_prefix("./").unwrap_or(site.written);
        let found = self.only_directory(leading, files)?;
        let there = found.join(site.path.target.file_name()).ok()?;
        let kind = self.kind(&there)?;
        if !site.path.spelling.accepts(kind) {
            return None;
        }
        let below_prefix = &leading.as_str()[prefix.as_str().len()..];
        let root = RepoPath::parse(found.as_str().strip_suffix(below_prefix)?).ok()?;
        let dot = &site.written[..site.written.len() - path.len()];
        // A JSON string is a TOML basic string too.
        let key = serde_json::to_string(&format!("{dot}{prefix}")).ok()?;
        let value = serde_json::to_string(root.as_str()).ok()?;
        self.is_safe(prefix, root, files)
            .then(|| format!("{key} = {value}"))
    }

    /// `false` when `prefix` also names something beside a document, other than `root`.
    ///
    /// A shorthand is never looked up beside its document, so the entry would take over
    /// link labels and `doc_relative` references that resolve there today. The disk is
    /// asked, since they may also name what the index leaves out.
    fn is_safe(&mut self, prefix: RepoPath, root: RepoPath, files: &Listing) -> bool {
        let key = (prefix, root);
        if let Some(&known) = self.safe.get(&key) {
            return known;
        }
        let (prefix, root) = &key;
        let documents = files.files_and_unresolved();
        let documents = documents.filter(|path| is_document(self.settings, path));
        let dirs: BTreeSet<&str> = documents.filter_map(RepoPath::parent_str).collect();
        let safe = dirs.into_iter().all(|dir| {
            let beside = RepoPath::parse(&format!("{dir}/{prefix}"));
            beside.is_ok_and(|beside| {
                beside == *root
                    || self
                        .index
                        .kind(&beside)
                        .is_ok_and(|kind| kind == PathKind::Missing)
            })
        });
        self.safe.insert(key, safe);
        safe
    }

    /// The directory that ends in the components of `path`, when there is exactly one.
    fn only_directory(&mut self, path: &RepoPath, files: &Listing) -> Option<RepoPath> {
        let by_name = self.by_name.get_or_insert_with(|| {
            let mut by_name: HashMap<String, Vec<RepoPath>> = HashMap::new();
            for dir in directories_of(files.remedy_files()) {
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
