//! Parse-once, resolve-once link occurrences.
//!
//! [`resolve_links`] turns every link, image, wikilink, and embed of one parsed document
//! into a [`LinkOccurrence`] with a typed [`LinkOutcome`]. Destinations are split and
//! percent-decoded exactly once here; link rules, preloaders, registries, facts, and
//! semantic context builders read the stored occurrences instead of resolving again.

use std::borrow::Cow;
use std::ops::Range;
use std::path::PathBuf;

use html_escape::decode_html_entities;

use super::WorkspaceError;
use super::index::{PathIndex, PathKind, WikiMatch};
use crate::config::{CompiledPolicy, MountTarget, Settings};
use crate::diagnostic::{Position, RepoPath, RepoPathError};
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
    /// Nothing exists at this normalized, decoded path.
    Missing(RepoPath),
}

/// Why a destination cannot name a file at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidTarget {
    /// The decoded path contains a NUL byte (`%00`).
    NullByte,
    /// The percent-decoded bytes are not UTF-8.
    InvalidUtf8,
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
    External {
        /// Matching `settings.file_url_roots` prefix.
        mount: String,
        /// Mapped filesystem path.
        path: PathBuf,
    },
    /// No mount prefix covers the URL path.
    Unmounted,
    /// The URL names a host other than this machine.
    RemoteHost(String),
}

/// A `file:` URL split into its decoded path and where that path leads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileUrl {
    /// Decoded URL path with `.`/`..` resolved: forward slashes and one leading `/`.
    pub path: String,
    /// `true` when the URL path was written with a literal space instead of `%20`.
    /// Independent of `location`: a URL can resolve and still be spelled invalidly.
    pub literal_space: bool,
    /// Where the path leads.
    pub location: FileLocation,
}

/// What a link resolved to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkOutcome {
    /// Relative, root-relative, or same-document link to a place inside the lint root.
    Repo {
        /// What the path names.
        target: RepoTarget,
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
    /// The destination cannot name a file.
    Invalid(InvalidTarget),
    /// `file:` URL.
    FileUrl {
        /// Decoded URL and where it leads.
        url: FileUrl,
        /// Percent-decoded `#fragment`, when present and non-empty.
        fragment: Option<String>,
    },
    /// URL that is never resolved: a `settings.external_schemes` scheme, any autolink,
    /// or a scheme-relative `//host/path` reference.
    External {
        /// Lowercase scheme; empty for a scheme-relative reference.
        scheme: String,
    },
}

impl LinkOutcome {
    /// Existing file inside the lint root that the link leads to, if any: a resolved
    /// repository or mounted `file:` link, or a wikilink's best candidate.
    pub fn target_file(&self) -> Option<&RepoPath> {
        match self {
            Self::Repo { target, .. }
            | Self::FileUrl {
                url:
                    FileUrl {
                        location: FileLocation::Repo { target, .. },
                        ..
                    },
                ..
            } => match target {
                RepoTarget::File(path) => Some(path),
                RepoTarget::Root | RepoTarget::Directory(_) | RepoTarget::Missing(_) => None,
            },
            Self::Wiki { candidates, .. } => candidates.first(),
            _ => None,
        }
    }

    /// `true` when the link names a heading, anchor, or block inside its target.
    pub const fn has_fragment(&self) -> bool {
        match self {
            Self::Repo { fragment, .. } | Self::FileUrl { fragment, .. } => fragment.is_some(),
            Self::Wiki { fragment, .. } | Self::WikiUnresolved { fragment } => fragment.is_some(),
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
        occurrences.push(resolver.wikilink(&entry.link, origin));
    }
    for link in &doc.wikilinks {
        occurrences.push(resolver.wikilink(link, LinkOrigin::BodyWikilink));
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
    fn wikilink(&self, link: &Wikilink, origin: LinkOrigin) -> LinkOccurrence {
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
                Ok(decoded) => match self.index.resolve_wikilink(self.source, &decoded) {
                    WikiMatch::Candidates(candidates) => LinkOutcome::Wiki {
                        candidates,
                        fragment,
                    },
                    WikiMatch::Unresolved => LinkOutcome::WikiUnresolved { fragment },
                    WikiMatch::EscapesRoot => LinkOutcome::EscapesRoot { decoded },
                },
                Err(invalid) => LinkOutcome::Invalid(invalid),
            }
        };
        LinkOccurrence {
            origin,
            kind: if link.embed {
                OccurrenceKind::Embed
            } else {
                OccurrenceKind::Wikilink
            },
            raw: link.target.clone(),
            span: link.span.clone(),
            outcome,
        }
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
        let scheme = scheme.map(|(scheme, _)| scheme);
        let external = match link.syntax {
            LinkSyntax::Email => Some("mailto".to_owned()),
            LinkSyntax::Autolink => Some(scheme.unwrap_or_default()),
            LinkSyntax::Standard if destination.starts_with("//") => Some(String::new()),
            LinkSyntax::Standard => {
                scheme.filter(|scheme| self.settings.external_schemes.contains(scheme))
            }
        };
        if let Some(scheme) = external {
            return Ok(LinkOutcome::External { scheme });
        }

        let (path, fragment) = split_destination(destination);
        let decoded = match percent_decode(path) {
            Ok(decoded) => decoded,
            Err(invalid) => return Ok(LinkOutcome::Invalid(invalid)),
        };
        let resolved = if decoded.is_empty() {
            Ok(self.source.clone())
        } else if decoded.starts_with('/') {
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
        Ok(match self.repo_target(resolved, &decoded)? {
            Ok(target) => LinkOutcome::Repo { target, fragment },
            Err(outcome) => outcome,
        })
    }

    /// Looks up a resolved path, or names the outcome that explains why there is none.
    fn repo_target(
        &self,
        resolved: Result<RepoPath, RepoPathError>,
        decoded: &str,
    ) -> Result<Result<RepoTarget, LinkOutcome>, WorkspaceError> {
        let decoded = decoded.to_owned();
        Ok(match resolved {
            Ok(path) => Ok(match self.index.kind(&path)? {
                PathKind::File => RepoTarget::File(path),
                PathKind::Directory => RepoTarget::Directory(path),
                PathKind::Missing => RepoTarget::Missing(path),
            }),
            Err(RepoPathError::Empty) => Ok(RepoTarget::Root),
            Err(RepoPathError::EscapesRoot(_)) => Err(LinkOutcome::EscapesRoot { decoded }),
            Err(RepoPathError::Absolute(_)) => Err(LinkOutcome::AbsoluteLocal { decoded }),
            Err(RepoPathError::NullByte) => Err(LinkOutcome::Invalid(InvalidTarget::NullByte)),
            Err(RepoPathError::InvalidUtf8) => {
                Err(LinkOutcome::Invalid(InvalidTarget::InvalidUtf8))
            }
        })
    }

    /// Classifies the part of a `file:` URL after its scheme.
    fn file_url(&self, rest: &str) -> Result<LinkOutcome, WorkspaceError> {
        let (location, fragment) = split_destination(rest);
        let literal_space = location.contains(' ');
        // `file:///path` and `file://localhost/path` are local, as is `file:/path`.
        let (host, path) = match location.strip_prefix("//") {
            Some(rest) => rest.split_at(rest.find('/').unwrap_or(rest.len())),
            None => ("", location),
        };
        let decoded = match percent_decode(path) {
            Ok(decoded) => decoded,
            Err(invalid) => return Ok(LinkOutcome::Invalid(invalid)),
        };
        let is_drive = matches!(host.as_bytes(), [letter, b':'] if letter.is_ascii_alphabetic());
        let local = host.is_empty() || host.eq_ignore_ascii_case("localhost");
        let path = if is_drive {
            normalize_url_path(&format!("{host}/{decoded}"))
        } else {
            normalize_url_path(&decoded)
        };
        let file_url = |location| {
            Ok(LinkOutcome::FileUrl {
                url: FileUrl {
                    path: path.clone(),
                    literal_space,
                    location,
                },
                fragment: fragment.clone(),
            })
        };
        if !local && !is_drive {
            return file_url(FileLocation::RemoteHost(host.to_ascii_lowercase()));
        }

        // Mounts are ordered longest prefix first, and match only at a `/` boundary.
        let mounted = self.settings.file_url_roots.iter().find_map(|mount| {
            let below = path.strip_prefix(mount.prefix.as_str())?;
            let suffix = below.strip_prefix('/').or(below.is_empty().then_some(""))?;
            Some((mount, suffix))
        });
        let Some((mount, suffix)) = mounted else {
            return file_url(FileLocation::Unmounted);
        };
        let prefix = mount.prefix.clone();
        // `path` holds no `..`, so the suffix cannot leave the mount.
        let resolved = match &mount.target {
            MountTarget::External(dir) => {
                let parts = suffix.split('/').filter(|part| !part.is_empty());
                let path = parts.fold(dir.clone(), |dir, part| dir.join(part));
                return file_url(FileLocation::External {
                    mount: prefix,
                    path,
                });
            }
            MountTarget::LintRoot => RepoPath::parse(suffix),
            MountTarget::Repo(dir) if suffix.is_empty() => Ok(dir.clone()),
            MountTarget::Repo(dir) => dir.join(suffix),
        };
        match self.repo_target(resolved, &path)? {
            Ok(target) => file_url(FileLocation::Repo {
                mount: prefix,
                target,
            }),
            Err(outcome) => Ok(outcome),
        }
    }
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

/// Lowercase URL scheme of `destination` and the text after its `:`.
///
/// A single letter is a Windows drive (`C:\notes`), not a scheme.
fn scheme_of(destination: &str) -> Option<(String, &str)> {
    let (scheme, rest) = destination.split_once(':')?;
    let mut chars = scheme.chars();
    let valid = scheme.len() > 1
        && chars
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'));
    valid.then(|| (scheme.to_ascii_lowercase(), rest))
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

/// Percent-decodes `raw` once; a `%` that starts no escape is kept as written.
fn percent_decode(raw: &str) -> Result<String, InvalidTarget> {
    let hex = |byte: Option<&u8>| byte.and_then(|&byte| char::from(byte).to_digit(16));
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut cursor = 0;
    while let Some(&byte) = bytes.get(cursor) {
        let escape = (byte == b'%')
            .then(|| Some(hex(bytes.get(cursor + 1))? * 16 + hex(bytes.get(cursor + 2))?))
            .flatten()
            .and_then(|value| u8::try_from(value).ok());
        decoded.push(escape.unwrap_or(byte));
        cursor += if escape.is_some() { 3 } else { 1 };
    }
    let decoded = String::from_utf8(decoded).map_err(|_| InvalidTarget::InvalidUtf8)?;
    if decoded.contains('\0') {
        return Err(InvalidTarget::NullByte);
    }
    Ok(decoded)
}

/// Resolves `.`, `..`, repeated and backward slashes of a decoded URL path lexically.
fn normalize_url_path(decoded: &str) -> String {
    let unified = decoded.replace('\\', "/");
    let mut segments: Vec<&str> = Vec::new();
    for segment in unified.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            normal => segments.push(normal),
        }
    }
    format!("/{}", segments.join("/"))
}
