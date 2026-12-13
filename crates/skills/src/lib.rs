//! Resolve trusted Markdown skills into a frozen, inspectable snapshot.
//!
//! Skill files are instructions, not a sandbox or an authorization policy.
//! Only load roots controlled by the project operator. Includes and inheritance
//! can read only names within that root or the embedded built-ins; symlinks that
//! escape the root are rejected. Dispatchers must enforce live permissions.
//!
//! Files start with `---` metadata supporting `extends`, `tier`, `remove`,
//! `criteria`, and `outputs`. Lists use `[a, b]` or indented `- item` lines.
//! Named sections use `## Title {#id}`. An inherited section can use `append`,
//! `prepend`, `replace`, `before=id`, or `after=id`. Includes have the form
//! `{{ include system/name }}`. Criteria are section IDs; missing IDs are errors.

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Resolved {
    pub name: String,
    pub tier: String,
    pub markdown: String,
    pub criteria: Vec<String>,
    pub outputs: Vec<String>,
    pub provenance: Vec<Provenance>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Provenance {
    pub block_id: String,
    /// Ordered source names that contributed to this section, including includes.
    pub sources: Vec<String>,
}

/// Resolve a built-in without accessing the checkout or filesystem.
pub fn builtin(name: &str) -> Result<Resolved> {
    Resolver { root: None }
        .resolve(name, &mut Vec::new())
        .map(Snapshot::finish)
}

/// Resolve trusted `<root>/<name>.md`, falling back to embedded built-ins.
/// Existing project files take precedence for both includes and inheritance.
pub fn resolve(root: impl AsRef<Path>, name: &str) -> Result<Resolved> {
    let root = root
        .as_ref()
        .canonicalize()
        .context("canonicalize skill root")?;
    ensure!(root.is_dir(), "skill root is not a directory");
    Resolver { root: Some(root) }
        .resolve(name, &mut Vec::new())
        .map(Snapshot::finish)
}

fn embedded(name: &str) -> Option<&'static str> {
    match name {
        "system/planning" => Some(include_str!("../../../skills/system/planning.md")),
        "system/specification" => Some(include_str!("../../../skills/system/specification.md")),
        "system/review" => Some(include_str!("../../../skills/system/review.md")),
        "system/revision" => Some(include_str!("../../../skills/system/revision.md")),
        "system/implementation" => Some(include_str!("../../../skills/system/implementation.md")),
        "system/verification" => Some(include_str!("../../../skills/system/verification.md")),
        "system/integration" => Some(include_str!("../../../skills/system/integration.md")),
        "system/release" => Some(include_str!("../../../skills/system/release.md")),
        "system/project" => Some(include_str!("../../../skills/system/project.md")),
        "system/decision" => Some(include_str!("../../../skills/system/decision.md")),
        _ => None,
    }
}

fn validate_name(name: &str) -> Result<()> {
    ensure!(!name.is_empty(), "empty skill name");
    ensure!(
        Path::new(name)
            .components()
            .all(|c| matches!(c, Component::Normal(_))),
        "invalid skill name: {name}"
    );
    ensure!(
        name.split('/').all(|part| !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')),
        "invalid skill name: {name}"
    );
    Ok(())
}

struct Resolver {
    root: Option<PathBuf>,
}

impl Resolver {
    fn source(&self, name: &str) -> Result<String> {
        validate_name(name)?;
        if let Some(root) = &self.root {
            let path = root.join(format!("{name}.md"));
            match path.canonicalize() {
                Ok(path) => {
                    ensure!(path.starts_with(root), "skill path escapes root: {name}");
                    return std::fs::read_to_string(&path)
                        .with_context(|| format!("read skill {name}"));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e).with_context(|| format!("open skill {name}")),
            }
        }
        embedded(name)
            .map(str::to_owned)
            .with_context(|| format!("skill not found: {name}"))
    }

    fn resolve(&self, name: &str, stack: &mut Vec<String>) -> Result<Snapshot> {
        validate_name(name)?;
        ensure!(
            !stack.iter().any(|s| s == name),
            "skill inheritance/include cycle: {} -> {name}",
            stack.join(" -> ")
        );
        stack.push(name.to_owned());
        let result = self.resolve_inner(name, stack);
        stack.pop();
        result
    }

    fn resolve_inner(&self, name: &str, stack: &mut Vec<String>) -> Result<Snapshot> {
        let source = self.source(name)?;
        let doc = parse(&source).with_context(|| format!("parse skill {name}"))?;
        let (mut blocks, mut tier, mut criteria, mut outputs) = if let Some(parent) = &doc.extends {
            let resolved = self.resolve(parent, stack)?;
            (
                resolved.blocks,
                resolved.tier,
                resolved.criteria,
                resolved.outputs,
            )
        } else {
            (Vec::new(), String::new(), Vec::new(), Vec::new())
        };
        if let Some(value) = doc.tier {
            tier = value;
        }
        ensure!(!tier.is_empty(), "skill {name} has no tier");
        for id in doc.remove {
            let i = index(&blocks, &id).with_context(|| format!("cannot remove {id}"))?;
            blocks.remove(i);
        }
        append_unique(&mut criteria, doc.criteria);
        append_unique(&mut outputs, doc.outputs);
        for edit in doc.blocks {
            let (body, includes) = self.expand(&edit.body, stack)?;
            let mut sources = vec![name.to_owned()];
            append_unique(&mut sources, includes);
            match edit.action {
                Action::Add => {
                    ensure!(
                        index(&blocks, &edit.id).is_err(),
                        "duplicate block ID: {}",
                        edit.id
                    );
                    blocks.push(Block {
                        id: edit.id,
                        body,
                        sources,
                    });
                }
                Action::Before(target) | Action::After(target) => {
                    ensure!(
                        index(&blocks, &edit.id).is_err(),
                        "duplicate block ID: {}",
                        edit.id
                    );
                    let target_index = index(&blocks, &target)?;
                    let position = target_index + usize::from(edit.after);
                    blocks.insert(
                        position,
                        Block {
                            id: edit.id,
                            body,
                            sources,
                        },
                    );
                }
                Action::Append | Action::Prepend | Action::Replace => {
                    let position = index(&blocks, &edit.id)?;
                    let target = &mut blocks[position];
                    match edit.action {
                        Action::Append => {
                            target.body.push_str(&body);
                            append_unique(&mut target.sources, sources);
                        }
                        Action::Prepend => {
                            let first_line = target
                                .body
                                .find('\n')
                                .context("section heading is incomplete")?
                                + 1;
                            target.body.insert_str(first_line, &body);
                            append_unique(&mut target.sources, sources);
                        }
                        Action::Replace => {
                            target.body = body;
                            target.sources = sources;
                        }
                        _ => unreachable!(),
                    }
                }
            }
        }
        for criterion in &criteria {
            index(&blocks, criterion)
                .with_context(|| format!("criterion references missing section {criterion}"))?;
        }
        Ok(Snapshot {
            name: name.to_owned(),
            tier,
            blocks,
            criteria,
            outputs,
        })
    }

    fn expand(&self, text: &str, stack: &mut Vec<String>) -> Result<(String, Vec<String>)> {
        let mut out = String::new();
        let mut sources = Vec::new();
        let mut fence = None;
        for line in text.split_inclusive('\n') {
            if code_fence(line, &mut fence) {
                out.push_str(line);
                continue;
            }
            let mut remaining = line;
            while let Some(start) = remaining.find("{{") {
                out.push_str(&remaining[..start]);
                let tail = &remaining[start + 2..];
                let end = tail.find("}}").context("unterminated include")?;
                let directive = tail[..end].trim();
                let included = directive
                    .strip_prefix("include ")
                    .context("unknown skill directive")?
                    .trim();
                let resolved = self.resolve(included, stack)?;
                for block in &resolved.blocks {
                    out.push_str(&block.body);
                }
                append_unique(&mut sources, vec![included.to_owned()]);
                for block in resolved.blocks {
                    append_unique(&mut sources, block.sources);
                }
                remaining = &tail[end + 2..];
            }
            out.push_str(remaining);
        }
        Ok((out, sources))
    }
}

#[derive(Clone)]
struct Block {
    id: String,
    body: String,
    sources: Vec<String>,
}
fn index(blocks: &[Block], id: &str) -> Result<usize> {
    blocks
        .iter()
        .position(|b| b.id == id)
        .with_context(|| format!("unknown block ID: {id}"))
}
fn append_unique(target: &mut Vec<String>, values: Vec<String>) {
    for value in values {
        if !target.contains(&value) {
            target.push(value);
        }
    }
}

struct Snapshot {
    name: String,
    tier: String,
    blocks: Vec<Block>,
    criteria: Vec<String>,
    outputs: Vec<String>,
}
impl Snapshot {
    fn finish(self) -> Resolved {
        let markdown = self.blocks.iter().map(|b| b.body.as_str()).collect();
        let provenance = self
            .blocks
            .into_iter()
            .map(|b| Provenance {
                block_id: b.id,
                sources: b.sources,
            })
            .collect();
        Resolved {
            name: self.name,
            tier: self.tier,
            markdown,
            criteria: self.criteria,
            outputs: self.outputs,
            provenance,
        }
    }
}

#[derive(Default)]
struct Document {
    extends: Option<String>,
    tier: Option<String>,
    remove: Vec<String>,
    criteria: Vec<String>,
    outputs: Vec<String>,
    blocks: Vec<Edit>,
}
struct Edit {
    id: String,
    body: String,
    action: Action,
    after: bool,
}
enum Action {
    Add,
    Append,
    Prepend,
    Replace,
    Before(String),
    After(String),
}

fn scalar(value: &str) -> String {
    let value = value.trim();
    if value.len() >= 2
        && ((value.starts_with('"') && value.ends_with('"'))
            || (value.starts_with('\'') && value.ends_with('\'')))
    {
        value[1..value.len() - 1].to_owned()
    } else {
        value.to_owned()
    }
}
fn parse_list(value: &str) -> Result<Vec<String>> {
    let value = value.trim();
    ensure!(
        value.starts_with('[') && value.ends_with(']'),
        "expected inline list"
    );
    let inner = &value[1..value.len() - 1];
    if inner.trim().is_empty() {
        return Ok(Vec::new());
    }
    let result: Vec<_> = inner.split(',').map(scalar).collect();
    ensure!(result.iter().all(|s| !s.is_empty()), "empty list entry");
    Ok(result)
}
fn parse(source: &str) -> Result<Document> {
    let mut lines = source.lines();
    ensure!(lines.next() == Some("---"), "missing metadata delimiter");
    let mut doc = Document::default();
    let mut keys = HashSet::new();
    let mut list_key: Option<String> = None;
    let mut closed = false;
    for line in lines.by_ref() {
        if line == "---" {
            closed = true;
            break;
        }
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        if line.starts_with(' ') && line.trim_start().starts_with("- ") {
            let entry = scalar(line.trim_start()[2..].trim());
            ensure!(!entry.is_empty(), "empty list entry");
            match list_key.as_deref() {
                Some("remove") => doc.remove.push(entry),
                Some("criteria") => doc.criteria.push(entry),
                Some("outputs") => doc.outputs.push(entry),
                _ => bail!("unexpected list entry"),
            }
            continue;
        }
        let (key, value) = line.split_once(':').context("invalid metadata")?;
        let key = key.trim();
        ensure!(keys.insert(key.to_owned()), "duplicate metadata key: {key}");
        list_key = None;
        match key {
            "extends" => {
                let v = scalar(value);
                ensure!(!v.is_empty(), "empty extends");
                doc.extends = Some(v);
            }
            "tier" => {
                let v = scalar(value);
                ensure!(!v.is_empty(), "empty tier");
                doc.tier = Some(v);
            }
            "remove" | "criteria" | "outputs" => {
                let values = if value.trim().is_empty() {
                    list_key = Some(key.to_owned());
                    Vec::new()
                } else {
                    parse_list(value)?
                };
                match key {
                    "remove" => doc.remove = values,
                    "criteria" => doc.criteria = values,
                    _ => doc.outputs = values,
                }
            }
            _ => bail!("unknown metadata key: {key}"),
        }
    }
    ensure!(closed, "unterminated metadata");
    let mut seen = BTreeSet::new();
    let mut fence = None;
    for line in lines {
        let heading = if code_fence(line, &mut fence) {
            None
        } else {
            named_heading(line)?
        };
        if let Some((heading, directive)) = heading {
            let mut words = directive.split_whitespace();
            let id = words
                .next()
                .context("missing block ID")?
                .strip_prefix('#')
                .context("missing block ID")?
                .to_owned();
            ensure!(
                !id.is_empty()
                    && id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
                "invalid block ID"
            );
            ensure!(seen.insert(id.clone()), "duplicate block ID: {id}");
            let action = match words.next() {
                None => Action::Add,
                Some("append") => Action::Append,
                Some("prepend") => Action::Prepend,
                Some("replace") => Action::Replace,
                Some(value) if value.starts_with("before=") => {
                    Action::Before(value[7..].to_owned())
                }
                Some(value) if value.starts_with("after=") => Action::After(value[6..].to_owned()),
                Some(value) => bail!("unknown block edit: {value}"),
            };
            ensure!(words.next().is_none(), "ambiguous block edit");
            let after = matches!(action, Action::After(_));
            let body = if matches!(action, Action::Append | Action::Prepend) {
                String::new()
            } else {
                format!("{heading}\n")
            };
            doc.blocks.push(Edit {
                id,
                action,
                body,
                after,
            });
        } else if let Some(block) = doc.blocks.last_mut() {
            block.body.push_str(line);
            block.body.push('\n');
        } else {
            ensure!(
                line.trim().is_empty(),
                "content must be inside a named section"
            );
        }
    }
    ensure!(
        !doc.blocks.is_empty() || doc.extends.is_some(),
        "skill contains no sections"
    );
    Ok(doc)
}
// Treat fenced examples as literal text, not edits or includes.
fn code_fence(line: &str, fence: &mut Option<(char, usize)>) -> bool {
    let trimmed = line.trim_start();
    let indent = line.len() - trimmed.len();
    let mut chars = trimmed.chars();
    let Some(first) = chars.next() else {
        return fence.is_some();
    };
    if indent <= 3 && matches!(first, '`' | '~') {
        let count = 1 + chars.take_while(|c| *c == first).count();
        if count >= 3 {
            match *fence {
                None => {
                    *fence = Some((first, count));
                    return true;
                }
                Some((kind, length))
                    if first == kind && count >= length && trimmed[count..].trim().is_empty() =>
                {
                    *fence = None;
                    return true;
                }
                _ => {}
            }
        }
    }
    fence.is_some()
}

fn named_heading(line: &str) -> Result<Option<(&str, &str)>> {
    if !line.starts_with('#') {
        return Ok(None);
    }
    if let Some(start) = line.rfind(" {#") {
        ensure!(line.ends_with('}'), "unterminated block annotation");
        return Ok(Some((&line[..start], &line[start + 2..line.len() - 1])));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn write(root: &Path, name: &str, content: &str) -> Result<()> {
        let path = root.join(format!("{name}.md"));
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, content)?;
        Ok(())
    }

    #[test]
    fn every_builtin_is_embedded_and_complete() -> Result<()> {
        for name in [
            "planning",
            "specification",
            "review",
            "revision",
            "implementation",
            "verification",
            "integration",
            "release",
            "project",
            "decision",
        ] {
            let resolved = builtin(&format!("system/{name}"))?;
            assert!(!resolved.tier.is_empty());
            assert!(!resolved.markdown.is_empty());
            assert!(!resolved.provenance.is_empty());
            assert_eq!(
                serde_json::from_str::<Resolved>(&serde_json::to_string(&resolved)?)?,
                resolved
            );
        }
        Ok(())
    }

    #[test]
    fn inherit_edit_remove_and_include_with_provenance() -> Result<()> {
        let dir = tempdir()?;
        write(
            dir.path(),
            "project/fragment",
            "---\ntier: review\n---\n## Notes {#notes}\nEvidence note.\n",
        )?;
        write(
            dir.path(),
            "project/spec",
            "---\nextends: system/specification\ntier: review\nremove: [rollout]\ncriteria: [abi]\noutputs: [custom]\n---\n## Requirements {#requirements append}\n- Specific invariant.\n\n## ABI {#abi after=requirements}\n{{ include project/fragment }}\n\n## Checkpointing {#checkpoint prepend}\nFirst preserve diagnostics.\n",
        )?;
        let result = resolve(dir.path(), "project/spec")?;
        assert_eq!(result.tier, "review");
        assert_eq!(result.criteria, ["requirements", "acceptance", "abi"]);
        assert_eq!(result.outputs, ["specification", "custom"]);
        let requirements = result.markdown.find("## Requirements").unwrap();
        let abi = result.markdown.find("## ABI").unwrap();
        let acceptance = result.markdown.find("## Acceptance").unwrap();
        assert!(requirements < abi && abi < acceptance);
        assert!(result.markdown.contains("Specific invariant."));
        assert!(result.markdown.contains("Evidence note."));
        assert!(!result.markdown.contains("## Rollout"));
        let checkpoint = result.markdown.find("## Checkpointing").unwrap();
        assert!(
            result.markdown[checkpoint..]
                .starts_with("## Checkpointing\nFirst preserve diagnostics.")
        );
        let req = result
            .provenance
            .iter()
            .find(|p| p.block_id == "requirements")
            .unwrap();
        assert_eq!(req.sources, ["system/specification", "project/spec"]);
        let abi = result
            .provenance
            .iter()
            .find(|p| p.block_id == "abi")
            .unwrap();
        assert_eq!(abi.sources, ["project/spec", "project/fragment"]);
        Ok(())
    }

    #[test]
    fn edits_and_multiline_metadata() -> Result<()> {
        let dir = tempdir()?;
        write(
            dir.path(),
            "base",
            "---\ntier: implementation\ncriteria:\n  - alpha\noutputs:\n  - delivery\n---\n## Alpha {#alpha}\nOld.\n## Beta {#beta}\nBeta.\n",
        )?;
        write(
            dir.path(),
            "child",
            "---\nextends: base\nremove: [beta]\n---\n## Rewritten {#alpha replace}\nNew.\n## Before {#before before=alpha}\nFirst.\n",
        )?;
        let result = resolve(dir.path(), "child")?;
        assert!(result.markdown.starts_with("## Before\n"));
        assert!(result.markdown.contains("## Rewritten\nNew."));
        assert!(!result.markdown.contains("Old."));
        assert_eq!(result.criteria, ["alpha"]);
        assert_eq!(result.provenance[1].sources, ["child"]);
        Ok(())
    }

    #[test]
    fn rejects_cycles_missing_targets_duplicate_and_invalid_criteria() -> Result<()> {
        let dir = tempdir()?;
        write(
            dir.path(),
            "a",
            "---\nextends: b\ntier: review\n---\n## A {#a}\nA\n",
        )?;
        write(
            dir.path(),
            "b",
            "---\ntier: review\n---\n## B {#b}\n{{ include a }}\n",
        )?;
        assert!(
            resolve(dir.path(), "a")
                .unwrap_err()
                .to_string()
                .contains("cycle")
        );
        write(
            dir.path(),
            "invalid",
            "---\ntier: review\n---\n## A {#same}\na\n## B {#same}\nb\n",
        )?;
        assert!(resolve(dir.path(), "invalid").is_err());
        write(
            dir.path(),
            "missing",
            "---\nextends: system/review\n---\n## A {#a after=absent}\na\n",
        )?;
        assert!(resolve(dir.path(), "missing").is_err());
        write(
            dir.path(),
            "criteria",
            "---\ntier: review\ncriteria: [absent]\n---\n## A {#a}\na\n",
        )?;
        assert!(resolve(dir.path(), "criteria").is_err());
        assert!(builtin("../system/review").is_err());
        assert!(builtin("unknown").is_err());
        Ok(())
    }

    #[test]
    fn fenced_examples_are_literal_and_criteria_cannot_disappear() -> Result<()> {
        let dir = tempdir()?;
        write(
            dir.path(),
            "example",
            "---\ntier: review\n---\n## Example {#example}\n```markdown\n## Fake {#example}\n{{ include missing }}\n```\n",
        )?;
        let resolved = resolve(dir.path(), "example")?;
        assert!(resolved.markdown.contains("{{ include missing }}"));
        assert_eq!(resolved.provenance.len(), 1);
        write(
            dir.path(),
            "remove",
            "---\nextends: system/specification\nremove: [requirements]\n---\n",
        )?;
        assert!(resolve(dir.path(), "remove").is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinks_outside_root() -> Result<()> {
        let root = tempdir()?;
        let outside = tempdir()?;
        fs::write(
            outside.path().join("evil.md"),
            "---\ntier: review\n---\n## A {#a}\na\n",
        )?;
        std::os::unix::fs::symlink(outside.path(), root.path().join("escape"))?;
        assert!(resolve(root.path(), "escape/evil").is_err());
        Ok(())
    }
}
