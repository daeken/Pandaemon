//! Offline lexical suggestions, not a coverage or verification assessment.
//! The caller independently approves exact public, non-secret paths. Never
//! derive approval from a spec or repository text. No text or matched tokens
//! are returned. Reviewers must inspect the pinned citation before using it.

use crate::repo_snapshot::{EvidenceRef, RepoSnapshot, SnapshotError};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

pub const MAX_PATHS: usize = 32;
pub const MAX_REQUIREMENTS: usize = 256;
pub const MAX_REQUIREMENT_BYTES: usize = 4096;
pub const MAX_TOTAL_TEXT_BYTES: usize = 1024 * 1024;
pub const MAX_CANDIDATES_PER_REQUIREMENT: usize = 6;
const MAX_IDENTIFIER_BYTES: usize = 256;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CandidateEvidence {
    pub citation: EvidenceRef,
    pub reason: MatchReason,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum MatchReason {
    QuotedIdentifier,
    DistinctivePhrase,
}

impl fmt::Display for MatchReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::QuotedIdentifier => "Whole compound identifier matches a backticked identifier in the requirement; review its role.",
            Self::DistinctivePhrase => "Three consecutive distinctive requirement words appear within one compound identifier; review the context.",
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiscoveryError {
    LimitExceeded,
    Snapshot(SnapshotError),
}

impl fmt::Display for DiscoveryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LimitExceeded => f.write_str("spec discovery input limit exceeded"),
            Self::Snapshot(err) => write!(f, "spec discovery: {err}"),
        }
    }
}

impl std::error::Error for DiscoveryError {}

/// Return suggestions in requirement input order. An empty list means Unknown.
/// Pass requirement prose, not its code examples or reviewed observations.
/// Paths must be exact entries in the pinned snapshot's citation allowlist and
/// must not be the spec itself. Any read failure returns no partial results.
/// Suggestions are ordered by reason (whole identifier first), path, and line.
/// At most one suggestion per requirement per line, and at most six per
/// requirement. Rerun for a new pin; never carry an old line into a new commit.
///
/// Recognizes ASCII snake_case and camelCase identifiers. Best-effort skipping
/// of common comments and simple same-line quotes is not language parsing.
/// Dead code, imports, fixture text and unrecognized syntax can still match;
/// implemented behavior that uses different wording can be missed entirely.
pub fn discover(
    snapshot: &RepoSnapshot,
    approved_paths: &[&str],
    requirements: &[&str],
) -> Result<Vec<Vec<CandidateEvidence>>, DiscoveryError> {
    if approved_paths.len() > MAX_PATHS
        || requirements.len() > MAX_REQUIREMENTS
        || requirements
            .iter()
            .any(|text| text.len() > MAX_REQUIREMENT_BYTES)
    {
        return Err(DiscoveryError::LimitExceeded);
    }
    let paths: Vec<_> = approved_paths
        .iter()
        .copied()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut index = Index::default();
    for (i, req) in requirements.iter().enumerate() {
        index.add(i, req);
    }
    // Retain the top six of each reason; one exact hit must be able to
    // displace an earlier phrase hit once all paths have been visited.
    let mut ranked = vec![[Vec::new(), Vec::new()]; requirements.len()];
    snapshot
        .visit_citation_text(&paths, MAX_TOTAL_TEXT_BYTES, |file| {
            index.scan(file.text, |line, hits| {
                for (&i, &reason) in hits {
                    let bucket = &mut ranked[i][match reason {
                        MatchReason::QuotedIdentifier => 0,
                        MatchReason::DistinctivePhrase => 1,
                    }];
                    if bucket.len() < MAX_CANDIDATES_PER_REQUIREMENT {
                        // scan and cite_line use the same LF-delimited pinned blob.
                        let citation = file.cite_line(line).expect("line from this blob");
                        bucket.push(CandidateEvidence { citation, reason });
                    }
                }
            });
        })
        .map_err(DiscoveryError::Snapshot)?;
    Ok(ranked
        .into_iter()
        .map(|[mut exact, phrase]| {
            exact.extend(
                phrase
                    .into_iter()
                    .take(MAX_CANDIDATES_PER_REQUIREMENT - exact.len()),
            );
            exact
        })
        .collect())
}

#[derive(Default)]
struct Index {
    exact: BTreeMap<String, Vec<usize>>,
    phrase: BTreeMap<String, Vec<usize>>,
}

type LineHits = BTreeMap<usize, MatchReason>;

impl Index {
    fn add(&mut self, requirement: usize, text: &str) {
        let mut segments = text.split('`').peekable();
        while let Some(prose) = segments.next() {
            // Do not bridge clause boundaries or broaden a quoted identifier
            // into a partial phrase match in a differently named identifier.
            for clause in prose.split(['\n', '.', ',', ';', '!', '?', ':']) {
                let terms: Vec<_> = clause
                    .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .flat_map(words)
                    .map(str::to_ascii_lowercase)
                    .collect();
                for window in terms.windows(3).filter(|w| distinctive_triple(w)) {
                    Self::store(&mut self.phrase, window.join(" "), requirement);
                }
            }
            let Some(quoted) = segments.next() else { break };
            if segments.peek().is_some()
                && is_identifier(quoted)
                && words(quoted)
                    .map(str::to_ascii_lowercase)
                    .filter(|w| distinctive(w))
                    .count()
                    >= 2
            {
                Self::store(&mut self.exact, quoted.to_owned(), requirement);
            }
        }
    }

    fn store(index: &mut BTreeMap<String, Vec<usize>>, anchor: String, requirement: usize) {
        let list = index.entry(anchor).or_default();
        if list.last() != Some(&requirement) {
            list.push(requirement);
        }
    }

    fn scan(&self, text: &str, mut visit: impl FnMut(u32, &LineHits)) {
        if self.exact.is_empty() && self.phrase.is_empty() {
            return;
        }
        let mut block_depth = 0;
        let mut hits = LineHits::new();
        for (n, line) in text.split_terminator('\n').enumerate() {
            scan_identifiers(line, &mut block_depth, |identifier| {
                if let Some(reqs) = self.exact.get(identifier) {
                    for &i in reqs {
                        hits.insert(i, MatchReason::QuotedIdentifier);
                    }
                }
                let normalized: Vec<_> = words(identifier).map(str::to_ascii_lowercase).collect();
                for triple in normalized.windows(3).filter(|w| distinctive_triple(w)) {
                    if let Some(reqs) = self.phrase.get(&triple.join(" ")) {
                        for &i in reqs {
                            hits.entry(i).or_insert(MatchReason::DistinctivePhrase);
                        }
                    }
                }
            });
            if !hits.is_empty() {
                visit(n as u32 + 1, &hits);
                hits.clear();
            }
        }
    }
}

fn is_identifier(text: &str) -> bool {
    text.len() <= MAX_IDENTIFIER_BYTES
        && text
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        && text.bytes().all(identifier_byte)
}

fn identifier_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

// Input pieces are ASCII. Split acronyms at the transition to a new word:
// parseHTTPHeaders -> parse, HTTP, Headers.
fn words(identifier: &str) -> impl Iterator<Item = &str> {
    identifier
        .split('_')
        .filter(|word| !word.is_empty())
        .flat_map(|mut rest| {
            std::iter::from_fn(move || {
                if rest.is_empty() {
                    return None;
                }
                let b = rest.as_bytes();
                let end = (1..b.len())
                    .find(|&i| {
                        b[i].is_ascii_uppercase()
                            && (!b[i - 1].is_ascii_uppercase()
                                || b.get(i + 1).is_some_and(u8::is_ascii_lowercase))
                    })
                    .unwrap_or(b.len());
                let (word, next) = rest.split_at(end);
                rest = next;
                Some(word)
            })
        })
}

fn distinctive_triple(words: &[String]) -> bool {
    words[0] != words[1]
        && words[0] != words[2]
        && words[1] != words[2]
        && words.iter().all(|word| distinctive(word))
}

fn distinctive(word: &str) -> bool {
    word.len() >= 3
        && word.bytes().any(|b| b.is_ascii_alphabetic())
        && !matches!(
            word,
            "all"
                | "and"
                | "are"
                | "can"
                | "each"
                | "for"
                | "from"
                | "has"
                | "have"
                | "implemented"
                | "implementation"
                | "must"
                | "new"
                | "not"
                | "only"
                | "out"
                | "should"
                | "shall"
                | "test"
                | "tests"
                | "that"
                | "the"
                | "then"
                | "this"
                | "use"
                | "using"
                | "when"
                | "which"
                | "will"
                | "with"
                | "without"
                | "work"
                | "works"
        )
}

fn scan_identifiers(line: &str, block_depth: &mut usize, mut visit: impl FnMut(&str)) {
    let bytes = line.as_bytes();
    let mut pos = 0;
    while pos < bytes.len() {
        let tail = &bytes[pos..];
        if tail.starts_with(b"/*") {
            *block_depth += 1;
            pos += 2;
        } else if *block_depth != 0 {
            if tail.starts_with(b"*/") {
                *block_depth -= 1;
                pos += 2;
            } else {
                pos += 1;
            }
        } else if tail.starts_with(b"//") || bytes[pos] == b'#' {
            break;
        } else if matches!(bytes[pos], b'\'' | b'"' | b'`') {
            let quote = bytes[pos];
            pos += 1;
            while pos < bytes.len() {
                let byte = bytes[pos];
                pos += 1;
                if byte == quote {
                    break;
                }
                if byte == b'\\' && pos < bytes.len() {
                    pos += 1;
                }
            }
        } else if identifier_byte(bytes[pos]) {
            let start = pos;
            while pos < bytes.len() && identifier_byte(bytes[pos]) {
                pos += 1;
            }
            // Do not mistake the ASCII suffix/prefix of a Unicode identifier
            // for a separate identifier. This also skips adjacent Unicode punctuation.
            if (start > 0 && !bytes[start - 1].is_ascii())
                || bytes.get(pos).is_some_and(|b| !b.is_ascii())
            {
                continue;
            }
            let token = &line[start..pos];
            if is_identifier(token)
                && (token.contains('_') || token.bytes().any(|b| b.is_ascii_uppercase()))
            {
                visit(token);
            }
        } else {
            pos += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_whole_identifiers_not_generic_words_prose_comments_or_strings() {
        let mut index = Index::default();
        index.add(
            0,
            "Validate webhook signatures before processing deliveries.",
        );
        index.add(1, "Retry with `refresh_token`.");
        index.add(2, "Work with the new implementation.");
        index.add(3, "Broken markup `refresh_token");
        index.add(4, "Validate webhook, signatures.");
        index.add(5, "Call `validate_webhook_signatures`.");
        let code = concat!(
            "// TODO validate_webhook_signatures\r\n",
            "/* ticket:\n",
            "fn validateWebhookSignatures() {}\n",
            "*/\n",
            "const TODO: &str = \"validate_webhook_signatures\";\n",
            "fn invalidate_webhook_signatures() {}\n",
            "fn validateWebhookSignature() {}\n",
            "fn validate_signatures_webhook() {}\n",
            "validate webhook signatures\n",
            "let _ = (validate, webhook, signatures);\n",
            "fn refresh_token_cache() {}\n",
            "fn work_with_the_new_implementation() {}\n",
            "fn validateWebhookSignatures() { validate_webhook_signatures(request); }\n",
            "fn refresh_token() {} // validate_webhook_signatures\n",
            "def test_validate_webhook_signatures_rejects_tampering(): pass\n",
            "fn vérifierrefresh_token() {}",
        );
        let mut hits = Vec::new();
        index.scan(code, |line, reasons| hits.push((line, reasons.clone())));
        assert_eq!(
            hits,
            [
                (
                    13,
                    BTreeMap::from([
                        (0, MatchReason::DistinctivePhrase),
                        (5, MatchReason::QuotedIdentifier)
                    ])
                ),
                (14, BTreeMap::from([(1, MatchReason::QuotedIdentifier)])),
                (15, BTreeMap::from([(0, MatchReason::DistinctivePhrase)])),
            ]
        );
    }

    #[cfg(target_os = "macos")]
    mod pinned {
        use super::*;
        use crate::repo_snapshot::{LineRange, ReadPolicy, Revision};
        use std::{fs, path::PathBuf, process::Command};

        struct Fixture {
            _dir: tempfile::TempDir,
            root: PathBuf,
        }

        impl Fixture {
            fn new() -> Self {
                let dir = tempfile::tempdir().unwrap();
                let root = fs::canonicalize(dir.path()).unwrap();
                let repo = Self { _dir: dir, root };
                repo.git(&["init", "-q", "--template="]);
                repo.write("SPEC.md", "validate_webhook_signatures\n");
                repo
            }

            fn git(&self, args: &[&str]) {
                let status = Command::new("/usr/bin/git")
                    .current_dir(&self.root)
                    .env_clear()
                    .env("HOME", &self.root)
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .env("GIT_ALLOW_PROTOCOL", "")
                    .args([
                        "-c",
                        "user.name=Fixture",
                        "-c",
                        "user.email=fixture@example.invalid",
                    ])
                    .args(args)
                    .status()
                    .unwrap();
                assert!(status.success());
            }

            fn write(&self, path: &str, text: &str) {
                let file = self.root.join(path);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, text).unwrap();
            }

            fn commit(&self) {
                self.git(&["add", "-A"]);
                self.git(&["commit", "-qm", "synthetic fixture"]);
            }

            fn pin(&self, citation_paths: &[&str]) -> RepoSnapshot {
                RepoSnapshot::pin(
                    &self.root,
                    Revision::Head,
                    ReadPolicy {
                        spec_path: "SPEC.md",
                        citation_paths,
                    },
                )
                .unwrap()
            }
        }

        const PROSE: &str = "Validate webhook signatures before delivery.";
        const SRC: &str = "src/webhooks.rs";
        const TEST: &str = "tests/webhooks.rs";

        #[test]
        fn returns_ranked_bounded_commit_line_locations_and_no_snippets() {
            let repo = Fixture::new();
            repo.write(SRC, &"validate_webhook_signatures();\r\n".repeat(10));
            repo.write(
                TEST,
                "// fixture\nfn test_validate_webhook_signatures() {}\n",
            );
            repo.commit();
            let snap = repo.pin(&[SRC, TEST]);
            let reqs = [
                "Validate webhook signatures using `test_validate_webhook_signatures`.",
                "Record durable audit receipts.",
            ];
            let hits = discover(&snap, &[TEST, SRC, TEST], &reqs).unwrap();
            assert_eq!(hits, discover(&snap, &[SRC, TEST], &reqs).unwrap());
            assert_eq!(hits[0].len(), MAX_CANDIDATES_PER_REQUIREMENT);
            assert!(hits[1].is_empty());
            let first = &hits[0][0];
            assert_eq!(first.reason, MatchReason::QuotedIdentifier);
            assert_eq!(first.citation.path(), TEST);
            assert_eq!(first.citation.lines(), Some(LineRange { start: 2, end: 2 }));
            for (i, hit) in hits[0][1..].iter().enumerate() {
                let line = i as u32 + 1;
                assert_eq!(hit.citation.path(), SRC);
                assert_eq!(
                    hit.citation.lines(),
                    Some(LineRange {
                        start: line,
                        end: line
                    })
                );
            }
            for hit in &hits[0] {
                assert_eq!(hit.citation.commit(), snap.commit());
                assert_eq!(
                    snap.validate_citation(hit.citation.path(), hit.citation.lines())
                        .unwrap(),
                    hit.citation
                );
            }
            assert!(!format!("{hits:?}").contains("validate_webhook_signatures"));
        }

        #[test]
        fn preflights_exact_approval_and_never_reads_checkout_or_unrequested_paths() {
            let repo = Fixture::new();
            repo.write(SRC, "fn other() {}\n");
            repo.write(TEST, "fn test_validate_webhook_signatures() {}\n");
            repo.write("unchecked.rs", "fn validate_webhook_signatures() {}\n");
            repo.commit();
            repo.write(SRC, "fn validate_webhook_signatures() {}\n");
            repo.write("0-missing.rs", "fn validate_webhook_signatures() {}\n");
            let snap = repo.pin(&[SRC, TEST, "SPEC.md", "0-missing.rs"]);
            assert!(discover(&snap, &[SRC], &[PROSE]).unwrap()[0].is_empty());
            for denied in ["unchecked.rs", "SPEC.md"] {
                // Missing sorts first; DeniedPath proves approval happens before reading it.
                assert_eq!(
                    discover(&snap, &["0-missing.rs", denied], &[PROSE]),
                    Err(DiscoveryError::Snapshot(SnapshotError::DeniedPath))
                );
            }
            assert_eq!(
                discover(&snap, &["../webhooks.rs"], &[PROSE]),
                Err(DiscoveryError::Snapshot(SnapshotError::InvalidPath))
            );
            assert_eq!(
                discover(&snap, &[SRC, "0-missing.rs"], &[PROSE]),
                Err(DiscoveryError::Snapshot(SnapshotError::UntrackedPath))
            );
        }

        #[test]
        fn packed_pin_keeps_old_refs_after_head_moves_and_new_scan_does_not_reuse_them() {
            let repo = Fixture::new();
            repo.write(SRC, "fn validate_webhook_signatures() {}\n");
            repo.write(TEST, "fn test_validate_webhook_signatures() {}\n");
            repo.commit();
            repo.git(&["gc", "--prune=now"]);
            let old = repo.pin(&[SRC, TEST]);
            let before = discover(&old, &[SRC, TEST], &[PROSE]).unwrap();
            assert_eq!(before[0].len(), 2);
            repo.write(
                SRC,
                "fn unrelated() {}\n\nfn validate_webhook_signatures() {}\n",
            );
            repo.write(TEST, "fn test_other() {}\n");
            repo.commit();
            let new = repo.pin(&[SRC, TEST]);
            assert_eq!(discover(&old, &[SRC, TEST], &[PROSE]).unwrap(), before);
            let after = discover(&new, &[SRC, TEST], &[PROSE]).unwrap();
            assert_eq!(after[0].len(), 1);
            let hit = &after[0][0].citation;
            assert_eq!(hit.commit(), new.commit());
            assert_ne!(hit.commit(), before[0][0].citation.commit());
            assert_eq!(hit.lines(), Some(LineRange { start: 3, end: 3 }));
        }

        #[test]
        fn rejects_oversized_requests_and_aggregate_text_without_partial_results() {
            let repo = Fixture::new();
            let paths = ["a.rs", "b.rs", "c.rs", "d.rs", "e.rs"];
            for path in paths {
                repo.write(path, &"x".repeat(MAX_TOTAL_TEXT_BYTES / 4));
            }
            repo.commit();
            let snap = repo.pin(&paths);
            assert_eq!(
                discover(&snap, &["a.rs"; MAX_PATHS + 1], &[PROSE]),
                Err(DiscoveryError::LimitExceeded)
            );
            assert_eq!(
                discover(&snap, &paths, &[PROSE; MAX_REQUIREMENTS + 1]),
                Err(DiscoveryError::LimitExceeded)
            );
            assert_eq!(
                discover(&snap, &paths, &[&"a".repeat(MAX_REQUIREMENT_BYTES + 1)]),
                Err(DiscoveryError::LimitExceeded)
            );
            assert!(discover(&snap, &paths[..4], &[PROSE]).unwrap()[0].is_empty());
            assert_eq!(
                discover(&snap, &paths, &[PROSE]),
                Err(DiscoveryError::Snapshot(SnapshotError::LimitExceeded))
            );
        }
    }
}
