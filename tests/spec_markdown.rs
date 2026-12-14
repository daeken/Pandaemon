use panda_board::spec_proposal::{
    Action, NodeKind, Observations, RepoRef, RequirementId, SourceChange, propose_update,
};
use pandaemon::spec_markdown::{
    BlockKind, CandidateId, Identity, LineSpan, MAX_CANDIDATES, MAX_SOURCE_BYTES, MAX_SOURCE_LINES,
    MarkdownOutline, RevisionMapping, parse,
};
use std::collections::BTreeMap;

fn id(value: &str) -> RequirementId {
    RequirementId(value.into())
}

fn mapping(outline: &MarkdownOutline, entries: &[(usize, &str)]) -> RevisionMapping {
    RevisionMapping {
        spec: outline.reference().clone(),
        ids: entries
            .iter()
            .map(|&(n, name)| (CandidateId(n), id(name)))
            .collect(),
    }
}

#[test]
fn outline_keeps_nested_requirements_checks_and_source_spans() {
    let input = concat!(
        "An unannotated preamble.\n",
        "# Product {#product}\n",
        "Scope prose that is not a separate requirement.\n",
        "### Export {#export} ###\n",
        "- [x] Save a CSV {#csv}\n",
        "  Keep the header row.\n",
        "  2. Verifies Unicode\n",
        "     with multi-line input.\n",
        "  1) [x] Verifies quoting\n",
        "  - Preserve units {#units}\n",
        "  3. Preserve anchors {#anchors}\n",
        "- Save a PDF\n",
        "## Acceptance criteria: {#checks}\n",
        "- [ ] Opens offline\n",
        "- [X] Prints clearly\n",
    );
    let outline = parse("spec", input.as_bytes()).unwrap();
    let nodes = outline.candidates();
    assert_eq!(
        nodes.iter().map(|n| n.title.as_str()).collect::<Vec<_>>(),
        [
            "Preamble",
            "Product",
            "Export",
            "Save a CSV",
            "Preserve units",
            "Preserve anchors",
            "Save a PDF",
            "Acceptance criteria:"
        ]
    );
    assert_eq!(nodes[0].parent, None);
    assert_eq!(nodes[2].parent, Some(nodes[1].id));
    assert_eq!(nodes[3].parent, Some(nodes[2].id));
    assert_eq!(nodes[4].parent, Some(nodes[3].id));
    assert_eq!(nodes[5].parent, Some(nodes[3].id));
    assert_eq!(nodes[7].parent, Some(nodes[1].id));
    assert_eq!(nodes[3].kind, NodeKind::Scope);
    assert_eq!(nodes[6].kind, NodeKind::Leaf);
    assert_eq!(nodes[3].declaration, LineSpan { start: 5, end: 5 });
    assert_eq!(nodes[3].blocks[1].kind, BlockKind::Check);
    assert_eq!(nodes[3].blocks[1].span, LineSpan { start: 7, end: 8 });
    assert_eq!(
        outline.raw(nodes[3].blocks[2].span),
        Some("  1) [x] Verifies quoting\n")
    );
    let snapshot = outline
        .snapshot(&mapping(&outline, &[(0, "intro"), (6, "pdf")]))
        .unwrap();
    let by_id: BTreeMap<_, _> = snapshot.requirements.into_iter().collect();
    assert_eq!(by_id[&id("csv")].parent, Some(id("export")));
    assert_eq!(
        by_id[&id("csv")].content.acceptance_checks,
        [
            "Verifies Unicode\n     with multi-line input.",
            "Verifies quoting"
        ]
    );
    assert_eq!(
        by_id[&id("csv")].content.description.trim(),
        "Keep the header row."
    );
    assert_eq!(
        by_id[&id("checks")].content.acceptance_checks,
        ["Opens offline", "Prints clearly"]
    );
    assert_eq!(
        by_id[&id("intro")].content.description,
        "An unannotated preamble."
    );
    assert_eq!(
        by_id[&id("product")].content.description,
        "Scope prose that is not a separate requirement."
    );
}

#[test]
fn fences_remain_opaque_even_when_they_look_like_structure() {
    let input = concat!(
        "~~~md\n# False {#real}\n- false\n~~~\n",
        "Real {#real}\n=============\n",
        "- Example {#ex}\n  ```markdown\n# Not a heading\n  ```\n",
        "- ````notes\n  ```\n  # Also not a heading\n  ````\n",
        "```unterminated\n# Not a heading either\n- [x] Nothing\n",
    );
    let outline = parse("spec", input.as_bytes()).unwrap();
    let nodes = outline.candidates();
    assert_eq!(nodes.len(), 4);
    assert_eq!(nodes[0].blocks[0].kind, BlockKind::Fence { closed: true });
    assert_eq!(nodes[1].identity, Identity::Explicit(id("real")));
    assert_eq!(nodes[1].declaration, LineSpan { start: 5, end: 6 });
    assert_eq!(nodes[1].blocks[0].kind, BlockKind::Fence { closed: false });
    assert_eq!(nodes[2].blocks[0].span, LineSpan { start: 8, end: 10 });
    assert_eq!(nodes[3].blocks[0].span, LineSpan { start: 11, end: 14 });
    for line in 1..=17 {
        assert!(
            nodes.iter().any(|n| std::iter::once(n.declaration)
                .chain(n.blocks.iter().map(|b| b.span))
                .any(|s| (s.start..=s.end).contains(&line))),
            "line {line} not reviewable"
        );
    }
    let snapshot = outline
        .snapshot(&mapping(&outline, &[(0, "preamble"), (3, "snippet")]))
        .unwrap();
    assert!(
        snapshot.requirements[0]
            .1
            .content
            .description
            .contains("# False")
    );
    assert!(
        snapshot.requirements[1]
            .1
            .content
            .description
            .contains("- [x] Nothing")
    );
}

#[test]
fn duplicates_invalid_anchors_and_unanchored_titles_remain_distinct() {
    let outline = parse(
        "doc",
        b"# Repeat {#dup}\n# Repeat {#dup}\n# Repeat\n# Repeat {#bad id}\n# Other {#other}\n",
    )
    .unwrap();
    let nodes = outline.candidates();
    assert_eq!(nodes.len(), 5);
    assert_eq!(nodes[0].title, nodes[1].title);
    assert_eq!(nodes[1].title, nodes[2].title);
    assert_eq!(nodes[0].identity, Identity::DuplicateAnchor(id("dup")));
    assert_eq!(nodes[1].identity, Identity::DuplicateAnchor(id("dup")));
    assert_eq!(nodes[2].identity, Identity::Unanchored);
    assert_eq!(
        nodes[3].identity,
        Identity::InvalidAnchor("{#bad id}".into())
    );
    assert!(outline.snapshot(&mapping(&outline, &[])).is_err());
    assert!(
        outline
            .snapshot(&mapping(
                &outline,
                &[(0, "a"), (1, "b"), (2, "c"), (3, "other")]
            ))
            .is_err()
    );
    assert!(
        outline
            .snapshot(&mapping(
                &outline,
                &[(0, "a"), (1, "b"), (2, "c"), (3, "d"), (4, "x")]
            ))
            .is_err()
    );
    assert!(
        outline
            .snapshot(&mapping(
                &outline,
                &[(0, "a"), (1, "b"), (2, "c"), (3, ""), (7, "x")]
            ))
            .is_err()
    );
    assert_eq!(
        outline
            .snapshot(&mapping(
                &outline,
                &[(0, "a"), (1, "b"), (2, "c"), (3, "d")]
            ))
            .unwrap()
            .requirements
            .len(),
        5
    );
}

#[test]
fn digest_covers_exact_bytes_and_rejects_cross_source_mappings() {
    let plain = parse("doc", b"abc").unwrap();
    assert_eq!(
        plain.reference().digest,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    let unix = parse("doc", b"# Name {#id}\n").unwrap();
    let windows = parse("doc", b"\xef\xbb\xbf# Name {#id}\r\n").unwrap();
    assert_ne!(unix.reference().digest, windows.reference().digest);
    assert_eq!(unix.candidates(), windows.candidates());
    assert_eq!(
        windows.raw(windows.candidates()[0].declaration),
        Some("\u{feff}# Name {#id}\r\n")
    );
    assert!(windows.raw(LineSpan { start: 0, end: 1 }).is_none());
    assert!(windows.raw(LineSpan { start: 1, end: 2 }).is_none());
    assert!(windows.snapshot(&mapping(&unix, &[])).is_err());
    let other = parse("different doc", b"# Name {#id}\n").unwrap();
    assert!(unix.snapshot(&mapping(&other, &[])).is_err());
}

#[test]
fn no_automatic_rebind_on_rename_reorder_or_equal_titles() {
    let baseline = parse("doc", b"# Alpha {#alpha}\n- Write output\n# Beta {#beta}\n").unwrap();
    let old_mapping = mapping(&baseline, &[(1, "write-output")]);
    let accepted = baseline.snapshot(&old_mapping).unwrap();
    let revised = parse(
        "doc",
        b"# Beta {#beta}\n- Write output\n# Renamed {#alpha}\n",
    )
    .unwrap();
    assert!(revised.snapshot(&old_mapping).is_err()); // even though same ordinal and title!
    assert!(revised.snapshot(&mapping(&revised, &[])).is_err());
    let mapped = revised
        .snapshot(&mapping(&revised, &[(1, "new-output")]))
        .unwrap();
    let observations = Observations {
        spec: mapped.reference.clone(),
        repo: RepoRef {
            repository: "fixture".into(),
            commit: "fixture-commit".into(),
        },
        requirements: BTreeMap::new(),
    };
    let proposal = propose_update(&accepted, &mapped, &observations, &BTreeMap::new()).unwrap();
    let row = |name| proposal.rows.iter().find(|r| r.id == id(name)).unwrap();
    assert_eq!(row("write-output").action, Action::RetainRemoved);
    assert_eq!(row("new-output").change, SourceChange::Added);
    assert_eq!(
        row("alpha").change,
        SourceChange::Changed {
            moved: false,
            edited: true
        }
    );
    let deliberate = revised
        .snapshot(&mapping(&revised, &[(1, "write-output")]))
        .unwrap();
    let proposal = propose_update(&accepted, &deliberate, &observations, &BTreeMap::new()).unwrap();
    let row = proposal
        .rows
        .iter()
        .find(|r| r.id == id("write-output"))
        .unwrap();
    assert_eq!(
        row.change,
        SourceChange::Changed {
            moved: true,
            edited: false
        }
    );
}

#[test]
fn blank_and_prose_only_sources_and_hard_limits() {
    let blank = parse("doc", b"\n  \n").unwrap();
    assert!(blank.candidates().is_empty());
    let prose = parse(
        "doc",
        b"Existing notes without a heading.\n\n- Do a thing\n",
    )
    .unwrap();
    assert_eq!(prose.candidates().len(), 2);
    assert_eq!(prose.candidates()[1].parent, Some(prose.candidates()[0].id));
    assert!(parse(" ", b"").is_err());
    assert!(parse("doc", &[0xff]).is_err());
    assert!(parse("doc", &vec![b'a'; MAX_SOURCE_BYTES + 1]).is_err());
    assert!(parse("doc", &vec![b'\n'; MAX_SOURCE_LINES + 1]).is_err());
    assert!(parse("doc", "# A\n".repeat(MAX_CANDIDATES + 1).as_bytes()).is_err());
}
