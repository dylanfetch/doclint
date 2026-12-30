//! The files below the lint root, listed as far as a run needs them.
//!
//! A run first walks only the directories in which `settings.include` can match something.
//! The first question that needs every file walks the whole tree, once.

use std::collections::{BTreeSet, HashMap};
#[cfg(feature = "native")]
use std::fs;
#[cfg(feature = "native")]
use std::sync::Arc;
use std::sync::OnceLock;
#[cfg(all(test, feature = "native"))]
use std::sync::atomic::Ordering;

use super::WorkspaceError;
use super::index::{directories_of, is_markdown};
#[cfg(feature = "native")]
use super::selection::{Reach, WalkRoots, walk};
#[cfg(feature = "native")]
use crate::config::Settings;
use crate::config::UNSUGGESTED_DIRS;
use crate::diagnostic::RepoPath;
#[cfg(feature = "native")]
use crate::git::is_absent;

/// The files and unresolved links one walk found.
///
/// Rules get one only from [`Inventory::full`], so none can take a part of the tree for
/// all of it.
#[derive(Debug, Clone, Default)]
pub struct Listing {
    /// Every file that is not ignored, including assets outside `settings.include`.
    pub(super) files: BTreeSet<RepoPath>,
    /// Symbolic links that are not ignored and whose target could not be examined, so
    /// whether they lead to a file is unknown. Never in `files`.
    pub(super) unresolved: BTreeSet<RepoPath>,
    /// Directories that hold a file of `files` at any depth, gathered on first use.
    dirs: OnceLock<BTreeSet<RepoPath>>,
    /// Lookup tables by name, gathered on first use.
    names: OnceLock<Names>,
}

#[derive(Debug, Clone, Default)]
struct Names {
    /// File name → files and unresolved links with that name, sorted.
    by_name: HashMap<String, Vec<RepoPath>>,
    /// Stem → `.md` files and unresolved links with that stem, sorted. Other extensions
    /// are left out so an extensionless wikilink never lands on an asset or a source file.
    markdown_by_stem: HashMap<String, Vec<RepoPath>>,
}

impl Listing {
    pub(crate) fn new(files: BTreeSet<RepoPath>, unresolved: BTreeSet<RepoPath>) -> Self {
        Self {
            files,
            unresolved,
            ..Self::default()
        }
    }

    /// Every file and every unresolved link, sorted: for a caller that loads what it
    /// selects, so that an unresolved link fails there instead of going unnoticed.
    pub(crate) fn files_and_unresolved(&self) -> impl Iterator<Item = &RepoPath> {
        self.files.union(&self.unresolved)
    }

    /// Files a remedy may suggest, sorted: every file that is not below a directory named
    /// in [`UNSUGGESTED_DIRS`].
    ///
    /// This narrows suggestions only. Such a file still exists as a link target and still
    /// resolves a wikilink.
    pub fn remedy_files(&self) -> impl Iterator<Item = &RepoPath> {
        self.files.iter().filter(|path| is_suggestable(path))
    }

    /// The [`Listing::remedy_files`] named `name`, sorted: where a file missing at a
    /// referenced path may have moved to.
    pub fn remedy_files_named(&self, name: &str) -> impl Iterator<Item = &RepoPath> {
        let named = self.names().by_name.get(name).into_iter().flatten();
        named.filter(|path| is_suggestable(path) && !self.unresolved.contains(path))
    }

    /// Files and unresolved links named `leaf`, and the Markdown ones with that stem.
    pub(super) fn named_or_markdown_stem(&self, leaf: &str) -> impl Iterator<Item = &RepoPath> {
        let names = self.names();
        let tables = [&names.by_name, &names.markdown_by_stem].into_iter();
        tables.filter_map(move |table| table.get(leaf)).flatten()
    }

    /// Directories that hold a file at any depth.
    pub(super) fn directories(&self) -> &BTreeSet<RepoPath> {
        self.dirs.get_or_init(|| directories_of(&self.files))
    }

    fn names(&self) -> &Names {
        self.names.get_or_init(|| {
            let mut names = Names {
                by_name: HashMap::with_capacity(self.files.len()),
                markdown_by_stem: HashMap::new(),
            };
            let push = |table: &mut HashMap<String, Vec<RepoPath>>, key: &str, path: &RepoPath| {
                if let Some(entries) = table.get_mut(key) {
                    entries.push(path.clone());
                } else {
                    table.insert(key.to_owned(), vec![path.clone()]);
                }
            };
            for path in self.files_and_unresolved() {
                push(&mut names.by_name, path.file_name(), path);
                if let Some(stem) = path.file_stem().filter(|_| is_markdown(path)) {
                    push(&mut names.markdown_by_stem, stem, path);
                }
            }
            names
        })
    }
}

/// `false` for a file below a directory that holds Git internals or installed
/// dependencies, at any depth. A file that merely has such a name is suggestable.
fn is_suggestable(path: &RepoPath) -> bool {
    let mut dirs = path.as_str().rsplit('/').skip(1);
    !dirs.any(|dir| UNSUGGESTED_DIRS.contains(&dir))
}

/// Every file below the lint root that the settings do not ignore, listed on demand.
#[derive(Debug, Clone, Default)]
pub struct Inventory {
    near: Listing,
    /// How to list the whole tree; `None` when `near` already does.
    #[cfg(feature = "native")]
    rest: Option<Rest>,
}

/// The whole tree, walked at most once and only when something needs it.
#[derive(Debug, Clone)]
#[cfg(feature = "native")]
struct Rest {
    roots: WalkRoots,
    settings: Settings,
    full: OnceLock<Result<Listing, Arc<WorkspaceError>>>,
}

#[cfg(feature = "native")]
impl Rest {
    /// Whether the first walk entered the directory of `path`, unless it is ignored.
    fn entered(&self, path: &RepoPath) -> bool {
        let include = &self.settings.include_set;
        path.parent_str()
            .is_none_or(|dir| include.may_match_below(dir))
    }

    /// Whether the full list may hold `path`, judged by the path alone: `false` when the
    /// settings ignore it or nothing is there. Git's ignore rules play no part.
    fn may_list(&self, path: &RepoPath) -> bool {
        let on_disk = self.roots.walk_root.join(path.as_path());
        !self.settings.ignore_set.is_match(path)
            && !fs::symlink_metadata(on_disk).is_err_and(|err| is_absent(&err))
    }

    /// Whether `path` is a file the walk of its directory would list, when neither the
    /// settings nor Git ignore it. A path that cannot be examined counts as one.
    fn is_listed_file(&self, path: &RepoPath) -> bool {
        let root = &self.roots.walk_root;
        let mut dirs = std::iter::successors(path.parent(), RepoPath::parent);
        // The walk follows no link to a directory.
        let is_linked = |dir: RepoPath| {
            let found = fs::symlink_metadata(root.join(dir.as_path()));
            found.is_ok_and(|found| !found.is_dir())
        };
        if dirs.any(is_linked) {
            return false;
        }
        let on_disk = root.join(path.as_path());
        match fs::symlink_metadata(&on_disk) {
            Ok(found) if found.is_symlink() => fs::metadata(&on_disk).is_ok_and(|to| to.is_file()),
            Ok(found) => found.is_file(),
            Err(err) => !is_absent(&err),
        }
    }
}

impl Inventory {
    /// An inventory whose `listing` holds the whole tree, so nothing is ever walked.
    pub(crate) fn complete(listing: Listing) -> Self {
        Self {
            near: listing,
            #[cfg(feature = "native")]
            rest: None,
        }
    }

    /// Walks the directories of `roots` in which `settings.include` can match something.
    #[cfg(feature = "native")]
    pub(super) fn walk(roots: &WalkRoots, settings: &Settings) -> Result<Self, WorkspaceError> {
        let (near, skipped) = walk(roots, settings, Reach::Include)?;
        Ok(Self {
            near,
            rest: skipped.then(|| Rest {
                roots: roots.clone(),
                settings: settings.clone(),
                full: OnceLock::new(),
            }),
        })
    }

    /// What the first walk found: everything in each directory it entered, which covers
    /// every file `settings.include` selects.
    pub(super) const fn near(&self) -> &Listing {
        &self.near
    }

    /// The whole tree. Every caller gets the same error when it cannot be listed.
    ///
    /// Rayon workers may wait for each other here, so the walk must not use Rayon itself.
    #[cfg_attr(
        not(feature = "native"),
        expect(
            clippy::unnecessary_wraps,
            reason = "Only a walk on disk can fail during this shared lookup"
        )
    )]
    pub fn full(&self) -> Result<&Listing, WorkspaceError> {
        #[cfg(feature = "native")]
        if let Some(rest) = &self.rest {
            let full = rest.full.get_or_init(|| {
                let walked = walk(&rest.roots, &rest.settings, Reach::All);
                walked.map(|(listing, _)| listing).map_err(Arc::new)
            });
            return full
                .as_ref()
                .map_err(|err| WorkspaceError::Deferred(Arc::clone(err)));
        }
        Ok(&self.near)
    }

    /// `true` for a file that is not ignored.
    pub(crate) fn contains(&self, path: &RepoPath) -> Result<bool, WorkspaceError> {
        Ok(self.near.files.contains(path) || self.listing_of(path)?.files.contains(path))
    }

    /// `true` for a link that is not ignored and whose target could not be examined.
    pub(super) fn is_unresolved(&self, path: &RepoPath) -> Result<bool, WorkspaceError> {
        Ok(self.listing_of(path)?.unresolved.contains(path))
    }

    /// Whether the changed `path`, which Git does not ignore, is a file of the inventory.
    ///
    /// Never walks: outside the directories of the first walk the disk answers for this one
    /// path, and a path that cannot be examined counts as a file.
    #[cfg(feature = "native")]
    pub(super) fn holds_changed(&self, path: &RepoPath) -> bool {
        self.near.files.contains(path)
            || self.rest.as_ref().is_some_and(|rest| {
                !rest.entered(path) && rest.may_list(path) && rest.is_listed_file(path)
            })
    }

    /// A listing that answers for `path`: the first walk when it entered the directory of
    /// `path`, or when no walk could list the path.
    #[cfg_attr(
        not(feature = "native"),
        expect(
            clippy::unnecessary_wraps,
            reason = "Only a walk on disk can fail during this shared lookup"
        )
    )]
    fn listing_of(&self, path: &RepoPath) -> Result<&Listing, WorkspaceError> {
        #[cfg(feature = "native")]
        if let Some(rest) = &self.rest
            && !rest.entered(path)
            && rest.may_list(path)
        {
            return self.full();
        }
        #[cfg(not(feature = "native"))]
        let _ = path;
        Ok(&self.near)
    }

    /// How often the whole tree was walked for something the first walk left out.
    #[cfg(all(test, feature = "native"))]
    pub(super) fn full_walks(&self) -> usize {
        let rest = self.rest.as_ref();
        rest.map_or(0, |rest| rest.roots.full_walks.load(Ordering::Relaxed))
    }
}
