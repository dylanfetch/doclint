//! Parse-once, resolve-once link occurrences.
//!
//! [`resolve_links`] turns every link, image, wikilink, and embed of one parsed document
//! into a [`LinkOccurrence`] with a typed [`LinkOutcome`]. Destinations are split and
//! percent-decoded exactly once here; link rules, preloaders, registries, facts, and
//! semantic context builders read the stored occurrences instead of resolving again.

use std::borrow::Cow;
use std::ops::Range;
#[cfg(feature = "native")]
use std::path::{MAIN_SEPARATOR_STR, Path, PathBuf, is_separator};

use html_escape::decode_html_entities;

use super::WorkspaceError;
use super::index::{PathIndex, PathKind, WikiMatch};
#[cfg(not(feature = "native"))]
use crate::config::ConfigError;
use crate::config::{CompiledPolicy, FileUrlMount, LinkFallbacks, MountTarget, Settings};
use crate::diagnostic::{Position, RepoPath, RepoPathError, split_name};
pub use crate::link_url::InvalidTarget;
use crate::link_url::{Authority, FileAddress, below, percent_decode, scheme_of};
use crate::markdown::{
    Link, LinkKind, LinkSyntax, ParsedDoc, SourceSpan, SpanProvenance, Wikilink, WikilinkFragment,
};

/// Where in a document a link was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkOrigin {
    /// Markdown link, image, or autolink in the body.
    BodyLink,
    /// Wikilink or embed in the body.
    BodyWikilink,
    /// Wikilink inside a frontmatter value.
    FrontmatterWikilink {
        /// Top-level frontmatter key holding the link.
        key: String,
        /// Whether the span is the literal link text or its enclosing YAML value.
        provenance: SpanProvenance,
    },
}

/// Syntax family of an occurrence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OccurrenceKind {
    /// `[text](destination)`, a reference link, or an autolink.
    Link,
    /// `![alt](destination)`.
    Image,
    /// `[[target]]`.
    Wikilink,
    /// `![[target]]`.
    Embed,
}

/// Place inside the lint root that a link names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoTarget {
    /// The lint root itself, which no [`RepoPath`] can express.
    Root,
    /// Existing file.
    File(RepoPath),
    /// Existing directory.
    Directory(RepoPath),
    /// Absent build output explicitly declared by the repository.
    Generated(RepoPath),
    /// Nothing exists at this normalized, decoded path.
    Missing(RepoPath),
}

/// Where a `file:` URL leads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileLocation {
    /// Below a mount that maps into the lint root, resolved like any repository link.
    Repo {
        /// Matching `settings.file_url_roots` prefix.
        mount: String,
        /// What the mapped path names.
        target: RepoTarget,
    },
    /// Below a mount that maps outside the lint root; whether `path` exists is left to
    /// the rule that reports it.
    #[cfg(feature = "native")]
    External {
        /// Matching `settings.file_url_roots` prefix.
        mount: String,
        /// Mapped filesystem path.
        path: PathBuf,
    },
    /// A local path that no mount prefix covers.
    Unmounted,
    /// A path on the named other host that no mount prefix covers.
    RemoteHost(String),
    /// Below no mount, and exempt from checking by a
    /// `settings.ignore_unmounted_file_urls` prefix.
    Ignored {
        /// Matching exemption prefix.
        prefix: String,
    },
}

/// A `file:` URL split into its decoded path and where that path leads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileUrl {
    /// Decoded URL path without its host, `.`/`..` resolved: forward slashes, one leading
    /// `/`, and an uppercase drive letter when a local path starts with one.
    pub path: String,
    /// `true` when the URL path was written with a literal space instead of `%20`.
    /// Independent of `location`: a URL can resolve and still be spelled invalidly.
    pub literal_space: bool,
    /// Whether the decoded URL path ended in a separator before normalization.
    pub trailing_slash: bool,
    /// Where the path leads.
    pub location: FileLocation,
}

/// Where the path of a repository link starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkBase {
    /// The document that holds the link.
    Document,
    /// The lint root or `settings.root_link_base`: the decoded path starts with `/`.
    Root,
}

/// What a link resolved to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkOutcome {
    /// Relative, root-relative, or same-document link to a place inside the lint root.
    Repo {
        /// What the path names.
        target: RepoTarget,
        /// Where the path starts.
        base: LinkBase,
        /// Whether the decoded path ended in a separator before normalization.
        trailing_slash: bool,
        /// Percent-decoded `#fragment`, when present and non-empty.
        fragment: Option<String>,
    },
    /// Wikilink or embed that matches at least one file.
    Wiki {
        /// Matching files, best first; never empty.
        candidates: Vec<RepoPath>,
        /// `#Heading` or `#^block-id` part.
        fragment: Option<WikilinkFragment>,
    },
    /// Wikilink or embed that matches no file.
    WikiUnresolved {
        /// Normalized repository path of the target when it parsed as one.
        target: Option<RepoPath>,
        /// `#Heading` or `#^block-id` part.
        fragment: Option<WikilinkFragment>,
    },
    /// The path climbs above the lint root, or above `settings.root_link_base`.
    EscapesRoot {
        /// Path after percent decoding.
        decoded: String,
    },
    /// Absolute local path that is not a `file:` URL: a drive, UNC, or backslash-rooted path.
    AbsoluteLocal {
        /// Path after percent decoding.
        decoded: String,
    },
    /// Stray opening or closing delimiters immediately precede a URL.
    MalformedUrl,
    /// The destination cannot name a file.
    Invalid(InvalidTarget),
    /// `file:` URL.
    FileUrl {
        /// Decoded URL and where it leads.
        url: FileUrl,
        /// Percent-decoded `#fragment`, when present and non-empty.
        fragment: Option<String>,
    },
    /// URL that is never resolved: a `settings.external_schemes` scheme or any autolink.
    External {
        /// Lowercase scheme.
        scheme: String,
    },
    /// Link or image that starts with `//`, which is never resolved: nothing in the text
    /// tells a URL without a scheme from a network share.
    SchemeRelative,
    /// `scheme://…` link or image whose scheme is neither `file` nor one of
    /// `settings.external_schemes`. It is never read as a relative path.
    UnknownScheme {
        /// Lowercase scheme.
        scheme: String,
    },
}

impl LinkOutcome {
    /// Existing file inside the lint root that the link leads to, if any: a resolved
    /// repository or mounted `file:` link, or a wikilink's best candidate.
    pub fn target_file(&self) -> Option<&RepoPath> {
        if let Self::Wiki { candidates, .. } = self {
            return candidates.first();
        }
        match self.repo_target()? {
            (RepoTarget::File(path), _) => Some(path),
            _ => None,
        }
    }

    /// Repository target and directory intent shared by ordinary links and in-repo mounts.
    pub(crate) const fn repo_target(&self) -> Option<(&RepoTarget, bool)> {
        match self {
            Self::Repo {
                target,
                trailing_slash,
                ..
            }
            | Self::FileUrl {
                url:
                    FileUrl {
                        location: FileLocation::Repo { target, .. },
                        trailing_slash,
                        ..
                    },
                ..
            } => Some((target, *trailing_slash)),
            _ => None,
        }
    }

    /// `true` when the link names a heading, anchor, or block inside its target.
    pub const fn has_fragment(&self) -> bool {
        match self {
            Self::Repo { fragment, .. } | Self::FileUrl { fragment, .. } => fragment.is_some(),
            Self::Wiki { fragment, .. } | Self::WikiUnresolved { fragment, .. } => {
                fragment.is_some()
            }
            _ => false,
        }
    }
}

/// One use of a link in a document, resolved once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkOccurrence {
    /// Where the link was written.
    pub origin: LinkOrigin,
    /// Syntax family.
    pub kind: OccurrenceKind,
    /// Destination or wikilink target as written, before percent or entity decoding.
    pub raw: String,
    /// Source extent of the link at its use site. A frontmatter link whose provenance is
    /// [`SpanProvenance::EnclosingValue`] covers the whole YAML value.
    pub span: SourceSpan,
    /// What the link resolved to.
    pub outcome: LinkOutcome,
}

impl LinkOccurrence {
    /// Diagnostic position of the link.
    pub const fn position(&self) -> Position {
        self.span.position()
    }

    /// Byte range of the link, for filtering by enclosing section.
    pub const fn bytes(&self) -> &Range<usize> {
        &self.span.bytes
    }
}

/// Resolves every link of `doc`, the document at `source`, in source order.
///
/// Each parsed link yields exactly one occurrence, so repeated uses of one destination
/// stay separate. The only failure is a target whose existence cannot be determined.
pub fn resolve_links(
    source: &RepoPath,
    doc: &ParsedDoc,
    index: &PathIndex,
    policy: &CompiledPolicy,
) -> Result<Vec<LinkOccurrence>, WorkspaceError> {
    let resolver = Resolver {
        source,
        index,
        settings: &policy.settings,
    };
    let mut occurrences = Vec::new();
    for entry in doc.frontmatter.wikilinks() {
        let origin = LinkOrigin::FrontmatterWikilink {
            key: entry.key.clone(),
            provenance: entry.provenance,
        };
        occurrences.push(resolver.wikilink(&entry.link, origin)?);
    }
    for link in &doc.wikilinks {
        occurrences.push(resolver.wikilink(link, LinkOrigin::BodyWikilink)?);
    }
    for link in &doc.links {
        occurrences.push(LinkOccurrence {
            origin: LinkOrigin::BodyLink,
            kind: match link.kind {
                LinkKind::Link => OccurrenceKind::Link,
                LinkKind::Image => OccurrenceKind::Image,
            },
            raw: link.destination.clone(),
            span: link.span.clone(),
            outcome: resolver.link(link)?,
        });
    }
    occurrences.sort_by_key(|occurrence| (occurrence.span.bytes.start, occurrence.span.bytes.end));
    Ok(occurrences)
}

struct Resolver<'a> {
    source: &'a RepoPath,
    index: &'a PathIndex,
    settings: &'a Settings,
}

impl Resolver<'_> {
    fn wikilink(
        &self,
        link: &Wikilink,
        origin: LinkOrigin,
    ) -> Result<LinkOccurrence, WorkspaceError> {
        let is_body = origin == LinkOrigin::BodyWikilink;
        let fragment = link
            .fragment
            .as_ref()
            .map(|fragment| decode_wikilink_fragment(fragment, is_body));
        let outcome = if link.target.is_empty() {
            LinkOutcome::Wiki {
                candidates: vec![self.source.clone()],
                fragment,
            }
        } else {
            match decode_wikilink_text(&link.target, is_body).0 {
                Ok(decoded) => match self.index.resolve_wikilink(self.source, &decoded)? {
                    WikiMatch::Candidates(candidates) => LinkOutcome::Wiki {
                        candidates,
                        fragment,
                    },
                    WikiMatch::Unresolved(target) => {
                        LinkOutcome::WikiUnresolved { target, fragment }
                    }
                    WikiMatch::EscapesRoot => LinkOutcome::EscapesRoot { decoded },
                },
                Err(invalid) => LinkOutcome::Invalid(invalid),
            }
        };
        Ok(LinkOccurrence {
            origin,
            kind: if link.embed {
                OccurrenceKind::Embed
            } else {
                OccurrenceKind::Wikilink
            },
            raw: link.target.clone(),
            span: link.span.clone(),
            outcome,
        })
    }

    fn link(&self, link: &Link) -> Result<LinkOutcome, WorkspaceError> {
        let destination = link.destination.as_str();
        let scheme = scheme_of(destination);
        // `file:` comes first so that `<file:///…>` is resolved, not skipped as an autolink.
        if let Some(("file", rest)) = scheme
            .as_ref()
            .map(|(scheme, rest)| (scheme.as_str(), *rest))
        {
            return self.file_url(rest);
        }
        let has_authority = scheme
            .as_ref()
            .is_some_and(|(_, rest)| rest.starts_with("//"));
        let scheme = scheme.map(|(scheme, _)| scheme);
        let is_external = |scheme: &String| self.settings.external_schemes.contains(scheme);
        let external = match link.syntax {
            LinkSyntax::Email => Some("mailto".to_owned()),
            LinkSyntax::Autolink => Some(scheme.unwrap_or_default()),
            LinkSyntax::Standard if destination.starts_with("//") => {
                return Ok(LinkOutcome::SchemeRelative);
            }
            LinkSyntax::Standard => match scheme {
                Some(scheme) if is_external(&scheme) => Some(scheme),
                // `app://open` is a URL of a scheme nobody declared, not the relative
                // path `app:/open`. An opaque `scheme:value` stays a path.
                Some(scheme) if has_authority => return Ok(LinkOutcome::UnknownScheme { scheme }),
                _ => None,
            },
        };
        if let Some(scheme) = external {
            return Ok(LinkOutcome::External { scheme });
        }

        let stripped =
            destination.trim_start_matches(['(', ')', '[', ']', '{', '}', '<', '>', '"', '\'']);
        if stripped.len() < destination.len()
            && scheme_of(stripped).is_some_and(|(_, rest)| rest.starts_with("//"))
        {
            return Ok(LinkOutcome::MalformedUrl);
        }

        let (path, fragment) = split_destination(destination);
        let decoded = match percent_decode(path) {
            Ok(decoded) => decoded,
            Err(invalid) => return Ok(LinkOutcome::Invalid(invalid)),
        };
        let base = if decoded.starts_with('/') {
            LinkBase::Root
        } else {
            LinkBase::Document
        };
        let resolved = if decoded.is_empty() {
            Ok(self.source.clone())
        } else if base == LinkBase::Root {
            // The suffix is normalized on its own, so it cannot climb out of the base.
            let suffix = RepoPath::parse(decoded.trim_start_matches('/'));
            match (&self.settings.root_link_base, suffix) {
                (Some(base), Ok(suffix)) => base.join(suffix.as_str()),
                (Some(base), Err(RepoPathError::Empty)) => Ok(base.clone()),
                (_, suffix) => suffix,
            }
        } else {
            self.source.resolve_relative(&decoded)
        };
        let fallbacks = (link.kind == LinkKind::Link).then_some(&self.settings.link_fallbacks);
        Ok(match self.repo_target(resolved, &decoded, fallbacks)? {
            Ok(target) => LinkOutcome::Repo {
                target,
                base,
                fragment,
                trailing_slash: decoded.ends_with(['/', '\\']),
            },
            Err(outcome) => outcome,
        })
    }

    /// Looks up a resolved path, or names the outcome that explains why there is none.
    fn repo_target(
        &self,
        resolved: Result<RepoPath, RepoPathError>,
        decoded: &str,
        fallbacks: Option<&LinkFallbacks>,
    ) -> Result<Result<RepoTarget, LinkOutcome>, WorkspaceError> {
        Ok(match resolved {
            Ok(path) => Ok(match self.index.kind(&path)? {
                PathKind::File => RepoTarget::File(path),
                PathKind::Directory => self.directory(Some(path), fallbacks)?,
                PathKind::Missing => {
                    let source = match fallbacks {
                        Some(policy) if !decoded.ends_with(['/', '\\']) => {
                            self.source_file(&path, policy)?
                        }
                        _ => None,
                    };
                    if let Some(source) = source {
                        RepoTarget::File(source)
                    } else if self.settings.generated_targets.is_match(&path) {
                        RepoTarget::Generated(path)
                    } else {
                        RepoTarget::Missing(path)
                    }
                }
            }),
            Err(RepoPathError::Empty) => Ok(self.directory(None, fallbacks)?),
            Err(RepoPathError::EscapesRoot(_)) => Err(LinkOutcome::EscapesRoot {
                decoded: decoded.to_owned(),
            }),
            Err(RepoPathError::Absolute(_)) => Err(LinkOutcome::AbsoluteLocal {
                decoded: decoded.to_owned(),
            }),
            Err(RepoPathError::NullByte) => Err(LinkOutcome::Invalid(InvalidTarget::NullByte)),
            Err(RepoPathError::InvalidUtf8) => {
                Err(LinkOutcome::Invalid(InvalidTarget::InvalidUtf8))
            }
        })
    }

    fn directory(
        &self,
        dir: Option<RepoPath>,
        fallbacks: Option<&LinkFallbacks>,
    ) -> Result<RepoTarget, WorkspaceError> {
        if let Some(policy) = fallbacks {
            let candidates = policy.index_files().iter().map(|name| match &dir {
                Some(dir) => dir.join(name),
                None => RepoPath::parse(name),
            });
            if let Some(file) = self.index.first_indexed(candidates)? {
                return Ok(RepoTarget::File(file));
            }
        }
        Ok(dir.map_or(RepoTarget::Root, RepoTarget::Directory))
    }

    fn source_file(
        &self,
        path: &RepoPath,
        policy: &LinkFallbacks,
    ) -> Result<Option<RepoPath>, WorkspaceError> {
        let name = path.file_name();
        let (stem, suffix) = split_name(name);
        let (base, exts) = match suffix.and_then(|ext| policy.alias_sources(ext)) {
            Some(sources) => (stem, sources),
            None => (name, policy.fallback_extensions()),
        };
        let candidates = exts
            .iter()
            .map(|ext| path.resolve_relative(&format!("{base}{ext}")));
        self.index.first_indexed(candidates)
    }

    /// Classifies the part of a `file:` URL after its scheme.
    ///
    /// A mount is tried first, so a mapped URL is always checked. Only a URL below no
    /// mount can be exempt, and an exemption never becomes a filesystem path.
    fn file_url(&self, rest: &str) -> Result<LinkOutcome, WorkspaceError> {
        let (location, fragment) = split_destination(rest);
        let literal_space = location.contains(' ');
        let (address, trailing_slash) = match FileAddress::from_link(location) {
            Ok(address) => address,
            Err(invalid) => return Ok(LinkOutcome::Invalid(invalid)),
        };
        let key = address.key();
        // Mounts are ordered longest prefix first.
        let mut mounts = self.settings.file_url_roots.iter();
        let mounted = mounts.find_map(|mount| Some((mount, below(&key, &mount.prefix)?)));
        let location = if let Some((mount, suffix)) = mounted {
            match self.mounted(mount, suffix, &address.path)? {
                Ok(location) => location,
                Err(outcome) => return Ok(outcome),
            }
        } else {
            self.unmounted(&key, address.authority)
        };
        Ok(LinkOutcome::FileUrl {
            url: FileUrl {
                path: address.path,
                literal_space,
                trailing_slash,
                location,
            },
            fragment,
        })
    }

    /// Classifies a `file:` URL that no mount covers: exempt, or left for `LNK003`.
    fn unmounted(&self, key: &str, authority: Authority) -> FileLocation {
        let mut exemptions = self.settings.ignore_unmounted_file_urls.iter();
        match exemptions.find(|prefix| below(key, prefix).is_some()) {
            Some(prefix) => FileLocation::Ignored {
                prefix: prefix.clone(),
            },
            None => match authority {
                Authority::Local => FileLocation::Unmounted,
                Authority::Host(host) => FileLocation::RemoteHost(host),
            },
        }
    }

    /// Where `suffix` below `mount` leads. `suffix` is relative and holds no `.` or `..`,
    /// so it cannot leave the mount; `url_path` is the whole decoded URL path.
    fn mounted(
        &self,
        mount: &FileUrlMount,
        suffix: &str,
        url_path: &str,
    ) -> Result<Result<FileLocation, LinkOutcome>, WorkspaceError> {
        let prefix = mount.prefix.clone();
        let resolved = match &mount.target {
            #[cfg(feature = "native")]
            MountTarget::External(dir) => {
                return Ok(Ok(FileLocation::External {
                    mount: prefix,
                    path: join_below(dir, suffix),
                }));
            }
            #[cfg(not(feature = "native"))]
            MountTarget::External(_) => {
                return Err(WorkspaceError::Config(
                    ConfigError::external_mount_unavailable(&prefix),
                ));
            }
            MountTarget::LintRoot => RepoPath::parse(suffix),
            MountTarget::Repo(dir) if suffix.is_empty() => Ok(dir.clone()),
            MountTarget::Repo(dir) => dir.join(suffix),
        };
        Ok(self
            .repo_target(resolved, url_path, None)?
            .map(|target| FileLocation::Repo {
                mount: prefix,
                target,
            }))
    }
}

/// Appends the segments of `suffix` to `dir` as text. `Path::join` would let a segment
/// such as `C:` replace the directory on Windows; appended text always stays below it.
#[cfg(feature = "native")]
fn join_below(dir: &Path, suffix: &str) -> PathBuf {
    let mut joined = dir.as_os_str().to_owned();
    let mut needs_separator =
        !joined.is_empty() && !joined.to_string_lossy().ends_with(is_separator);
    for segment in suffix.split('/').filter(|segment| !segment.is_empty()) {
        if needs_separator {
            joined.push(MAIN_SEPARATOR_STR);
        }
        joined.push(segment);
        needs_separator = true;
    }
    PathBuf::from(joined)
}

/// Decodes one wikilink piece once: HTML entities first for body links, then percent escapes.
fn decode_wikilink_text(raw: &str, is_body: bool) -> (Result<String, InvalidTarget>, Cow<'_, str>) {
    // Body text may spell characters with HTML references (`&amp;`); YAML does not.
    let unescaped = if is_body {
        decode_html_entities(raw)
    } else {
        Cow::Borrowed(raw)
    };
    (percent_decode(&unescaped), unescaped)
}

/// Decodes a wikilink `#heading` or `#^block-id` fragment once.
fn decode_wikilink_fragment(fragment: &WikilinkFragment, is_body: bool) -> WikilinkFragment {
    let decode = |raw: &str| {
        let (decoded, unescaped) = decode_wikilink_text(raw, is_body);
        decoded.unwrap_or_else(|_| unescaped.into_owned())
    };
    match fragment {
        WikilinkFragment::Heading(text) => WikilinkFragment::Heading(decode(text)),
        WikilinkFragment::Block(id) => WikilinkFragment::Block(decode(id)),
    }
}

/// Splits a destination into its path and its decoded, non-empty `#fragment`.
///
/// The fragment is cut first and a `?query` is dropped from the path, both before any
/// percent decoding, so an encoded `%23` or `%3F` stays part of the file name.
fn split_destination(destination: &str) -> (&str, Option<String>) {
    let (location, fragment) = match destination.split_once('#') {
        Some((location, fragment)) => (location, Some(fragment)),
        None => (destination, None),
    };
    let path = location.split_once('?').map_or(location, |(path, _)| path);
    let fragment = fragment
        .filter(|fragment| !fragment.is_empty())
        .map(|fragment| percent_decode(fragment).unwrap_or_else(|_| fragment.to_owned()));
    (path, fragment)
}
