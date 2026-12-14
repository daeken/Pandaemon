//! Read-only evidence from local Git objects. This does not interpret spec text,
//! inspect the checkout, run target code, or infer that any work is Done.
//!
//! The caller must select a trusted absolute, symlink-free repository root and
//! independently approve the exact public spec and citation paths for this
//! snapshot. Do not build the allowlist from proposals or repository text.
//! The adapter cannot detect credentials misfiled in approved content. Do not
//! log the returned text or evidence from repositories not approved for that use.
//!
//! macOS only: uses system Git plumbing in a private temporary bare view.
//! Git sees only read-only descriptors to bounded local loose objects and pack
//! pairs, via private `/dev/fd` aliases. Neither packs nor checkout files are
//! copied; a crash can leave only scratch metadata and dead descriptor aliases.
//! Target config, hooks, indexes, replacements, remotes, and worktrees are not
//! used. Shared/alternate stores, linked worktrees and reftable fail closed.
//! No parent history is visited. The filesystem and system Git are trusted;
//! do not use this as a sandbox for arbitrary malicious Git-format metadata.

use std::fmt;
use std::path::Path;

/// The only selectors accepted. No revision expressions or tag peeling.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Revision<'a> {
    Head,
    Commit(&'a str),
}

/// Exact, caller-verified non-secret paths, independent of the untrusted spec.
pub struct ReadPolicy<'a> {
    pub spec_path: &'a str,
    pub citation_paths: &'a [&'a str],
}

/// Inclusive, one-based lines. LF separates lines; CRLF is accepted and a
/// terminal LF does not introduce an extra empty line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LineRange {
    pub start: u32,
    pub end: u32,
}

/// Commit-pinned location evidence, not evidence that a behavioral claim is true.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvidenceRef {
    commit: String,
    path: String,
    lines: Option<LineRange>,
}

impl EvidenceRef {
    pub fn commit(&self) -> &str {
        &self.commit
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn lines(&self) -> Option<LineRange> {
        self.lines
    }
}

impl fmt::Display for EvidenceRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "git:{}:{}", self.commit, self.path)?;
        if let Some(lines) = self.lines {
            write!(f, "#L{}-L{}", lines.start, lines.end)?;
        }
        Ok(())
    }
}

pub struct TrackedSpec {
    pub text: String,
    pub evidence: EvidenceRef,
}

impl fmt::Debug for TrackedSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrackedSpec")
            .field("text", &"<redacted>")
            .finish_non_exhaustive()
    }
}

/// Approved text borrowed only during a bounded citation scan. Intentionally
/// not Debug; a citation can name only a line in this exact pinned blob.
pub(crate) struct CitationText<'a> {
    pub(crate) text: &'a str,
    commit: &'a str,
    path: &'a str,
    line_count: usize,
}

impl CitationText<'_> {
    pub(crate) fn cite_line(&self, line: u32) -> Option<EvidenceRef> {
        (line != 0 && line as usize <= self.line_count).then(|| EvidenceRef {
            commit: self.commit.into(),
            path: self.path.into(),
            lines: Some(LineRange {
                start: line,
                end: line,
            }),
        })
    }
}

/// Diagnostics intentionally contain no repository paths, text, or Git output.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SnapshotError {
    UnsupportedRepository,
    UnsupportedRevision,
    CommitUnavailable,
    ObjectUnavailable,
    InvalidObject,
    InvalidPath,
    DeniedPath,
    UntrackedPath,
    UnsupportedEntry,
    InvalidRange,
    UnsupportedText,
    LimitExceeded,
    ReadFailed,
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnsupportedRepository => "unsupported local repository layout",
            Self::UnsupportedRevision => "expected HEAD or a full commit ID",
            Self::CommitUnavailable => "commit cannot be pinned from local Git objects/refs",
            Self::ObjectUnavailable => "required local Git object is unavailable",
            Self::InvalidObject => "invalid Git object",
            Self::InvalidPath => "unsupported repository-relative path",
            Self::DeniedPath => "path is not approved for snapshot evidence",
            Self::UntrackedPath => "path not found in the pinned commit tree",
            Self::UnsupportedEntry => "not a supported tracked regular file",
            Self::InvalidRange => "invalid or out-of-bounds line range",
            Self::UnsupportedText => "not supported UTF-8 text",
            Self::LimitExceeded => "snapshot read limit exceeded",
            Self::ReadFailed => "local snapshot read failed",
        })
    }
}

impl std::error::Error for SnapshotError {}

/// A pinned commit and its root tree. This object holds a directory descriptor,
/// never a mutable branch or an open checkout file.
#[cfg(target_os = "macos")]
pub struct RepoSnapshot {
    objects: std::fs::File,
    packs: Vec<(String, std::fs::File)>,
    pack_offsets: std::sync::Mutex<()>,
    commit: String,
    tree: String,
    spec_path: String,
    citation_paths: Vec<String>,
}

/// Platforms without a tested descriptor-backed Git view fail closed.
#[cfg(not(target_os = "macos"))]
pub struct RepoSnapshot {
    _unsupported: (),
}

#[cfg(not(target_os = "macos"))]
impl RepoSnapshot {
    pub fn pin(_: &Path, _: Revision<'_>, _: ReadPolicy<'_>) -> Result<Self, SnapshotError> {
        Err(SnapshotError::UnsupportedRepository)
    }

    pub fn commit(&self) -> &str {
        unreachable!()
    }

    pub fn read_spec(&self) -> Result<TrackedSpec, SnapshotError> {
        Err(SnapshotError::UnsupportedRepository)
    }

    pub(crate) fn visit_citation_text(
        &self,
        _: &[&str],
        _: usize,
        _: impl FnMut(CitationText<'_>),
    ) -> Result<(), SnapshotError> {
        Err(SnapshotError::UnsupportedRepository)
    }

    pub fn validate_citation(
        &self,
        _: &str,
        _: Option<LineRange>,
    ) -> Result<EvidenceRef, SnapshotError> {
        Err(SnapshotError::UnsupportedRepository)
    }
}

#[cfg(target_os = "macos")]
mod local {
    use super::*;
    use SnapshotError::*;
    use ring::digest;
    use std::collections::{BTreeMap, HashSet};
    use std::ffi::{CStr, CString};
    use std::fs::{self, File};
    use std::io::{self, Read};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::os::unix::process::CommandExt;
    use std::path::Component;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    const MAX_BLOB: usize = 256 * 1024;
    const MAX_COMMIT: usize = 256 * 1024;
    const MAX_TREE: usize = 1024 * 1024;
    const MAX_OBJECT_BYTES: usize = 4 * 1024 * 1024;
    const MAX_PATH_BYTES: usize = 512;
    const MAX_COMPONENTS: usize = 16;
    const MAX_APPROVED_CITATIONS: usize = 256;
    const MAX_REF: usize = 1024;
    const MAX_PACKED_REFS: usize = 256 * 1024;
    const MAX_PACK_BYTES: u64 = 128 * 1024 * 1024;
    const MAX_PACKS: usize = 32;
    const MAX_PACK_ENTRIES: usize = 512;
    const DEFLATE_OVERHEAD: usize = 64 * 1024;
    const DEADLINE: Duration = Duration::from_secs(5);

    impl RepoSnapshot {
        /// Resolve once and verify the selected object is a commit. The policy
        /// is applied before opening the repository; no files are scanned.
        pub fn pin(
            repo_root: &Path,
            revision: Revision<'_>,
            policy: ReadPolicy<'_>,
        ) -> Result<Self, SnapshotError> {
            check_path(policy.spec_path)?;
            if policy.citation_paths.len() > MAX_APPROVED_CITATIONS {
                return Err(LimitExceeded);
            }
            for path in policy.citation_paths {
                check_path(path)?;
            }
            if let Revision::Commit(value) = revision {
                if !is_oid(value.as_bytes()) {
                    return Err(UnsupportedRevision);
                }
            }
            let root = open_root(repo_root)?;
            let git = open_dir(&root, b".git").map_err(|_| UnsupportedRepository)?;
            let objects = open_dir(&git, b"objects").map_err(|_| UnsupportedRepository)?;
            reject_external_storage(&git, &objects)?;
            let commit = match revision {
                Revision::Head => resolve_head(&git)?,
                Revision::Commit(value) => value.to_ascii_lowercase(),
            };
            let mut budget = MAX_OBJECT_BYTES;
            let packs = open_packs(&objects, commit.len())?;
            let mut view = GitView::new(&objects, &packs, commit.len())?;
            let contents = view
                .read_object(&commit, "commit", MAX_COMMIT, &mut budget)
                .map_err(|err| match err {
                    ObjectUnavailable => CommitUnavailable,
                    other => other,
                })?;
            let tree = contents
                .split(|byte| *byte == b'\n')
                .next()
                .and_then(|line| line.strip_prefix(b"tree "))
                .filter(|oid| oid.len() == commit.len() && is_oid(oid))
                .ok_or(InvalidObject)?;
            let tree = std::str::from_utf8(tree)
                .map_err(|_| InvalidObject)?
                .to_ascii_lowercase();
            Ok(Self {
                objects,
                packs,
                pack_offsets: std::sync::Mutex::new(()),
                commit,
                tree,
                spec_path: policy.spec_path.into(),
                citation_paths: policy
                    .citation_paths
                    .iter()
                    .map(|path| (*path).into())
                    .collect(),
            })
        }

        pub fn commit(&self) -> &str {
            &self.commit
        }

        pub fn read_spec(&self) -> Result<TrackedSpec, SnapshotError> {
            let mut budget = MAX_OBJECT_BYTES;
            // macOS /dev/fd duplicates share offsets with their source. Only
            // one operation can hand these pack descriptors to Git at a time.
            let _offsets = self.pack_offsets.try_lock().map_err(|_| ReadFailed)?;
            let mut view = GitView::new(&self.objects, &self.packs, self.commit.len())?;
            let blob = self.find_blob(&mut view, &self.spec_path, &mut budget)?;
            let text = read_text(&mut view, &blob, MAX_BLOB, &mut budget)?;
            Ok(TrackedSpec {
                text,
                evidence: self.evidence(&self.spec_path, None),
            })
        }

        /// Visit only explicitly requested, independently approved citation
        /// blobs, never the spec itself. Preflight all paths before any reads.
        /// One Git view shares object and time budgets for the whole scan.
        pub(crate) fn visit_citation_text(
            &self,
            paths: &[&str],
            mut text_budget: usize,
            mut visit: impl FnMut(CitationText<'_>),
        ) -> Result<(), SnapshotError> {
            if paths.len() > MAX_APPROVED_CITATIONS {
                return Err(LimitExceeded);
            }
            for &path in paths {
                check_path(path)?;
                if path == self.spec_path
                    || !self.citation_paths.iter().any(|allowed| allowed == path)
                {
                    return Err(DeniedPath);
                }
            }
            if paths.is_empty() {
                return Ok(());
            }
            let mut budget = MAX_OBJECT_BYTES;
            let _offsets = self.pack_offsets.try_lock().map_err(|_| ReadFailed)?;
            let mut view = GitView::new(&self.objects, &self.packs, self.commit.len())?;
            for &path in paths {
                let blob = self.find_blob(&mut view, path, &mut budget)?;
                let text = read_text(&mut view, &blob, MAX_BLOB.min(text_budget), &mut budget)?;
                text_budget -= text.len();
                visit(CitationText {
                    text: &text,
                    commit: &self.commit,
                    path,
                    line_count: text.split_terminator('\n').count(),
                });
            }
            Ok(())
        }

        /// A path-only citation verifies the tracked tree entry, not its blob
        /// availability/contents. A range additionally verifies and bounds the
        /// approved UTF-8 blob; citation text is never returned.
        pub fn validate_citation(
            &self,
            path: &str,
            lines: Option<LineRange>,
        ) -> Result<EvidenceRef, SnapshotError> {
            check_path(path)?;
            if path != self.spec_path && !self.citation_paths.iter().any(|allowed| allowed == path)
            {
                return Err(DeniedPath);
            }
            if lines.is_some_and(|range| range.start == 0 || range.end < range.start) {
                return Err(InvalidRange);
            }
            let mut budget = MAX_OBJECT_BYTES;
            // macOS /dev/fd duplicates share offsets with their source. Only
            // one operation can hand these pack descriptors to Git at a time.
            let _offsets = self.pack_offsets.try_lock().map_err(|_| ReadFailed)?;
            let mut view = GitView::new(&self.objects, &self.packs, self.commit.len())?;
            let blob = self.find_blob(&mut view, path, &mut budget)?;
            if let Some(range) = lines {
                let text = read_text(&mut view, &blob, MAX_BLOB, &mut budget)?;
                if range.end as usize > text.split_terminator('\n').count() {
                    return Err(InvalidRange);
                }
            }
            Ok(self.evidence(path, lines))
        }

        fn evidence(&self, path: &str, lines: Option<LineRange>) -> EvidenceRef {
            EvidenceRef {
                commit: self.commit.clone(),
                path: path.into(),
                lines,
            }
        }

        fn find_blob(
            &self,
            view: &mut GitView<'_>,
            path: &str,
            budget: &mut usize,
        ) -> Result<String, SnapshotError> {
            let mut id = self.tree.clone();
            let mut names = path.split('/').peekable();
            let oid_width = self.commit.len() / 2;
            while let Some(name) = names.next() {
                let tree = view.read_object(&id, "tree", MAX_TREE, budget)?;
                let entry = tree_entry(&tree, name.as_bytes(), oid_width)?.ok_or(UntrackedPath)?;
                match (names.peek().is_some(), entry.mode) {
                    (true, b"40000") => id = hex::encode(entry.oid),
                    (false, b"100644" | b"100755") => return Ok(hex::encode(entry.oid)),
                    _ => return Err(UnsupportedEntry),
                }
            }
            Err(InvalidPath)
        }
    }

    fn read_text(
        view: &mut GitView<'_>,
        id: &str,
        max_bytes: usize,
        budget: &mut usize,
    ) -> Result<String, SnapshotError> {
        let bytes = view.read_object(id, "blob", max_bytes, budget)?;
        // UTF-8 alone does not reject NULs or terminal control sequences.
        let text = String::from_utf8(bytes).map_err(|_| UnsupportedText)?;
        if text
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\t' | '\r' | '\n'))
        {
            return Err(UnsupportedText);
        }
        Ok(text)
    }

    fn check_path(path: &str) -> Result<(), SnapshotError> {
        if path.len() > MAX_PATH_BYTES || path.split('/').count() > MAX_COMPONENTS {
            return Err(LimitExceeded);
        }
        for component in path.split('/') {
            if component.is_empty()
                || matches!(component, "." | "..")
                || !component
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
            {
                return Err(InvalidPath);
            }
            let lower = component.to_ascii_lowercase();
            // Defense in depth, not a content-classification mechanism.
            if (lower.starts_with('.') && !matches!(lower.as_str(), ".github" | ".gitlab"))
                || lower.contains("secret")
                || lower.contains("credential")
                || lower == "id_rsa"
                || lower == "id_ed25519"
                || [".key", ".pem", ".p12", ".pfx", ".keystore"]
                    .iter()
                    .any(|ext| lower.ends_with(ext))
            {
                return Err(DeniedPath);
            }
        }
        Ok(())
    }

    fn is_oid(value: &[u8]) -> bool {
        matches!(value.len(), 40 | 64) && value.iter().all(u8::is_ascii_hexdigit)
    }

    fn open_root(path: &Path) -> Result<File, SnapshotError> {
        if !path.is_absolute() || path.as_os_str().as_bytes().len() > 4096 {
            return Err(UnsupportedRepository);
        }
        let mut dir = File::open("/").map_err(|_| ReadFailed)?;
        for component in path.components() {
            match component {
                Component::RootDir => (),
                Component::Normal(name) => {
                    dir = open_dir(&dir, name.as_bytes()).map_err(|_| UnsupportedRepository)?;
                }
                _ => return Err(UnsupportedRepository),
            }
        }
        Ok(dir)
    }

    fn open_dir(dir: &File, name: &[u8]) -> io::Result<File> {
        open_at(dir, name, libc::O_DIRECTORY)
    }

    fn open_at(dir: &File, name: &[u8], extra_flags: libc::c_int) -> io::Result<File> {
        let name = CString::new(name).map_err(|_| io::ErrorKind::InvalidInput)?;
        let flags = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK;
        // SAFETY: live directory fd; NUL-terminated single component; no O_CREAT.
        let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags | extra_flags) };
        if fd < 0 {
            Err(io::Error::last_os_error())
        } else {
            // SAFETY: openat returned a new owned fd.
            Ok(unsafe { File::from_raw_fd(fd) })
        }
    }

    fn read_file(dir: &File, name: &[u8], max: usize) -> Result<Vec<u8>, SnapshotError> {
        let file = open_regular(dir, name, max as u64, false)?;
        let mut bytes = Vec::new();
        file.take(max as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| ReadFailed)?;
        if bytes.len() > max {
            return Err(LimitExceeded);
        }
        Ok(bytes)
    }

    fn stat_at(dir: &File, name: &[u8]) -> Result<libc::stat, SnapshotError> {
        let c_name = CString::new(name).map_err(|_| ReadFailed)?;
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: valid fd and path, stat output is read only on success.
        if unsafe {
            libc::fstatat(
                dir.as_raw_fd(),
                c_name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            return Err(classify_missing(io::Error::last_os_error()));
        }
        // SAFETY: fstatat succeeded.
        Ok(unsafe { stat.assume_init() })
    }

    fn open_regular(
        dir: &File,
        name: &[u8],
        max: u64,
        allow_hardlinks: bool,
    ) -> Result<File, SnapshotError> {
        let stat = stat_at(dir, name)?;
        if (stat.st_mode & libc::S_IFMT) != libc::S_IFREG
            || (!allow_hardlinks && stat.st_nlink != 1)
        {
            return Err(UnsupportedRepository);
        }
        let file = open_at(dir, name, 0).map_err(classify_missing)?;
        let meta = file.metadata().map_err(|_| ReadFailed)?;
        if !meta.is_file()
            || (!allow_hardlinks && meta.nlink() != 1)
            || meta.ino() != stat.st_ino as u64
            || meta.dev() != stat.st_dev as u64
        {
            return Err(UnsupportedRepository);
        }
        if meta.len() > max {
            return Err(LimitExceeded);
        }
        Ok(file)
    }

    fn classify_missing(error: io::Error) -> SnapshotError {
        match error.raw_os_error() {
            Some(libc::ENOENT) => ObjectUnavailable,
            Some(libc::ELOOP | libc::ENOTDIR) => UnsupportedRepository,
            _ => ReadFailed,
        }
    }

    fn resolve_head(git: &File) -> Result<String, SnapshotError> {
        let read_ref = |dir, name| {
            read_file(dir, name, MAX_REF).map_err(|error| match error {
                ObjectUnavailable => CommitUnavailable,
                other => other,
            })
        };
        let head = read_ref(git, b"HEAD")?;
        let head = head.strip_suffix(b"\n").unwrap_or(&head);
        let value = if let Some(reference) = head.strip_prefix(b"ref: refs/heads/") {
            let names = reference.split(|byte| *byte == b'/').peekable();
            if names.clone().count() > MAX_COMPONENTS
                || names.clone().any(|part| {
                    part.is_empty()
                        || part.starts_with(b".")
                        || part.ends_with(b".lock")
                        || !part.iter().all(|byte| {
                            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')
                        })
                })
            {
                return Err(UnsupportedRevision);
            }
            match resolve_loose_branch(git, names) {
                Ok(oid) => return Ok(oid),
                Err(ObjectUnavailable) => return resolve_packed_branch(git, reference),
                Err(error) => return Err(error),
            }
        } else {
            head
        };
        parse_ref_oid(value)
    }

    fn parse_ref_oid(value: &[u8]) -> Result<String, SnapshotError> {
        if !is_oid(value) {
            return Err(UnsupportedRevision);
        }
        Ok(std::str::from_utf8(value)
            .map_err(|_| UnsupportedRevision)?
            .to_ascii_lowercase())
    }

    fn resolve_loose_branch<'a>(
        git: &File,
        names: impl Iterator<Item = &'a [u8]>,
    ) -> Result<String, SnapshotError> {
        let refs = open_dir(git, b"refs").map_err(classify_missing)?;
        let mut dir = open_dir(&refs, b"heads").map_err(classify_missing)?;
        let mut names = names.peekable();
        while let Some(name) = names.next() {
            if names.peek().is_none() {
                let oid = read_file(&dir, name, MAX_REF)?;
                return parse_ref_oid(oid.strip_suffix(b"\n").unwrap_or(&oid));
            }
            dir = open_dir(&dir, name).map_err(classify_missing)?;
        }
        Err(UnsupportedRevision)
    }

    fn resolve_packed_branch(git: &File, branch: &[u8]) -> Result<String, SnapshotError> {
        let data =
            read_file(git, b"packed-refs", MAX_PACKED_REFS).map_err(|error| match error {
                ObjectUnavailable => CommitUnavailable,
                other => other,
            })?;
        let mut result = None;
        for line in data.split(|byte| *byte == b'\n') {
            if let Some(space) = line.iter().position(|byte| *byte == b' ') {
                let (oid, reference) = (&line[..space], &line[space + 1..]);
                if reference.strip_prefix(b"refs/heads/") == Some(branch) {
                    if result.is_some() {
                        return Err(InvalidObject);
                    }
                    result = Some(parse_ref_oid(oid)?);
                }
            }
        }
        result.ok_or(CommitUnavailable)
    }

    fn reject_external_storage(git: &File, objects: &File) -> Result<(), SnapshotError> {
        fn absent(dir: &File, name: &[u8]) -> Result<(), SnapshotError> {
            match stat_at(dir, name) {
                Err(ObjectUnavailable) => Ok(()),
                Ok(_) => Err(UnsupportedRepository),
                Err(other) => Err(other),
            }
        }
        absent(git, b"commondir")?;
        absent(git, b"reftable")?;
        match open_dir(objects, b"info").map_err(classify_missing) {
            Ok(info) => {
                absent(&info, b"alternates")?;
                absent(&info, b"http-alternates")
            }
            Err(ObjectUnavailable) => Ok(()),
            Err(other) => Err(other),
        }
    }

    fn open_packs(objects: &File, oid_len: usize) -> Result<Vec<(String, File)>, SnapshotError> {
        let dir = match open_dir(objects, b"pack").map_err(classify_missing) {
            Ok(dir) => dir,
            Err(ObjectUnavailable) => return Ok(Vec::new()),
            Err(other) => return Err(other),
        };
        // Read directory entries by descriptor, not by reopening a path.
        let listing = open_dir(&dir, b".").map_err(|_| ReadFailed)?;
        // SAFETY: valid directory fd. fdopendir owns the fd only on success.
        let handle = unsafe { libc::fdopendir(listing.as_raw_fd()) };
        if handle.is_null() {
            return Err(ReadFailed);
        }
        std::mem::forget(listing);
        struct Listing(*mut libc::DIR);
        impl Drop for Listing {
            fn drop(&mut self) {
                // SAFETY: owned fdopendir handle, closed exactly once.
                unsafe { libc::closedir(self.0) };
            }
        }
        let listing = Listing(handle);
        let mut pairs = BTreeMap::<String, (Option<File>, Option<File>)>::new();
        let mut remaining = MAX_PACK_BYTES;
        for _ in 0..MAX_PACK_ENTRIES {
            // SAFETY: valid owned DIR; we copy/use the name before readdir again.
            let entry = unsafe {
                *libc::__error() = 0;
                let entry = libc::readdir(listing.0);
                if entry.is_null() {
                    if *libc::__error() != 0 {
                        return Err(ReadFailed);
                    }
                    let mut files = Vec::new();
                    for (stem, (pack, index)) in pairs {
                        files.push((format!("{stem}.pack"), pack.ok_or(UnsupportedRepository)?));
                        files.push((format!("{stem}.idx"), index.ok_or(UnsupportedRepository)?));
                    }
                    return Ok(files);
                }
                CStr::from_ptr((*entry).d_name.as_ptr()).to_bytes()
            };
            if matches!(entry, b"." | b"..") {
                continue;
            }
            if (stat_at(&dir, entry)?.st_mode & libc::S_IFMT) != libc::S_IFREG {
                return Err(UnsupportedRepository);
            }
            let (stem, is_pack) = if let Some(stem) = entry.strip_suffix(b".pack") {
                (stem, true)
            } else if let Some(stem) = entry.strip_suffix(b".idx") {
                (stem, false)
            } else {
                // Never expose .promisor, .bitmap, multi-pack-index, etc.
                continue;
            };
            if !stem.strip_prefix(b"pack-").is_some_and(|id| {
                id.len() == oid_len && is_oid(id) && !id.iter().any(u8::is_ascii_uppercase)
            }) {
                return Err(UnsupportedRepository);
            }
            let file = open_regular(&dir, entry, remaining, true)?;
            let len = file.metadata().map_err(|_| ReadFailed)?.len();
            remaining = remaining.checked_sub(len).ok_or(LimitExceeded)?;
            let stem = std::str::from_utf8(stem).map_err(|_| UnsupportedRepository)?;
            let pair = pairs.entry(stem.into()).or_default();
            let slot = if is_pack { &mut pair.0 } else { &mut pair.1 };
            if slot.replace(file).is_some() || pairs.len() > MAX_PACKS {
                return Err(LimitExceeded);
            }
        }
        Err(LimitExceeded)
    }

    struct GitView<'a> {
        scratch: tempfile::TempDir,
        objects: &'a File,
        packs: &'a [(String, File)],
        loose: Vec<File>,
        seen: HashSet<String>,
        deadline: Instant,
    }

    impl<'a> GitView<'a> {
        fn new(
            objects: &'a File,
            packs: &'a [(String, File)],
            oid_len: usize,
        ) -> Result<Self, SnapshotError> {
            // Fixed system scratch location, never TMPDIR, HOME or target paths.
            let scratch = tempfile::Builder::new()
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir_in("/tmp")
                .map_err(|_| ReadFailed)?;
            let dir = scratch.path();
            fs::create_dir(dir.join("refs")).map_err(|_| ReadFailed)?;
            fs::create_dir_all(dir.join("objects/pack")).map_err(|_| ReadFailed)?;
            fs::write(dir.join("HEAD"), b"ref: refs/heads/snapshot-unused\n")
                .map_err(|_| ReadFailed)?;
            let config: &[u8] = if oid_len == 64 {
                b"[core]\nrepositoryformatversion = 1\nbare = true\n[extensions]\nobjectFormat = sha256\n"
            } else {
                b"[core]\nrepositoryformatversion = 0\nbare = true\n"
            };
            fs::write(dir.join("config"), config).map_err(|_| ReadFailed)?;
            for (name, file) in packs {
                symlink(
                    format!("/dev/fd/{}", file.as_raw_fd()),
                    dir.join("objects/pack").join(name),
                )
                .map_err(|_| ReadFailed)?;
            }
            Ok(Self {
                scratch,
                objects,
                packs,
                loose: Vec::new(),
                seen: HashSet::new(),
                deadline: Instant::now() + DEADLINE,
            })
        }

        fn expose_loose(&mut self, id: &str, cap: usize) -> Result<(), SnapshotError> {
            if !self.seen.insert(id.into()) {
                return Ok(());
            }
            let (first, rest) = id.split_at(2);
            let file = open_dir(self.objects, first.as_bytes())
                .map_err(classify_missing)
                .and_then(|dir| {
                    open_regular(&dir, rest.as_bytes(), (cap + DEFLATE_OVERHEAD) as u64, true)
                });
            let file = match file {
                Ok(file) => file,
                Err(ObjectUnavailable) => return Ok(()), // Git may find it in a validated pack.
                Err(other) => return Err(other),
            };
            let dir = self.scratch.path().join("objects").join(first);
            fs::create_dir_all(&dir).map_err(|_| ReadFailed)?;
            symlink(format!("/dev/fd/{}", file.as_raw_fd()), dir.join(rest))
                .map_err(|_| ReadFailed)?;
            self.loose.push(file);
            Ok(())
        }

        fn read_object(
            &mut self,
            id: &str,
            kind: &str,
            max: usize,
            budget: &mut usize,
        ) -> Result<Vec<u8>, SnapshotError> {
            self.expose_loose(id, max)?;
            let reported_kind = self.git(&["cat-file", "-t", id], 16)?;
            if reported_kind.strip_suffix(b"\n") != Some(kind.as_bytes()) {
                return Err(InvalidObject);
            }
            let reported_size = self.git(&["cat-file", "-s", id], 32)?;
            let size: usize =
                std::str::from_utf8(reported_size.strip_suffix(b"\n").ok_or(InvalidObject)?)
                    .map_err(|_| InvalidObject)?
                    .parse()
                    .map_err(|_| InvalidObject)?;
            if size > max || size > *budget {
                return Err(LimitExceeded);
            }
            let body = self.git(&["cat-file", kind, id], size)?;
            if body.len() != size {
                return Err(InvalidObject);
            }
            *budget -= size;
            let algorithm = if id.len() == 40 {
                &digest::SHA1_FOR_LEGACY_USE_ONLY
            } else {
                &digest::SHA256
            };
            let mut hash = digest::Context::new(algorithm);
            hash.update(format!("{kind} {size}\0").as_bytes());
            hash.update(&body);
            if hex::encode(hash.finish()) != id {
                return Err(InvalidObject);
            }
            Ok(body)
        }

        fn git(&self, args: &[&str], cap: usize) -> Result<Vec<u8>, SnapshotError> {
            let mut command = Command::new("/usr/bin/git");
            let dir = self.scratch.path();
            command
                .env_clear()
                .current_dir(dir)
                .env("HOME", dir)
                .env("XDG_CONFIG_HOME", dir)
                .env("LC_ALL", "C")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .env("GIT_NO_LAZY_FETCH", "1")
                .env("GIT_NO_REPLACE_OBJECTS", "1")
                .env("GIT_ALLOW_PROTOCOL", "")
                .env("GIT_OPTIONAL_LOCKS", "0")
                .env("GIT_ALLOC_LIMIT", "33554432")
                .arg("--git-dir=.")
                .arg("--no-pager")
                .args([
                    "-c",
                    "core.packedGitWindowSize=1m",
                    "-c",
                    "core.packedGitLimit=32m",
                ])
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            let fds: Vec<_> = self
                .packs
                .iter()
                .map(|(_, file)| file)
                .chain(self.loose.iter())
                .map(AsRawFd::as_raw_fd)
                .collect();
            // SAFETY: child-only async-signal-safe lseek/fcntl; parent keeps fds
            // live across spawn. Only these validated read-only fds are exposed.
            unsafe {
                command.pre_exec(move || {
                    for fd in &fds {
                        if libc::lseek(*fd, 0, libc::SEEK_SET) < 0
                            || libc::fcntl(*fd, libc::F_SETFD, 0) < 0
                        {
                            return Err(io::Error::last_os_error());
                        }
                    }
                    Ok(())
                });
            }
            if Instant::now() >= self.deadline {
                return Err(LimitExceeded);
            }
            let mut child = command.spawn().map_err(|_| ReadFailed)?;
            let result = (|| {
                let mut stdout = child.stdout.take().ok_or(ReadFailed)?;
                // SAFETY: the pipe is a live fd, and this sets only O_NONBLOCK.
                if unsafe { libc::fcntl(stdout.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
                    return Err(ReadFailed);
                }
                let mut output = Vec::new();
                let mut buffer = [0u8; 8192];
                loop {
                    if Instant::now() >= self.deadline {
                        return Err(LimitExceeded);
                    }
                    match stdout.read(&mut buffer) {
                        Ok(0) => {
                            if let Some(status) = child.try_wait().map_err(|_| ReadFailed)? {
                                return if status.success() {
                                    Ok(output)
                                } else {
                                    Err(ObjectUnavailable)
                                };
                            }
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        Ok(n) => {
                            if output.len() + n > cap {
                                return Err(LimitExceeded);
                            }
                            output.extend_from_slice(&buffer[..n]);
                        }
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(2))
                        }
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => (),
                        Err(_) => return Err(ReadFailed),
                    }
                }
            })();
            if result.is_err() {
                let _ = child.kill();
                let _ = child.wait();
            }
            result
        }
    }

    struct Entry<'a> {
        mode: &'a [u8],
        oid: &'a [u8],
    }

    fn tree_entry<'a>(
        mut tree: &'a [u8],
        name: &[u8],
        oid_width: usize,
    ) -> Result<Option<Entry<'a>>, SnapshotError> {
        let mut result = None;
        while !tree.is_empty() {
            let space = tree
                .iter()
                .take(7)
                .position(|byte| *byte == b' ')
                .ok_or(InvalidObject)?;
            let (mode, after) = (&tree[..space], &tree[space + 1..]);
            let nul = after
                .iter()
                .position(|byte| *byte == 0)
                .ok_or(InvalidObject)?;
            let entry_name = &after[..nul];
            if entry_name.is_empty()
                || entry_name.contains(&b'/')
                || matches!(entry_name, b"." | b"..")
            {
                return Err(InvalidObject);
            }
            let tail = &after[nul + 1..];
            let oid = tail.get(..oid_width).ok_or(InvalidObject)?;
            if entry_name == name && result.replace(Entry { mode, oid }).is_some() {
                return Err(InvalidObject);
            }
            tree = &tail[oid_width..];
        }
        Ok(result)
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use SnapshotError::*;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;
    use std::process::Command;

    struct Fixture {
        _temp: tempfile::TempDir,
        root: PathBuf,
        home: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            Self::with_format("--object-format=sha1")
        }

        fn with_format(format: &str) -> Self {
            let temp = tempfile::tempdir_in("/tmp").unwrap();
            let root = fs::canonicalize(temp.path()).unwrap().join("repo");
            let home = temp.path().join("home");
            fs::create_dir(&root).unwrap();
            fs::create_dir(&home).unwrap();
            let fixture = Self {
                _temp: temp,
                root,
                home,
            };
            fixture.git(&[
                "init",
                "--quiet",
                "--template=",
                "--initial-branch=main",
                format,
            ]);
            fixture
        }

        fn git(&self, args: &[&str]) -> String {
            let result = Command::new("/usr/bin/git")
                .current_dir(&self.root)
                .env_clear()
                .env("HOME", &self.home)
                .env("XDG_CONFIG_HOME", &self.home)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .env(
                    "GIT_ALLOW_PROTOCOL",
                    if args[0] == "clone" { "file" } else { "" },
                )
                .env("GIT_NO_LAZY_FETCH", "1")
                .args([
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=fixture@example.invalid",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "synthetic Git command failed: {}",
                args[0]
            );
            String::from_utf8(result.stdout).unwrap().trim().into()
        }

        fn files(&self) -> String {
            fs::create_dir(self.root.join("docs")).unwrap();
            fs::write(self.root.join("SPEC.md"), b"synthetic specification\n").unwrap();
            fs::write(self.root.join("docs/guide.md"), b"first\r\n\r\nlast\n").unwrap();
            fs::write(self.root.join("docs/empty.md"), b"").unwrap();
            fs::write(self.root.join("docs/binary.dat"), b"a\x00b\n").unwrap();
            fs::write(
                self.root.join("docs/unapproved.md"),
                b"unapproved fixture\n",
            )
            .unwrap();
            fs::write(self.root.join(".env"), b"synthetic forbidden fixture\n").unwrap();
            symlink("docs/guide.md", self.root.join("sym.md")).unwrap();
            symlink("docs", self.root.join("link-dir")).unwrap();
            self.git(&["add", "."]);
            self.git(&["commit", "-qm", "initial fixture"]);
            self.git(&["rev-parse", "HEAD"])
        }

        fn pin(&self, revision: Revision<'_>) -> Result<RepoSnapshot, SnapshotError> {
            RepoSnapshot::pin(
                &self.root,
                revision,
                ReadPolicy {
                    spec_path: "SPEC.md",
                    citation_paths: &[
                        "docs/guide.md",
                        "docs/empty.md",
                        "docs/binary.dat",
                        "docs/new.md",
                        "docs",
                        "sym.md",
                        "link-dir/guide.md",
                        "module/inner.md",
                        "module",
                        "big.md",
                    ],
                },
            )
        }
    }

    #[test]
    fn pinned_commit_ignores_worktree_and_later_head() {
        let repo = Fixture::new();
        let oid = repo.files();
        let snapshot = repo.pin(Revision::Head).unwrap();
        assert_eq!(snapshot.commit(), oid);
        assert!(
            !format!("{:?}", snapshot.read_spec().unwrap()).contains("synthetic specification")
        );
        fs::write(repo.root.join("SPEC.md"), b"later tracked spec\n").unwrap();
        repo.git(&["commit", "-qam", "advance HEAD"]);
        fs::remove_file(repo.root.join("SPEC.md")).unwrap();
        symlink(".env", repo.root.join("SPEC.md")).unwrap();
        fs::write(repo.root.join("docs/new.md"), b"untracked\n").unwrap();
        assert_eq!(
            snapshot.read_spec().unwrap().text,
            "synthetic specification\n"
        );
        assert_eq!(
            repo.pin(Revision::Commit(&oid.to_ascii_uppercase()))
                .unwrap()
                .commit(),
            oid
        );
        let lines = Some(LineRange { start: 1, end: 3 });
        let evidence = snapshot.validate_citation("docs/guide.md", lines).unwrap();
        assert_eq!(
            evidence.to_string(),
            format!("git:{oid}:docs/guide.md#L1-L3")
        );
        assert_eq!(
            evidence,
            snapshot.validate_citation("docs/guide.md", lines).unwrap()
        );
        assert_eq!(
            snapshot.validate_citation("docs/new.md", None),
            Err(UntrackedPath)
        );
        assert!(
            fs::symlink_metadata(repo.root.join("SPEC.md"))
                .unwrap()
                .is_symlink()
        );
    }

    #[test]
    fn packed_clone_and_refs_use_read_only_descriptors_not_target_config() {
        let mut repo = Fixture::new();
        let oid = repo.files();
        repo.git(&["repack", "-adq"]);
        let clone = repo.root.with_file_name("packed-clone");
        repo.git(&[
            "clone",
            "--local",
            "--no-checkout",
            "--quiet",
            "--template=",
            ".",
            clone.to_str().unwrap(),
        ]);
        repo.root = clone;
        repo.git(&["pack-refs", "--all"]);
        let packdir = repo.root.join(".git/objects/pack");
        assert!(
            !repo
                .root
                .join(format!(".git/objects/{}/{}", &oid[..2], &oid[2..]))
                .exists()
        );
        assert!(!repo.root.join(".git/refs/heads/main").exists());
        // An invalid target-local config cannot influence the private Git view.
        fs::write(repo.root.join(".git/config"), b"!invalid config fixture\n").unwrap();
        let snapshot = repo.pin(Revision::Head).unwrap();
        assert_eq!(snapshot.commit(), oid);
        for entry in fs::read_dir(&packdir).unwrap() {
            let path = entry.unwrap().path();
            let saved = path.with_extension(format!(
                "{}.saved",
                path.extension().unwrap().to_str().unwrap()
            ));
            fs::rename(&path, &saved).unwrap();
            symlink(&saved, &path).unwrap();
        }
        // Already-open descriptors still read the old inodes, not these symlinks.
        assert_eq!(
            snapshot.read_spec().unwrap().text,
            "synthetic specification\n"
        );
        assert!(
            snapshot
                .validate_citation("docs/guide.md", Some(LineRange { start: 2, end: 2 }))
                .is_ok()
        );
        assert!(matches!(
            repo.pin(Revision::Head),
            Err(UnsupportedRepository)
        ));
    }

    #[test]
    fn denies_secrets_links_gitlinks_and_invalid_citations() {
        let repo = Fixture::new();
        let oid = repo.files();
        let cache = format!("160000,{oid},module");
        repo.git(&["update-index", "--add", "--cacheinfo", &cache]);
        repo.git(&["commit", "-qm", "add gitlink without submodule checkout"]);
        let snapshot = repo.pin(Revision::Head).unwrap();
        assert_eq!(snapshot.validate_citation(".env", None), Err(DeniedPath));
        assert_eq!(
            snapshot.validate_citation("docs/unapproved.md", None),
            Err(DeniedPath)
        );
        for path in [
            "",
            "../SPEC.md",
            "docs/../SPEC.md",
            "/SPEC.md",
            "docs//guide.md",
            "docs/guide.md#L1",
            "docs\\guide.md",
        ] {
            assert_eq!(snapshot.validate_citation(path, None), Err(InvalidPath));
        }
        for path in [
            "sym.md",
            "link-dir/guide.md",
            "docs",
            "module",
            "module/inner.md",
        ] {
            assert_eq!(
                snapshot.validate_citation(path, None),
                Err(UnsupportedEntry)
            );
        }
        for (start, end) in [(0, 1), (2, 1), (1, 4)] {
            assert_eq!(
                snapshot.validate_citation("docs/guide.md", Some(LineRange { start, end })),
                Err(InvalidRange)
            );
        }
        let line = Some(LineRange { start: 1, end: 1 });
        assert_eq!(
            snapshot.validate_citation("docs/empty.md", line),
            Err(InvalidRange)
        );
        assert_eq!(
            snapshot.validate_citation("docs/binary.dat", line),
            Err(UnsupportedText)
        );
        assert!(snapshot.validate_citation("docs/binary.dat", None).is_ok());
        assert!(matches!(
            RepoSnapshot::pin(
                &repo.root,
                Revision::Head,
                ReadPolicy {
                    spec_path: ".env",
                    citation_paths: &[]
                }
            ),
            Err(DeniedPath)
        ));
    }

    #[test]
    fn does_not_follow_root_or_git_metadata_symlinks_or_alternates() {
        let repo = Fixture::new();
        let oid = repo.files();
        let alias = repo.root.with_file_name("alias");
        symlink(&repo.root, &alias).unwrap();
        assert!(matches!(
            RepoSnapshot::pin(
                &alias,
                Revision::Head,
                ReadPolicy {
                    spec_path: "SPEC.md",
                    citation_paths: &[]
                }
            ),
            Err(UnsupportedRepository)
        ));
        let alternates = repo.root.join(".git/objects/info/alternates");
        fs::write(&alternates, b"/unused-synthetic-fixture\n").unwrap();
        assert!(matches!(
            repo.pin(Revision::Head),
            Err(UnsupportedRepository)
        ));
        fs::remove_file(&alternates).unwrap();
        let commit = repo
            .root
            .join(format!(".git/objects/{}/{}", &oid[..2], &oid[2..]));
        let saved = commit.with_extension("saved");
        fs::rename(&commit, &saved).unwrap();
        symlink(&saved, &commit).unwrap();
        assert!(matches!(
            repo.pin(Revision::Commit(&oid)),
            Err(UnsupportedRepository)
        ));
        fs::remove_file(&commit).unwrap();
        assert!(matches!(
            repo.pin(Revision::Commit(&oid)),
            Err(CommitUnavailable)
        ));
    }

    #[test]
    fn sha256_packed_snapshot() {
        let repo = Fixture::with_format("--object-format=sha256");
        let oid = repo.files();
        assert_eq!(oid.len(), 64);
        repo.git(&["repack", "-adq"]);
        let snapshot = repo.pin(Revision::Commit(&oid)).unwrap();
        assert_eq!(snapshot.read_spec().unwrap().evidence.commit(), oid);
    }

    #[test]
    fn rejects_oversized_pack_without_copying_it() {
        let repo = Fixture::new();
        let oid = repo.files();
        let pack = repo
            .root
            .join(".git/objects/pack")
            .join(format!("pack-{oid}.pack"));
        fs::File::create(pack)
            .unwrap()
            .set_len(128 * 1024 * 1024 + 1)
            .unwrap();
        assert!(matches!(repo.pin(Revision::Head), Err(LimitExceeded)));
    }

    #[test]
    fn bounds_blobs_and_requires_a_real_commit() {
        let repo = Fixture::new();
        repo.files();
        fs::write(repo.root.join("big.md"), vec![b'a'; 256 * 1024 + 1]).unwrap();
        repo.git(&["add", "big.md"]);
        repo.git(&["commit", "-qm", "large fixture"]);
        let snapshot = repo.pin(Revision::Head).unwrap();
        assert!(snapshot.validate_citation("big.md", None).is_ok());
        assert_eq!(
            snapshot.validate_citation("big.md", Some(LineRange { start: 1, end: 1 })),
            Err(LimitExceeded)
        );
        let blob = repo.git(&["rev-parse", "HEAD:SPEC.md"]);
        assert!(matches!(
            repo.pin(Revision::Commit(&blob)),
            Err(InvalidObject)
        ));
        assert!(matches!(
            repo.pin(Revision::Commit("HEAD~1")),
            Err(UnsupportedRevision)
        ));
        assert!(matches!(
            repo.pin(Revision::Commit(&"0".repeat(40))),
            Err(CommitUnavailable)
        ));
    }
}
