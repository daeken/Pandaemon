use panda_board::{CardContent, spec_proposal::*};

fn assert_json_round_trip<T>(value: &T)
where
    T: std::fmt::Debug + PartialEq + serde::Serialize + serde::de::DeserializeOwned,
{
    let json = serde_json::to_vec(value).unwrap();
    let restored: T = serde_json::from_slice(&json).unwrap();
    assert_eq!(value, &restored);
    assert_eq!(json, serde_json::to_vec(&restored).unwrap());
}

fn id(value: &str) -> RequirementId {
    RequirementId(value.into())
}

fn requirement(
    key: &str,
    parent: Option<&str>,
    kind: NodeKind,
    title: &str,
    check: &str,
) -> (RequirementId, SpecFields) {
    (
        id(key),
        Fields {
            parent: parent.map(id),
            kind,
            title: title.into(),
            content: CardContent {
                description: format!("Parcel locker policy: {title}."),
                acceptance_checks: if check.is_empty() {
                    vec![]
                } else {
                    vec![check.into()]
                },
            },
        },
    )
}

fn lockers() -> SpecSnapshot {
    use NodeKind::*;
    SpecSnapshot {
        reference: SpecRef {
            source: "parcel-locker/docs/operations.md".into(),
            digest: format!("sha256:{}", "17".repeat(32)),
        },
        requirements: vec![
            requirement("pickup", None, Scope, "Customer pickup", ""),
            requirement("tokens", Some("pickup"), Scope, "Pickup credentials", ""),
            requirement(
                "single-use",
                Some("tokens"),
                Leaf,
                "Reject token reuse",
                "A token cannot open the door twice",
            ),
            requirement(
                "expire",
                Some("tokens"),
                Leaf,
                "Expire unused tokens",
                "Unused tokens expire at 48 hours",
            ),
            requirement(
                "sms",
                Some("pickup"),
                Leaf,
                "Send pickup notification",
                "Send one SMS when the parcel is ready",
            ),
            requirement(
                "reminder",
                Some("pickup"),
                Leaf,
                "Send pickup notification",
                "Remind recipients 6 hours before expiration",
            ),
            requirement(
                "offline",
                None,
                Leaf,
                "Explain a disconnected kiosk",
                "Show an offline message without exposing account info",
            ),
        ],
    }
}

fn observe(spec: &SpecSnapshot) -> Observations {
    Observations {
        spec: spec.reference.clone(),
        repo: RepoRef {
            repository: "parcel-locker".into(),
            commit: "71".repeat(20),
        },
        requirements: Default::default(),
    }
}

fn row<'a>(proposal: &'a Proposal, key: &str) -> &'a Row {
    proposal.rows.iter().find(|row| row.id == id(key)).unwrap()
}

fn fields<'a>(spec: &'a mut SpecSnapshot, key: &str) -> &'a mut SpecFields {
    &mut spec
        .requirements
        .iter_mut()
        .find(|(i, _)| *i == id(key))
        .unwrap()
        .1
}

// Hand off synthetic snapshots as if the initial review accepted every create.
fn mirrored(spec: &SpecSnapshot) -> Bindings {
    let card_id = |key: &RequirementId| {
        100 + spec
            .requirements
            .iter()
            .position(|(i, _)| i == key)
            .unwrap() as i64
    };
    spec.requirements
        .iter()
        .map(|(key, fields)| {
            (
                key.clone(),
                Binding {
                    card_id: card_id(key),
                    current: Some(BoundCard {
                        revision: 1,
                        fields: Fields {
                            kind: fields.kind,
                            parent: fields.parent.as_ref().map(card_id),
                            title: fields.title.clone(),
                            content: fields.content.clone(),
                        },
                    }),
                },
            )
        })
        .collect()
}

#[test]
fn initial_review_keeps_coverage_distinct_from_work_and_completion() {
    let spec = lockers();
    let mut observed = observe(&spec);
    let work = EvidenceLink::Work {
        card_id: 28,
        revision: 9,
    };
    observed.requirements.extend([
        (
            id("single-use"),
            Assessment {
                coverage: Coverage::Present,
                evidence: vec![Evidence {
                    link: EvidenceLink::Test {
                        locator: "tests/pickup.rs::second_open_is_rejected".into(),
                        outcome: TestOutcome::Passed,
                    },
                    note: "Integration test exercises replay on a closed door".into(),
                }],
            },
        ),
        (
            id("expire"),
            Assessment {
                coverage: Coverage::Partial,
                evidence: vec![
                    Evidence {
                        link: EvidenceLink::File {
                            path: "src/tokens.rs".into(),
                            lines: Some((62, 94)),
                        },
                        note: "Stores expiry; the kiosk path does not check it".into(),
                    },
                    Evidence {
                        link: work.clone(),
                        note: "Card is in progress on expiry enforcement".into(),
                    },
                ],
            },
        ),
        (
            id("sms"),
            Assessment {
                coverage: Coverage::Gap,
                evidence: vec![Evidence {
                    link: EvidenceLink::File {
                        path: "src/notifications.rs".into(),
                        lines: None,
                    },
                    note: "Delivery only logs the prepared payload; no SMS is sent".into(),
                }],
            },
        ),
    ]);
    let proposal = propose_initial(&spec, &observed, &Bindings::new()).unwrap();
    assert_json_round_trip(&spec);
    assert_json_round_trip(&observed); // Nonempty map with string-newtype keys.
    assert_json_round_trip(&proposal);
    assert_eq!(proposal.operation, Operation::CreateInitialBoard);
    assert_eq!(proposal.spec, spec.reference);
    assert_eq!(proposal.repo, observed.repo);
    assert_eq!(
        row(&proposal, "pickup").desired.as_ref().unwrap().parent,
        None
    );
    assert_eq!(
        row(&proposal, "tokens").desired.as_ref().unwrap().parent,
        Some(id("pickup"))
    );
    let present = row(&proposal, "single-use");
    assert_eq!(present.desired.as_ref().unwrap().parent, Some(id("tokens")));
    assert_eq!(present.assessment.coverage, Coverage::Present);
    assert_eq!(present.action, Action::Create); // No completion transition exists, even with a passing test.
    let partial = row(&proposal, "expire");
    assert_eq!(partial.assessment.coverage, Coverage::Partial);
    assert_eq!(partial.assessment.evidence[1].link, work);
    assert_eq!(partial.action, Action::Review(ReviewReason::RelatedWork));
    assert_eq!(row(&proposal, "sms").assessment.coverage, Coverage::Gap);
    assert_eq!(
        row(&proposal, "reminder").assessment.coverage,
        Coverage::Unknown
    );
    assert_eq!(row(&proposal, "reminder").action, Action::Create); // Same title, distinct ID.
    assert_eq!(row(&proposal, "offline").action, Action::Create);
    let mut reordered = spec.clone();
    reordered.requirements.reverse();
    assert_eq!(
        proposal,
        propose_initial(&reordered, &observed, &Bindings::new()).unwrap()
    );
}

#[test]
fn update_reports_add_edit_move_remove_and_preserves_manual_decisions() {
    let accepted = lockers();
    let mut target = accepted.clone();
    target.reference.digest = format!("sha256:{}", "18".repeat(32));
    target
        .requirements
        .retain(|(key, _)| *key != id("reminder"));
    target.requirements.push(requirement(
        "desk",
        None,
        NodeKind::Scope,
        "Staffed pickup desk",
        "",
    ));
    fields(&mut target, "single-use").parent = Some(id("desk"));
    fields(&mut target, "expire").content.acceptance_checks = vec!["Expire at 24 hours".into()];
    fields(&mut target, "expire").title = "Enforce parcel pickup expiry".into();
    let mut bindings = mirrored(&accepted);
    let expire = bindings
        .get_mut(&id("expire"))
        .unwrap()
        .current
        .as_mut()
        .unwrap();
    expire.revision = 4;
    expire.fields.title = "Honor collection deadline".into();
    expire.fields.content.description = "Coordinate with counter staff".into();
    let offline = bindings
        .get_mut(&id("offline"))
        .unwrap()
        .current
        .as_mut()
        .unwrap();
    offline.fields.title = "Kiosk connectivity banner".into();
    let proposal = propose_update(&accepted, &target, &observe(&target), &bindings).unwrap();
    assert_eq!(
        proposal.operation,
        Operation::UpdateBoard {
            accepted: accepted.reference.clone()
        }
    );
    assert_eq!(
        (
            row(&proposal, "desk").change.clone(),
            row(&proposal, "desk").action.clone()
        ),
        (SourceChange::Added, Action::Create)
    );
    let moved = row(&proposal, "single-use");
    assert_json_round_trip(&bindings);
    assert_json_round_trip(&proposal); // Includes conflicts, moves and retained work.
    assert_eq!(
        moved.change,
        SourceChange::Changed {
            moved: true,
            edited: false
        }
    );
    assert_eq!(moved.binding.as_ref(), bindings.get(&id("single-use")));
    let Action::Reconcile(diff) = &moved.action else {
        panic!("expected move")
    };
    assert_eq!(
        diff.parent,
        FieldDiff::Set {
            current: Parent::Requirement(id("tokens")),
            proposed: Parent::Requirement(id("desk"))
        }
    );
    let edited = row(&proposal, "expire");
    assert_eq!(
        edited.change,
        SourceChange::Changed {
            moved: false,
            edited: true
        }
    );
    assert_eq!(
        edited
            .binding
            .as_ref()
            .unwrap()
            .current
            .as_ref()
            .unwrap()
            .revision,
        4
    );
    let Action::Reconcile(diff) = &edited.action else {
        panic!("expected edit and conflict")
    };
    assert_eq!(
        diff.title,
        FieldDiff::Conflict {
            accepted: "Expire unused tokens".into(),
            current: "Honor collection deadline".into(),
            proposed: "Enforce parcel pickup expiry".into()
        }
    );
    assert_eq!(diff.description, FieldDiff::Keep);
    assert_eq!(
        diff.acceptance_checks,
        FieldDiff::Set {
            current: vec!["Unused tokens expire at 48 hours".into()],
            proposed: vec!["Expire at 24 hours".into()]
        }
    );
    assert_eq!(row(&proposal, "offline").change, SourceChange::Unchanged);
    assert_eq!(row(&proposal, "offline").action, Action::Keep);
    let removed = row(&proposal, "reminder");
    assert_eq!(removed.change, SourceChange::Removed);
    assert_eq!(removed.action, Action::RetainRemoved);
    assert_eq!(removed.binding.as_ref(), bindings.get(&id("reminder")));
    assert_eq!(
        removed.accepted.as_ref().unwrap().title,
        "Send pickup notification"
    );
    assert!(removed.desired.is_none());

    // A concurrent manual move to a card outside this spec must not read as root.
    bindings
        .get_mut(&id("single-use"))
        .unwrap()
        .current
        .as_mut()
        .unwrap()
        .fields
        .parent = Some(498);
    let proposal = propose_update(&accepted, &target, &observe(&target), &bindings).unwrap();
    let Action::Reconcile(diff) = &row(&proposal, "single-use").action else {
        panic!("expected move conflict")
    };
    assert_eq!(
        diff.parent,
        FieldDiff::Conflict {
            accepted: Parent::Requirement(id("tokens")),
            current: Parent::UnmanagedCard(498),
            proposed: Parent::Requirement(id("desk"))
        }
    );
}

#[test]
fn reruns_do_not_duplicate_bound_cards_or_reapply_convergent_edits() {
    let mut before = lockers();
    before.requirements.retain(|(key, _)| *key == id("offline"));
    let mut after = before.clone();
    after.reference.digest = format!("sha256:{}", "20".repeat(32));
    fields(&mut after, "offline").title = "Show the kiosk offline banner".into();
    let bindings = mirrored(&after);
    let observed = observe(&after);
    let initial = propose_initial(&after, &observed, &bindings).unwrap();
    assert_eq!(initial.rows.len(), 1); // A standalone leaf is valid.
    assert_eq!(initial.rows[0].action, Action::Keep);
    for base in [&before, &after] {
        let update = propose_update(base, &after, &observed, &bindings).unwrap();
        assert_eq!(update.rows[0].action, Action::Keep);
    }
    let mut removed = after.clone();
    removed.reference.digest = format!("sha256:{}", "21".repeat(32));
    removed.requirements.clear();
    assert_eq!(
        row(
            &propose_update(&after, &removed, &observe(&removed), &bindings).unwrap(),
            "offline"
        )
        .action,
        Action::RetainRemoved
    );
    assert!(
        propose_update(&removed, &removed, &observe(&removed), &bindings)
            .unwrap()
            .rows
            .is_empty()
    );
    let mut restored = after.clone();
    restored.reference.digest = format!("sha256:{}", "22".repeat(32));
    fields(&mut restored, "offline").title = "Explain recovery when the kiosk reconnects".into();
    let restored = propose_update(&removed, &restored, &observe(&restored), &bindings).unwrap();
    assert_eq!(
        restored.rows[0].action,
        Action::Review(ReviewReason::NoAcceptedRequirement)
    );
}

#[test]
fn refuses_ambiguous_inputs_and_holds_missing_bindings_for_review() {
    let spec = lockers();
    let mut observed = observe(&spec);
    let mut bindings = mirrored(&spec);
    bindings.get_mut(&id("expire")).unwrap().current = None;
    bindings.remove(&id("tokens"));
    let proposal = propose_update(&spec, &spec, &observed, &bindings).unwrap();
    assert_eq!(
        row(&proposal, "expire").action,
        Action::Review(ReviewReason::MissingBoundCard)
    );
    assert_eq!(
        row(&proposal, "tokens").action,
        Action::Review(ReviewReason::MissingBinding)
    );

    observed.spec.digest.push('0');
    assert!(propose_initial(&spec, &observed, &bindings).is_err());
    let mut changed = spec.clone();
    fields(&mut changed, "sms").title.push('!');
    assert!(propose_update(&spec, &changed, &observe(&changed), &bindings).is_err());
    changed.reference.source.push_str("/unrelated");
    assert!(propose_update(&spec, &changed, &observe(&changed), &bindings).is_err());

    for (key, parent) in [
        ("pickup", "tokens"),
        ("tokens", "single-use"),
        ("tokens", "missing"),
    ] {
        let mut invalid = spec.clone();
        fields(&mut invalid, key).parent = Some(id(parent));
        assert!(propose_initial(&invalid, &observe(&invalid), &Bindings::new()).is_err());
    }
    let mut duplicate = spec.clone();
    duplicate.requirements.push(spec.requirements[0].clone());
    assert!(propose_initial(&duplicate, &observe(&duplicate), &bindings).is_err());
    bindings.insert(id("offline"), bindings[&id("pickup")].clone());
    assert!(propose_initial(&spec, &observe(&spec), &bindings).is_err());

    observed.spec = spec.reference.clone();
    observed.requirements.insert(
        id("sms"),
        Assessment {
            coverage: Coverage::Present,
            evidence: vec![Evidence {
                link: EvidenceLink::Work {
                    card_id: 30,
                    revision: 8,
                },
                note: "Existing work alone cannot establish behavior at this commit".into(),
            }],
        },
    );
    assert!(propose_initial(&spec, &observed, &Bindings::new()).is_err());
}
