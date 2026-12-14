//! Review-only Markdown import. This is a bounded outline extractor, not a
//! CommonMark renderer or a semantic requirements classifier.
//!
//! ATX and single-line Setext headings define scopes. Lists define individual
//! requirements (a list item with structural children becomes a scope). Under
//! an item, indented numbered or task-list entries are checks in source order;
//! under a heading named `Checks`, `Acceptance Checks` or `Acceptance Criteria`
//! all immediate list entries are checks. An anchor-like suffix on an entry
//! makes it a requirement candidate, not a check. Checkbox marks never imply completion.
//! Prose and fenced code are preserved as context, including before the first
//! heading. Tabs, lazy continuations, blockquotes, and HTML are not interpreted
//! as container syntax. Only a trailing `{#id}` on a heading or requirement
//! declaration claims identity; no slugs or positional cross-revision matching.

use anyhow::{Result, anyhow, ensure};
use panda_board::CardContent;
use panda_board::spec_proposal::{NodeKind, RequirementId, SpecFields, SpecRef, SpecSnapshot};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_SOURCE_BYTES: usize = 1024 * 1024;
pub const MAX_SOURCE_LINES: usize = 20_000;
pub const MAX_CANDIDATES: usize = 4_096;
const MAX_SOURCE_ID_BYTES: usize = 4_096;

/// One-based inclusive coordinates in the exact source bytes (LF or CRLF).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineSpan {
    pub start: usize,
    pub end: usize,
}

impl LineSpan {
    fn at(line: usize) -> Self {
        Self {
            start: line,
            end: line,
        }
    }
}

/// A handle within one exact outline. Never use it as a requirement or card ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct CandidateId(pub usize);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Identity {
    Explicit(RequirementId),
    Unanchored,
    DuplicateAnchor(RequirementId),
    InvalidAnchor(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
    Context,
    Fence { closed: bool },
    Check,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub kind: BlockKind,
    pub span: LineSpan,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub id: CandidateId,
    pub parent: Option<CandidateId>,
    pub kind: NodeKind,
    pub title: String,
    pub identity: Identity,
    /// Heading or list-marker lines, or first line of the synthetic preamble.
    pub declaration: LineSpan,
    /// Directly owned context, fences, and checks in source order. Child
    /// declarations and blocks live on their own candidates.
    pub blocks: Vec<Block>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownOutline {
    reference: SpecRef,
    text: String,
    offsets: Vec<usize>,
    candidates: Vec<Candidate>,
}

/// An operator's choices for this specific source and byte revision. This
/// resolves IDs for proposal generation; it does not approve an import, bind
/// any board cards, or write anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevisionMapping {
    pub spec: SpecRef,
    pub ids: BTreeMap<CandidateId, RequirementId>,
}

impl MarkdownOutline {
    pub fn reference(&self) -> &SpecRef {
        &self.reference
    }

    /// In declaration order; parents precede children.
    pub fn candidates(&self) -> &[Candidate] {
        &self.candidates
    }

    /// Original text for the given span, including original line endings.
    pub fn raw(&self, span: LineSpan) -> Option<&str> {
        if span.start == 0 || span.start > span.end {
            return None;
        }
        self.text
            .get(*self.offsets.get(span.start - 1)?..*self.offsets.get(span.end)?)
    }

    /// Resolve every candidate for review, or fail closed. A partial snapshot
    /// could make existing requirements look removed, so none is emitted.
    pub fn snapshot(&self, mapping: &RevisionMapping) -> Result<SpecSnapshot> {
        ensure!(
            mapping.spec == self.reference,
            "operator mapping is for a different spec source or revision"
        );
        for key in mapping.ids.keys() {
            let node = self
                .candidates
                .get(key.0)
                .ok_or_else(|| anyhow!("unknown Markdown candidate {}", key.0))?;
            ensure!(
                !matches!(node.identity, Identity::Explicit(_)),
                "cannot override explicit anchor on line {}",
                node.declaration.start
            );
        }
        let mut ids = Vec::with_capacity(self.candidates.len());
        let mut seen = BTreeSet::new();
        for node in &self.candidates {
            let id = match &node.identity {
                Identity::Explicit(id) => id,
                reason => mapping.ids.get(&node.id).ok_or_else(|| {
                    anyhow!(
                        "operator mapping required on line {}: {reason:?}",
                        node.declaration.start
                    )
                })?,
            };
            ensure!(
                !id.0.trim().is_empty(),
                "empty operator ID on line {}",
                node.declaration.start
            );
            ensure!(
                seen.insert(id),
                "duplicate resolved requirement ID {:?} on line {}",
                id.0,
                node.declaration.start
            );
            ids.push(id);
        }
        let requirements = self
            .candidates
            .iter()
            .map(|node| {
                let mut description = Vec::new();
                let mut acceptance_checks = Vec::new();
                for block in &node.blocks {
                    let raw = self.raw(block.span).expect("parser-owned span");
                    if block.kind == BlockKind::Check {
                        let (marker, continuation) = raw.split_once('\n').unwrap_or((raw, ""));
                        let item = list_item(marker.trim_end_matches('\r'))
                            .expect("parser-owned check marker");
                        let title = checkbox(item.body).unwrap_or(item.body).trim();
                        let title = if title.is_empty() { item.body } else { title };
                        let mut text = title.to_string();
                        if !continuation.trim().is_empty() {
                            text.push('\n');
                            text.push_str(continuation.trim_end());
                        }
                        acceptance_checks.push(text);
                    } else if !raw.trim().is_empty() {
                        description.push(raw.trim_end_matches(['\r', '\n']));
                    }
                }
                (
                    (*ids[node.id.0]).clone(),
                    SpecFields {
                        kind: node.kind,
                        parent: node.parent.map(|id| (*ids[id.0]).clone()),
                        title: node.title.clone(),
                        content: CardContent {
                            description: description.join("\n\n"),
                            acceptance_checks,
                        },
                    },
                )
            })
            .collect();
        Ok(SpecSnapshot {
            reference: self.reference.clone(),
            requirements,
        })
    }
}

/// Parse supplied UTF-8 bytes without I/O. `source` is a caller-chosen stable
/// identity, not a path to open. The digest covers every byte, including BOM,
/// line endings and whitespace. Reject limits rather than truncating input.
pub fn parse(source: &str, bytes: &[u8]) -> Result<MarkdownOutline> {
    ensure!(
        source.len() <= MAX_SOURCE_ID_BYTES && !source.trim().is_empty(),
        "invalid Markdown source identity"
    );
    ensure!(
        bytes.len() <= MAX_SOURCE_BYTES,
        "Markdown exceeds {MAX_SOURCE_BYTES} bytes"
    );
    let text = std::str::from_utf8(bytes)?;
    let mut offsets = vec![0];
    let mut lines = Vec::new();
    for (index, raw) in text.split_inclusive('\n').enumerate() {
        ensure!(
            index < MAX_SOURCE_LINES,
            "Markdown exceeds {MAX_SOURCE_LINES} lines"
        );
        offsets.push(offsets[index] + raw.len());
        let line = raw.strip_suffix('\n').unwrap_or(raw);
        let line = line.strip_suffix('\r').unwrap_or(line);
        lines.push(if index == 0 {
            line.strip_prefix('\u{feff}').unwrap_or(line)
        } else {
            line
        });
    }
    let candidates = extract(&lines)?;
    Ok(MarkdownOutline {
        reference: SpecRef {
            source: source.to_owned(),
            digest: hex::encode(Sha256::digest(bytes)),
        },
        text: text.to_owned(),
        offsets,
        candidates,
    })
}

struct Item<'a> {
    ordered: bool,
    body: &'a str,
    body_indent: usize,
}

fn indent(line: &str) -> usize {
    line.bytes().take_while(|&b| b == b' ').count()
}

fn list_item(line: &str) -> Option<Item<'_>> {
    let left = indent(line);
    let line = &line[left..];
    let bytes = line.as_bytes();
    let (ordered, marker) = match *bytes.first()? {
        b'-' | b'+' | b'*' => (false, 1),
        b'0'..=b'9' => {
            let digits = bytes
                .iter()
                .take(10)
                .take_while(|b| b.is_ascii_digit())
                .count();
            if digits > 9 || !matches!(bytes.get(digits), Some(b'.' | b')')) {
                return None;
            }
            (true, digits + 1)
        }
        _ => return None,
    };
    let tail = &line[marker..];
    let spaces = indent(tail);
    if spaces == 0 || tail.trim().is_empty() || (!ordered && thematic_break(line)) {
        return None;
    }
    Some(Item {
        ordered,
        body: &tail[spaces..],
        body_indent: left + marker + spaces,
    })
}

fn thematic_break(line: &str) -> bool {
    let marker = line.as_bytes()[0];
    matches!(marker, b'-' | b'*' | b'_')
        && line.bytes().all(|b| b == marker || b == b' ' || b == b'\t')
        && line.bytes().filter(|&b| b == marker).count() >= 3
}

fn checkbox(body: &str) -> Option<&str> {
    let rest = body
        .strip_prefix("[ ]")
        .or_else(|| body.strip_prefix("[x]"))
        .or_else(|| body.strip_prefix("[X]"))?;
    (rest.is_empty() || rest.starts_with([' ', '\t'])).then(|| rest.trim_start())
}

fn atx(line: &str) -> Option<(usize, &str)> {
    let line = line.trim_start_matches(' ');
    let level = line.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&level) {
        return None;
    }
    let rest = &line[level..];
    if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
        return None;
    }
    let rest = rest.trim_end();
    let core = rest.trim_end_matches('#');
    let body = if core != rest && core.ends_with([' ', '\t']) {
        core
    } else {
        rest
    };
    Some((level, body.trim()))
}

fn setext(line: &str) -> Option<usize> {
    if indent(line) > 3 {
        return None;
    }
    let line = line.trim_matches([' ', '\t']);
    let first = *line.as_bytes().first()?;
    let level = match first {
        b'=' => 1,
        b'-' => 2,
        _ => return None,
    };
    line.bytes().all(|b| b == first).then_some(level)
}

fn anchor(text: &str) -> (&str, Identity) {
    let text = text.trim();
    let Some(start) = text.rfind("{#") else {
        return (text, Identity::Unanchored);
    };
    let (title, suffix) = text.split_at(start);
    if !title.is_empty() && !title.ends_with([' ', '\t']) {
        return (text, Identity::Unanchored);
    }
    // Anchor-like text embedded in a sentence is literal, not a declaration.
    if let Some((_, tail)) = suffix.split_once('}')
        && !tail.is_empty()
    {
        return (text, Identity::Unanchored);
    }
    if let Some(id) = suffix[2..].strip_suffix('}')
        && (1..=128).contains(&id.len())
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
    {
        return (
            title.trim_end(),
            Identity::Explicit(RequirementId(id.to_owned())),
        );
    }
    (text, Identity::InvalidAnchor(suffix.to_owned()))
}

#[derive(Clone, Copy)]
struct Fence {
    marker: u8,
    count: usize,
    base: usize,
}

impl Fence {
    fn open(line: &str, base: usize) -> Option<Self> {
        let left = indent(line);
        if left < base || left - base > 3 {
            return None;
        }
        let line = &line[left..];
        let marker = *line.as_bytes().first()?;
        if !matches!(marker, b'`' | b'~') {
            return None;
        }
        let count = line.bytes().take_while(|&b| b == marker).count();
        (count >= 3 && (marker != b'`' || !line[count..].contains('`'))).then_some(Self {
            marker,
            count,
            base,
        })
    }

    fn closes(self, line: &str) -> bool {
        let left = indent(line);
        if left < self.base || left - self.base > 3 {
            return false;
        }
        let line = line[left..].trim_end_matches([' ', '\t']);
        line.len() >= self.count && line.bytes().all(|b| b == self.marker)
    }
}

#[derive(Clone, Copy)]
struct ListOwner {
    node: CandidateId,
    body_indent: usize,
}

fn add_node(
    nodes: &mut Vec<Candidate>,
    parent: Option<CandidateId>,
    kind: NodeKind,
    title: &str,
    identity: Identity,
    declaration: LineSpan,
) -> Result<CandidateId> {
    ensure!(
        nodes.len() < MAX_CANDIDATES,
        "Markdown exceeds {MAX_CANDIDATES} candidates"
    );
    let id = CandidateId(nodes.len());
    nodes.push(Candidate {
        id,
        parent,
        kind,
        title: title.to_owned(),
        identity,
        declaration,
        blocks: Vec::new(),
    });
    Ok(id)
}

fn scope(
    nodes: &mut Vec<Candidate>,
    headings: &[(usize, CandidateId, bool)],
    preamble: &mut Option<CandidateId>,
    line: usize,
) -> Result<CandidateId> {
    if let Some(&(_, id, _)) = headings.last() {
        return Ok(id);
    }
    if let Some(id) = *preamble {
        return Ok(id);
    }
    let id = add_node(
        nodes,
        None,
        NodeKind::Scope,
        "Preamble",
        Identity::Unanchored,
        LineSpan::at(line),
    )?;
    *preamble = Some(id);
    Ok(id)
}

fn append_context(node: &mut Candidate, line: usize) {
    if let Some(last) = node.blocks.last_mut()
        && last.kind == BlockKind::Context
        && last.span.end + 1 == line
    {
        last.span.end = line;
    } else {
        node.blocks.push(Block {
            kind: BlockKind::Context,
            span: LineSpan::at(line),
        });
    }
}

fn extract(lines: &[&str]) -> Result<Vec<Candidate>> {
    let mut nodes: Vec<Candidate> = Vec::new();
    let mut headings = Vec::new();
    let mut lists: Vec<ListOwner> = Vec::new();
    let mut preamble = None;
    // Leading blanks need no synthetic card; raw source retains them.
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let number = i + 1;
        i += 1;
        if line.trim().is_empty() {
            if let Some(owner) = lists
                .last()
                .map(|o| o.node)
                .or_else(|| headings.last().map(|&(_, id, _)| id))
                .or(preamble)
            {
                append_context(&mut nodes[owner.0], number);
            }
            continue;
        }
        let left = indent(line);
        lists.truncate(lists.partition_point(|owner| left >= owner.body_indent));
        let list_parent = lists.last().copied();
        let base = list_parent.map_or(0, |owner| owner.body_indent);
        let fence = Fence::open(line, base);
        let item = (left - base <= 3).then(|| list_item(line)).flatten();
        let heading = if list_parent.is_none() && left <= 3 && fence.is_none() {
            atx(line)
                .map(|(level, title)| (level, title, number))
                .or_else(|| {
                    if item.is_some()
                        || line.starts_with(['\t', '>', '<'])
                        || thematic_break(line.trim_start_matches(' '))
                    {
                        return None;
                    }
                    let level = setext(lines.get(i)?)?;
                    Some((level, line.trim(), number + 1))
                })
        } else {
            None
        };
        if let Some((level, name, end)) = heading {
            while headings
                .last()
                .is_some_and(|&(ancestor, _, _)| ancestor >= level)
            {
                headings.pop();
            }
            let (title, identity) = anchor(name);
            let check_section = ["checks", "acceptance checks", "acceptance criteria"]
                .iter()
                .any(|name| title.trim_end_matches(':').eq_ignore_ascii_case(name));
            let id = add_node(
                &mut nodes,
                headings.last().map(|&(_, id, _)| id),
                NodeKind::Scope,
                if title.is_empty() {
                    "Untitled section"
                } else {
                    title
                },
                identity,
                LineSpan { start: number, end },
            )?;
            headings.push((level, id, check_section));
            i = end;
            continue;
        }
        let owner = match list_parent {
            Some(parent) => parent.node,
            None => scope(&mut nodes, &headings, &mut preamble, number)?,
        };
        if let Some(fence) = fence {
            let closed = consume_fence(lines, &mut i, fence);
            nodes[owner.0].blocks.push(Block {
                kind: BlockKind::Fence { closed },
                span: LineSpan {
                    start: number,
                    end: i,
                },
            });
        } else if let Some(item) = item {
            let body = checkbox(item.body).unwrap_or(item.body);
            let inline_fence = Fence::open(body, 0);
            let (title, identity) = if inline_fence.is_some() {
                ("", Identity::Unanchored)
            } else {
                anchor(body)
            };
            let check = identity == Identity::Unanchored
                && match list_parent {
                    Some(_) => item.ordered || checkbox(item.body).is_some(),
                    None => headings.last().is_some_and(|&(_, _, checks)| checks),
                };
            if check {
                // Keep indented continuation text with its check; fence bodies
                // remain opaque even if their lines have lower indentation.
                if let Some(fence) = inline_fence {
                    consume_fence(
                        lines,
                        &mut i,
                        Fence {
                            base: item.body_indent,
                            ..fence
                        },
                    );
                }
                let mut next = i;
                while let Some(line) = lines.get(next) {
                    if line.trim().is_empty() {
                        next += 1;
                    } else if indent(line) >= item.body_indent {
                        i = next + 1;
                        if let Some(fence) = Fence::open(line, item.body_indent) {
                            consume_fence(lines, &mut i, fence);
                        }
                        next = i;
                    } else {
                        break;
                    }
                }
                nodes[owner.0].blocks.push(Block {
                    kind: BlockKind::Check,
                    span: LineSpan {
                        start: number,
                        end: i,
                    },
                });
            } else {
                let id = add_node(
                    &mut nodes,
                    Some(owner),
                    NodeKind::Leaf,
                    if title.is_empty() {
                        "Untitled requirement"
                    } else {
                        title
                    },
                    identity,
                    LineSpan::at(number),
                )?;
                nodes[owner.0].kind = NodeKind::Scope;
                lists.push(ListOwner {
                    node: id,
                    body_indent: item.body_indent,
                });
                if let Some(fence) = inline_fence {
                    let closed = consume_fence(
                        lines,
                        &mut i,
                        Fence {
                            base: item.body_indent,
                            ..fence
                        },
                    );
                    nodes[id.0].blocks.push(Block {
                        kind: BlockKind::Fence { closed },
                        span: LineSpan {
                            start: number,
                            end: i,
                        },
                    });
                }
            }
        } else {
            append_context(&mut nodes[owner.0], number);
        }
    }
    let mut counts = BTreeMap::new();
    for node in &nodes {
        if let Identity::Explicit(id) = &node.identity {
            *counts.entry(id.clone()).or_insert(0usize) += 1;
        }
    }
    for node in &mut nodes {
        if let Identity::Explicit(id) = &node.identity
            && counts[id] > 1
        {
            node.identity = Identity::DuplicateAnchor(id.clone());
        }
    }
    Ok(nodes)
}

fn consume_fence(lines: &[&str], i: &mut usize, fence: Fence) -> bool {
    while let Some(line) = lines.get(*i) {
        *i += 1;
        if fence.closes(line) {
            return true;
        }
    }
    false
}
