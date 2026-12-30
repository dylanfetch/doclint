//! One interpretation of `file:` URLs, shared by config and link resolution.
//!
//! `settings.file_url_roots` keys, `settings.ignore_unmounted_file_urls` entries, and the
//! `file:` links of a document all become a [`FileAddress`]: the machine the URL names
//! plus a normalized absolute path. [`FileAddress::key`] spells an address as one
//! canonical string and [`below`] is the only prefix matcher, so a prefix written in
//! config can never be read differently from the link it is meant to cover.

use std::fmt::{self, Write as _};

/// Why a destination cannot name a file at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidTarget {
    /// The decoded path contains a NUL byte (`%00`).
    NullByte,
    /// The percent-decoded bytes are not UTF-8.
    InvalidUtf8,
}

/// Lowercase URL scheme of `destination` and the text after its `:`.
///
/// A single letter is a Windows drive (`C:\notes`), not a scheme.
pub(crate) fn scheme_of(destination: &str) -> Option<(String, &str)> {
    let (scheme, rest) = destination.split_once(':')?;
    let mut chars = scheme.chars();
    let valid = scheme.len() > 1
        && chars
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'));
    valid.then(|| (scheme.to_ascii_lowercase(), rest))
}

/// Percent-decodes `raw` once; a `%` that starts no escape is kept as written.
pub(crate) fn percent_decode(raw: &str) -> Result<String, InvalidTarget> {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut cursor = 0;
    while let Some(&byte) = bytes.get(cursor) {
        let escape = (byte == b'%').then(|| escape_at(bytes, cursor)).flatten();
        decoded.push(escape.unwrap_or(byte));
        cursor += if escape.is_some() { 3 } else { 1 };
    }
    let decoded = String::from_utf8(decoded).map_err(|_| InvalidTarget::InvalidUtf8)?;
    if decoded.contains('\0') {
        return Err(InvalidTarget::NullByte);
    }
    Ok(decoded)
}

/// Spells the decoded `path` as a Markdown link destination: [`percent_decode`] gives `path`
/// back, and nothing in it ends the path, the destination, or a code span around it.
pub(crate) fn encode_path(path: &str) -> String {
    escape(path, |c| {
        breaks_destination(c) || matches!(c, '%' | '#' | '?' | '&')
    })
}

/// Spells a `?query#fragment` that Markdown has already unescaped as the end of a link
/// destination. Its own percent-escapes and delimiters stay as written.
pub(crate) fn encode_suffix(suffix: &str) -> String {
    escape(suffix, breaks_destination)
}

/// Characters that end or change a Markdown destination, a code span, or a table cell.
const fn breaks_destination(c: char) -> bool {
    c.is_ascii_control()
        || matches!(
            c,
            ' ' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | '"' | '\'' | '\\' | '`' | '|'
        )
}

/// Percent-escapes each character that `special` selects, which must be ASCII.
fn escape(raw: &str, special: impl Fn(char) -> bool) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        if special(c) {
            let _ = write!(out, "%{:02X}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out
}

/// Byte spelled by the two hex digits after the `%` at `percent`, if both are there.
fn escape_at(bytes: &[u8], percent: usize) -> Option<u8> {
    let hex = |offset| {
        let byte = bytes.get(percent + offset)?;
        char::from(*byte).to_digit(16)
    };
    u8::try_from(hex(1)? * 16 + hex(2)?).ok()
}

/// Machine a `file:` URL names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Authority {
    /// This machine: no host, `localhost`, or a drive letter in the host position.
    Local,
    /// Another host, lowercased in ASCII.
    Host(String),
}

/// A `file:` URL, or a prefix of one, without its query and fragment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileAddress {
    /// Machine the URL names.
    pub authority: Authority,
    /// Decoded absolute path: forward slashes, one leading `/`, no empty, `.`, or `..`
    /// segment, and no trailing `/`. A leading local drive letter is uppercase (`/C:/x`);
    /// the case of everything else is kept. The root is `/`.
    pub path: String,
}

impl FileAddress {
    /// Reads the part of a `file:` link after its scheme, query and fragment removed.
    ///
    /// The authority is split off before the path is decoded, so an encoded `/` can never
    /// move the boundary between them. `.` and `..` are resolved before any prefix is
    /// matched, and a climb stops at the root.
    /// Returns the address and whether its decoded path ended in a separator.
    pub(crate) fn from_link(location: &str) -> Result<(Self, bool), InvalidTarget> {
        let (authority, path) = split_authority(location);
        let decoded = percent_decode(path)?;
        let mut segments: Vec<&str> = Vec::new();
        for segment in decoded.split(['/', '\\']) {
            match segment {
                "" | "." => {}
                ".." => {
                    segments.pop();
                }
                normal => segments.push(normal),
            }
        }
        Ok((
            Self::assemble(authority, &segments),
            decoded.ends_with(['/', '\\']),
        ))
    }

    /// Reads one `settings.file_url_roots` key or `settings.ignore_unmounted_file_urls`
    /// entry: a `file:` URL prefix, or a rooted or drive-absolute filesystem path.
    ///
    /// A URL is percent-decoded once and must escape correctly; a filesystem path is taken
    /// literally. Whether the root or a bare host is acceptable is the caller's decision.
    pub(crate) fn from_config(raw: &str) -> Result<Self, PrefixError> {
        let key = raw.trim();
        if key.is_empty() {
            return Err(PrefixError::Blank);
        }
        reject_controls(key)?;
        match scheme_of(key) {
            Some((scheme, rest)) if scheme == "file" => Self::from_config_url(rest),
            Some((scheme, _)) => Err(PrefixError::ForeignScheme(scheme)),
            None => Self::from_config_path(key),
        }
    }

    fn from_config_url(rest: &str) -> Result<Self, PrefixError> {
        if rest.contains(['?', '#']) {
            return Err(PrefixError::QueryOrFragment);
        }
        if !rest.starts_with('/') {
            return Err(PrefixError::Relative);
        }
        let (authority, path) = split_authority(rest);
        if !is_local(authority) && !is_drive(authority) && !is_host_name(authority) {
            return Err(PrefixError::Authority(authority.to_owned()));
        }
        // `file:////server/share` could mean a local `/server/share` or a UNC share.
        if is_local(authority) && starts_with_two_separators(path) {
            return Err(PrefixError::AmbiguousUnc);
        }
        let escapes_correctly = path
            .bytes()
            .enumerate()
            .all(|(at, byte)| byte != b'%' || escape_at(path.as_bytes(), at).is_some());
        if !escapes_correctly {
            return Err(PrefixError::Escape);
        }
        let decoded = percent_decode(path).map_err(PrefixError::Undecodable)?;
        reject_controls(&decoded)?;
        Ok(Self::assemble(authority, &literal_segments(&decoded)?))
    }

    fn from_config_path(key: &str) -> Result<Self, PrefixError> {
        // Checked before separators collapse: afterwards `\\server\share` would read as
        // the local path `/server/share`.
        if starts_with_two_separators(key) {
            return Err(PrefixError::AmbiguousUnc);
        }
        let drive_absolute = matches!(
            key.as_bytes(),
            [letter, b':', b'/' | b'\\', ..] if letter.is_ascii_alphabetic()
        );
        if !drive_absolute && !key.starts_with(['/', '\\']) {
            return Err(PrefixError::Relative);
        }
        Ok(Self::assemble("", &literal_segments(key)?))
    }

    /// Classifies `authority` and joins already-normalized `segments` below it.
    fn assemble(authority: &str, segments: &[&str]) -> Self {
        let local = is_local(authority) || is_drive(authority);
        let mut path = String::new();
        // `file://C:/notes` puts the drive where a host would be.
        let drive = is_drive(authority).then_some(authority);
        for (position, segment) in drive.iter().chain(segments).enumerate() {
            path.push('/');
            if local && position == 0 && is_drive(segment) {
                path.push_str(&segment.to_ascii_uppercase());
            } else {
                path.push_str(segment);
            }
        }
        if path.is_empty() {
            path.push('/');
        }
        let authority = if local {
            Authority::Local
        } else {
            Authority::Host(authority.to_ascii_lowercase())
        };
        Self { authority, path }
    }

    /// `true` when the path names no directory below the root.
    pub(crate) fn is_root(&self) -> bool {
        self.path == "/"
    }

    /// Canonical spelling compared by [`below`]: `/path` on this machine and
    /// `file://host/path` on another one, where a bare `file://host` is that host's root.
    ///
    /// A local key starts with `/` and a remote one never does, so a local `/host/path`
    /// cannot stand in for `file://host/path` or the reverse.
    pub(crate) fn key(&self) -> String {
        match &self.authority {
            Authority::Local => self.path.clone(),
            Authority::Host(host) if self.is_root() => format!("file://{host}"),
            Authority::Host(host) => format!("file://{host}{}", self.path),
        }
    }
}

/// The rest of `key` below `prefix`, without its leading `/`, when `key` is `prefix`
/// itself or one of its `/`-delimited descendants. Both are [`FileAddress::key`] strings.
pub(crate) fn below<'a>(key: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = key.strip_prefix(prefix)?;
    if rest.is_empty() {
        Some(rest)
    } else {
        rest.strip_prefix('/')
    }
}

/// Splits the text after `file:` into the authority between `//` and the next `/`, and
/// the path. `file:/path` has no authority.
fn split_authority(rest: &str) -> (&str, &str) {
    match rest.strip_prefix("//") {
        Some(rest) => rest.split_at(rest.find('/').unwrap_or(rest.len())),
        None => ("", rest),
    }
}

fn is_local(authority: &str) -> bool {
    authority.is_empty() || authority.eq_ignore_ascii_case("localhost")
}

/// `true` for a Windows drive such as `C:`.
fn is_drive(segment: &str) -> bool {
    matches!(segment.as_bytes(), [letter, b':'] if letter.is_ascii_alphabetic())
}

/// Host names a config prefix may spell, including `wsl$` and `wsl.localhost`. User
/// info, ports, whitespace, and escapes are left out, so they can never be matched.
fn is_host_name(authority: &str) -> bool {
    let mut chars = authority.chars();
    chars.next().is_some_and(char::is_alphanumeric)
        && chars.all(|c| c.is_alphanumeric() || matches!(c, '-' | '.' | '_' | '$'))
}

fn starts_with_two_separators(text: &str) -> bool {
    matches!(text.as_bytes(), [b'/' | b'\\', b'/' | b'\\', ..])
}

fn reject_controls(text: &str) -> Result<(), PrefixError> {
    if text.chars().any(char::is_control) {
        return Err(PrefixError::Control);
    }
    Ok(())
}

/// Segments of a config path, which is written out in full: `.` and `..` are rejected
/// instead of resolved.
fn literal_segments(path: &str) -> Result<Vec<&str>, PrefixError> {
    let mut segments = Vec::new();
    for segment in path.split(['/', '\\']) {
        match segment {
            "" => {}
            "." | ".." => return Err(PrefixError::DotSegment),
            normal => segments.push(normal),
        }
    }
    Ok(segments)
}

/// Why a config entry is not a `file:` URL prefix. Each message completes
/// "`<entry>` …".
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PrefixError {
    /// Nothing but whitespace.
    Blank,
    /// A control character, written or percent-encoded.
    Control,
    /// A URL of another scheme.
    ForeignScheme(String),
    /// Neither rooted, drive-absolute, nor an absolute `file:` URL.
    Relative,
    /// Two leading separators, which read as a UNC share or as a local path.
    AmbiguousUnc,
    /// A `?query` or `#fragment` on a URL.
    QueryOrFragment,
    /// A host that is not a plain host name.
    Authority(String),
    /// A `%` that starts no two-digit escape.
    Escape,
    /// Escapes that decode to a NUL byte or to bytes that are not UTF-8.
    Undecodable(InvalidTarget),
    /// A `.` or `..` segment, written or percent-encoded.
    DotSegment,
}

impl fmt::Display for PrefixError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Blank => f.write_str("must not be empty"),
            Self::Control => f.write_str("must not contain control characters"),
            Self::ForeignScheme(scheme) => write!(
                f,
                "uses the `{scheme}:` scheme; write an absolute path such as `/home/me/vault` or a `file:` URL such as `file://host/share`"
            ),
            Self::Relative => f.write_str(
                "is relative; write an absolute path such as `/home/me/vault` or `C:/vault`, or a `file:` URL such as `file://host/share`",
            ),
            Self::AmbiguousUnc => f.write_str(
                "starts with two path separators, which is ambiguous; write `file://host/share` for a share on another host, or a path with one leading `/` for a local directory",
            ),
            Self::QueryOrFragment => f.write_str("must not carry a `?query` or `#fragment`"),
            Self::Authority(host) => write!(
                f,
                "names the host `{host}`, which is not a plain host name; leave out user info, ports, and spaces, as in `file://host/share`"
            ),
            Self::Escape => {
                f.write_str("has a `%` that starts no two-digit escape; write a literal `%` as `%25`")
            }
            Self::Undecodable(InvalidTarget::NullByte) => {
                f.write_str("has percent-escapes that decode to a NUL byte")
            }
            Self::Undecodable(InvalidTarget::InvalidUtf8) => {
                f.write_str("has percent-escapes that decode to bytes that are not UTF-8")
            }
            Self::DotSegment => {
                f.write_str("must not contain `.` or `..` segments; write the resolved path")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(location: &str) -> String {
        FileAddress::from_link(location)
            .expect("decodable link")
            .0
            .key()
    }

    fn config(raw: &str) -> Result<String, String> {
        FileAddress::from_config(raw)
            .map(|address| address.key())
            .map_err(|err| err.to_string())
    }

    #[test]
    fn links_split_the_authority_before_decoding_and_normalize_the_path() {
        for (location, key) in [
            ("/mnt/vault/a.md", "/mnt/vault/a.md"),
            ("///mnt/vault/a.md", "/mnt/vault/a.md"),
            ("//LOCALHOST/mnt/vault", "/mnt/vault"),
            ("///", "/"),
            ("", "/"),
            // Separators collapse and dot segments resolve before anything is matched.
            (r"///mnt//vault\notes/./x/../a.md", "/mnt/vault/notes/a.md"),
            ("///mnt/%2E%2E/%2e%2e/../etc", "/etc"),
            ("///mnt/a%2Fb/c%20d.md", "/mnt/a/b/c d.md"),
            // A literal `%` that starts no escape is kept.
            ("///mnt/100%/a.md", "/mnt/100%/a.md"),
            // A drive letter is uppercased wherever it leads a local path; the rest keeps
            // its case.
            ("///z:/Docs/a.md", "/Z:/Docs/a.md"),
            ("//c:/Docs", "/C:/Docs"),
            ("/c:", "/C:"),
            ("///mnt/c:/x", "/mnt/c:/x"),
            // The host is folded in ASCII; its path keeps its case, drive-like or not.
            (
                "//WSL.localhost/Ubuntu/Home",
                "file://wsl.localhost/Ubuntu/Home",
            ),
            ("//wsl$/Ubuntu/home", "file://wsl$/Ubuntu/home"),
            ("//server/c:/x", "file://server/c:/x"),
            ("//server", "file://server"),
            ("//server/", "file://server"),
            // An encoded slash stays in the path and cannot end the authority early.
            ("//server%2Fshare/x", "file://server%2fshare/x"),
            ("//user@server:80/x", "file://user@server:80/x"),
        ] {
            assert_eq!(link(location), key, "{location}");
        }
        assert_eq!(
            FileAddress::from_link("///mnt/bad%00.md"),
            Err(InvalidTarget::NullByte)
        );
        assert_eq!(
            FileAddress::from_link("//server/bad%FF.md"),
            Err(InvalidTarget::InvalidUtf8)
        );
        let (local, _) = FileAddress::from_link("//c:/Docs").expect("drive host");
        assert_eq!(local.authority, Authority::Local);
        assert!(!local.is_root());
        let (remote, _) = FileAddress::from_link("//Server").expect("bare host");
        assert_eq!(remote.authority, Authority::Host("server".to_owned()));
        assert!(remote.is_root());
        assert_eq!(remote.path, "/");
    }

    #[test]
    fn config_prefixes_accept_every_absolute_spelling_of_one_address() {
        for (raw, key) in [
            ("/mnt/vault", "/mnt/vault"),
            (" /mnt//vault/ ", "/mnt/vault"),
            (r"\mnt\vault\", "/mnt/vault"),
            ("file:/mnt/vault", "/mnt/vault"),
            ("FILE:///mnt/vault/", "/mnt/vault"),
            ("file://localhost/mnt/vault", "/mnt/vault"),
            (r"C:\shared\", "/C:/shared"),
            ("c:/shared", "/C:/shared"),
            ("/z:/Docs", "/Z:/Docs"),
            ("file:///z:/Docs", "/Z:/Docs"),
            ("file://z:/Docs", "/Z:/Docs"),
            ("/", "/"),
            ("file:///", "/"),
            (
                "file://WSL.localhost/Ubuntu/home/me",
                "file://wsl.localhost/Ubuntu/home/me",
            ),
            ("file://wsl$/Ubuntu/home/me/", "file://wsl$/Ubuntu/home/me"),
            ("file://offline", "file://offline"),
            ("file://offline/", "file://offline"),
            // A URL is decoded once; a filesystem path is literal.
            ("file:///mnt/my%20vault/100%25", "/mnt/my vault/100%"),
            ("/mnt/my%20vault/100%", "/mnt/my%20vault/100%"),
            ("/mnt/c#/notes?", "/mnt/c#/notes?"),
            ("file:///mnt/a%2Fb", "/mnt/a/b"),
            ("file://server/c:/x", "file://server/c:/x"),
        ] {
            assert_eq!(config(raw).as_deref(), Ok(key), "{raw}");
        }
    }

    #[test]
    fn config_prefixes_reject_what_no_link_could_match_unambiguously() {
        for (raw, needle) in [
            ("  ", "must not be empty"),
            ("/mnt/a\tb", "control characters"),
            ("file:///mnt/a%0Ab", "control characters"),
            ("mnt/vault", "is relative"),
            ("./vault", "is relative"),
            ("C:vault", "is relative"),
            ("C:", "is relative"),
            ("file:vault", "is relative"),
            ("https://example.com/docs", "uses the `https:` scheme"),
            ("smb://server/share", "uses the `smb:` scheme"),
            (r"\\server\share", "starts with two path separators"),
            ("//server/share", "starts with two path separators"),
            (r"\/server/share", "starts with two path separators"),
            (r"/\server/share", "starts with two path separators"),
            ("file:////server/share", "starts with two path separators"),
            (
                r"file://localhost/\server",
                "starts with two path separators",
            ),
            ("file:///mnt/a?x=1", "`?query` or `#fragment`"),
            ("file://server/share#top", "`?query` or `#fragment`"),
            ("file://user@server/share", "names the host `user@server`"),
            ("file://server:445/share", "names the host `server:445`"),
            ("file://my server/share", "names the host `my server`"),
            ("file://server%2Fshare/x", "names the host `server%2Fshare`"),
            (r"file://server\share", r"names the host `server\share`"),
            ("file://[::1]/share", "names the host `[::1]`"),
            ("file:///mnt/100%/a", "starts no two-digit escape"),
            ("file:///mnt/%zz", "starts no two-digit escape"),
            ("file:///mnt/%00", "decode to a NUL byte"),
            ("file://server/%FF", "not UTF-8"),
            ("/mnt/../etc", "`.` or `..` segments"),
            ("/mnt/./a", "`.` or `..` segments"),
            (r"C:\a\..\b", "`.` or `..` segments"),
            ("file:///mnt/%2E%2E/etc", "`.` or `..` segments"),
            ("file://server/a/%2e/b", "`.` or `..` segments"),
        ] {
            let err = config(raw).expect_err(raw);
            assert!(err.contains(needle), "`{raw}` → {err}");
        }
    }

    #[test]
    fn prefixes_match_only_themselves_and_slash_delimited_descendants() {
        let matched = |location: &str, prefix: &str| {
            let key = link(location);
            let prefix = config(prefix).expect("valid prefix");
            below(&key, &prefix).map(str::to_owned)
        };
        let suffix = |text: &str| Some(text.to_owned());
        assert_eq!(matched("///mnt/vault", "/mnt/vault"), suffix(""));
        assert_eq!(
            matched("///mnt/vault/a/b.md", "/mnt/vault"),
            suffix("a/b.md")
        );
        assert_eq!(matched("///mnt/vault2/a.md", "/mnt/vault"), None);
        assert_eq!(matched("///mnt", "/mnt/vault"), None);
        // The path tail is case-sensitive; a drive letter is not.
        assert_eq!(matched("///mnt/Vault/a.md", "/mnt/vault"), None);
        assert_eq!(matched("///z:/docs/a.md", "/Z:/docs"), suffix("a.md"));
        assert_eq!(
            matched("///Z:/docs/a.md", "file:///z:/docs"),
            suffix("a.md")
        );
        assert_eq!(matched("///z:/Docs/a.md", "/Z:/docs"), None);

        // A host prefix covers that host alone, from its root or from a path.
        assert_eq!(
            matched("//Offline/any/a.md", "file://offline"),
            suffix("any/a.md")
        );
        assert_eq!(matched("//offline", "file://offline"), suffix(""));
        assert_eq!(matched("//offline2/a.md", "file://offline"), None);
        assert_eq!(matched("//offline.example/a.md", "file://offline"), None);
        assert_eq!(
            matched(
                "//wsl.localhost/Ubuntu/home/a.md",
                "file://wsl.localhost/Ubuntu"
            ),
            suffix("home/a.md")
        );
        assert_eq!(
            matched(
                "//wsl.localhost/Ubuntu2/a.md",
                "file://wsl.localhost/Ubuntu"
            ),
            None
        );
        assert_eq!(
            matched("//wsl$/Ubuntu/a.md", "file://wsl.localhost/Ubuntu"),
            None
        );

        // Local and remote addresses never cross, whatever their paths spell.
        assert_eq!(matched("///server/share/a.md", "file://server/share"), None);
        assert_eq!(matched("//server/share/a.md", "/server/share"), None);
        assert_eq!(matched("///file:/server/a.md", "file://server"), None);
    }

    #[test]
    fn schemes_exclude_drive_letters_and_decoding_keeps_stray_percents() {
        assert_eq!(scheme_of("FILE:///a"), Some(("file".to_owned(), "///a")));
        assert_eq!(
            scheme_of("app+x.y-z:open"),
            Some(("app+x.y-z".to_owned(), "open"))
        );
        assert_eq!(scheme_of(r"C:\notes"), None);
        assert_eq!(scheme_of("docs/a:b"), None);
        assert_eq!(scheme_of("1x:y"), None);
        assert_eq!(percent_decode("a%20b%2").as_deref(), Ok("a b%2"));
        assert_eq!(percent_decode("100%").as_deref(), Ok("100%"));
    }
}
