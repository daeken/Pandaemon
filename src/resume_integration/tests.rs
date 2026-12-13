use super::*;
use std::cell::Cell;

const CARD: i64 = 60;
const FEATURE: i64 = 55;

struct Repo {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    repo: PathBuf,
    path: PathBuf,
    base: String,
    commit: String,
    implementation: String,
}

impl Repo {
    fn new(wrong_tree: bool) -> Result<Self> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let home = root.join("home");
        let repo = root.join("repo");
        fs::create_dir_all(home.join("runner-pending"))?;
        fs::write(home.join("runner-pending/60"), MARKER)?;
        fs::create_dir(&repo)?;
        git(&repo, &["init", "-q", "-b", "main"])?;
        git(&repo, &["config", "user.name", "Fixture"])?;
        git(&repo, &["config", "user.email", "fixture@example.org"])?;
        git(&repo, &["config", "commit.gpgSign", "false"])?;
        git(&repo, &["commit", "--allow-empty", "-qm", "base"])?;
        let base = git_line(&repo, &["rev-parse", "HEAD"])?;
        git(&repo, &["checkout", "-q", "-b", "implementation"])?;
        fs::write(
            repo.join("evidence.txt"),
            "behavior implemented\ntargeted verification\n",
        )?;
        git(&repo, &["add", "evidence.txt"])?;
        git(&repo, &["commit", "-qm", "implementation"])?;
        let implementation = git_line(&repo, &["rev-parse", "HEAD"])?;
        let applied = if wrong_tree {
            git(&repo, &["checkout", "-q", "--detach", &base])?;
            fs::write(repo.join("evidence.txt"), "unrelated tree\n")?;
            git(&repo, &["add", "evidence.txt"])?;
            git(&repo, &["commit", "-qm", "unrelated"])?;
            git_line(&repo, &["rev-parse", "HEAD"])?
        } else {
            implementation.clone()
        };
        git(&repo, &["checkout", "-q", "main"])?;
        let ws = Workspace::open(&home.join("workspaces"), &repo, CARD, &base)?;
        let commit = ws.cherry_pick(&applied)?;
        let path = ws.path().to_owned();
        Ok(Self {
            _tmp: tmp,
            home,
            repo,
            path,
            base,
            commit,
            implementation,
        })
    }

    fn target(&self) -> Target<'_> {
        Target {
            home: &self.home,
            repo: &self.repo,
            base: &self.base,
            commit: &self.commit,
            card: CARD,
            feature: FEATURE,
        }
    }

    fn marker(&self) -> PathBuf {
        self.home.join("runner-pending/60")
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Scenario {
    Normal,
    Competing,
    ChangedInputs,
    LostDelivery,
    LiveAttempt,
    PriorProduct,
    Truncated,
    OtherFeature,
    CasConflict,
}

struct Fixture {
    scenario: Scenario,
    brief: Value,
    job: Value,
    inputs: Vec<Product>,
    criteria: Value,
    dependencies: Vec<Dependency>,
    prior: Attempt,
    calls: Vec<&'static str>,
    claimant: Option<&'static str>,
    product: Option<Product>,
}

impl Fixture {
    fn new(scenario: Scenario, repo: &Repo) -> Result<Self> {
        let brief = json!({"id":"feature", "title":"Original goal", "acceptance_checks":[], "actor":"human", "release":false});
        let job = json!({"key":"integrate", "kind":"integration", "output":"integrated-revision", "description":"Audit the exact tree", "feature":brief});
        let inputs: Vec<_> = [
            (
                56,
                "planning",
                "work-graph",
                json!({"acceptance_checks":["Targeted verification"]}),
            ),
            (57, "specification", "specification", json!({})),
            (58, "review", "approved-specification", json!({})),
            (
                59,
                "implementation",
                "implementation",
                json!({"commit":repo.implementation}),
            ),
        ]
        .into_iter()
        .map(|(card_id, kind, name, payload)| Product {
            id: card_id + 10,
            revision: 1,
            card_id,
            name: name.into(),
            kind: kind.into(),
            creator: "terra-local".into(),
            payload: payload.to_string(),
            criteria: "{}".into(),
            inputs: vec![],
        })
        .collect();
        let criteria = criteria(&brief, &inputs[0])?;
        let prior = Attempt {
            generation: 1,
            worker: "terra-local".into(),
            card_revision: 1,
            expires_at: i64::MAX,
            heartbeat_at: 1,
            progress_at: 1,
            ended: scenario != Scenario::LiveAttempt,
            inputs: inputs
                .iter()
                .map(|p| Input {
                    product_id: p.id,
                    revision: p.revision,
                })
                .collect(),
        };
        let dependencies = inputs
            .iter()
            .map(|p| Dependency::Delivery {
                card_id: p.card_id,
                name: p.name.clone(),
            })
            .collect();
        let mut fixture = Self {
            scenario,
            brief,
            job,
            inputs,
            criteria,
            dependencies,
            prior,
            calls: vec![],
            claimant: None,
            product: None,
        };
        if scenario == Scenario::PriorProduct {
            fixture.product = Some(fixture.delivery(&json!({})));
        }
        Ok(fixture)
    }

    fn delivery(&self, result: &Value) -> Product {
        let mut result = result.clone();
        result[scope::AUDIT] =
            json!({"version":1,"commit":result["commit"],"criteria":self.criteria});
        Product {
            id: 100,
            revision: 1,
            card_id: CARD,
            name: "integrated-revision".into(),
            kind: "integration".into(),
            creator: WORKER.into(),
            payload: result.to_string(),
            criteria: "{}".into(),
            inputs: self.prior.inputs.clone(),
        }
    }

    fn integration_card(&self, column: &str, revision: i64) -> Value {
        let mut card = self.job.clone();
        let parent = if self.scenario == Scenario::OtherFeature {
            53
        } else {
            FEATURE
        };
        card.as_object_mut().unwrap().extend(
            json!({"id":CARD,"parent_id":parent,"paused":false,
            "pause":"Inherit","column":column,"revision":revision,"title":"Integrate","reasons":[],
            "waiting":{"reason":"reconcile retained execution state before retrying"}})
            .as_object()
            .unwrap()
            .clone(),
        );
        card
    }

    fn request(&mut self, req: Request) -> Result<Value> {
        match req {
            Request::History { id: 1 } => {
                Ok(json!({"card":{"id":1,"paused":false,"column":"Backlog"},"truncated":{}}))
            }
            Request::History { id: FEATURE } => {
                Ok(json!({"card":{"id":FEATURE,"parent_id":1,"kind":"project",
                "key":"feature","feature":self.brief,"paused":false,"column":"Backlog"},"truncated":{}}))
            }
            Request::History { id: CARD } => Ok(
                json!({"card":self.integration_card(if self.product.is_some() && self.scenario != Scenario::PriorProduct { "Done" } else { "Blocked" },2),
                "products":self.product.iter().collect::<Vec<_>>(),"attempts":[self.prior],"input_products":self.inputs,"dependencies":self.dependencies,
                "revisions":[{"card":self.integration_card("Blocked",2),"dependencies":self.dependencies,
                    "attribution":{"actor":"terra-local","reason":"reconcile retained execution state before retrying","origin":null}}],
                "truncated": if self.scenario == Scenario::Truncated { json!({"attempts":1}) } else { json!({}) }}),
            ),
            Request::History { id } => {
                let p = self
                    .inputs
                    .iter()
                    .find(|p| p.card_id == id)
                    .expect("unexpected history lookup");
                let key = match p.kind.as_str() {
                    "planning" => "feature-plan",
                    "specification" => "definition",
                    "review" => "approval",
                    "implementation" => "implement",
                    _ => panic!(),
                };
                Ok(
                    json!({"card":{"id":id,"parent_id":FEATURE,"kind":p.kind,"key":key,
                    "feature":self.brief,"column":"Done"},"products":[p],"truncated":{}}),
                )
            }
            Request::Update {
                id: CARD,
                expected_revision: 2,
                title: None,
                pause: None,
                column: Some(column),
                actor,
            } => {
                assert_eq!((column.as_str(), actor.as_str()), ("backlog", WORKER));
                self.calls.push("update");
                if self.scenario == Scenario::CasConflict {
                    bail!("revision conflict");
                }
                if self.scenario == Scenario::Competing {
                    self.claimant = Some("winning competitor");
                }
                Ok(self.integration_card("Backlog", 3))
            }
            Request::Agent(msg) => match msg["op"].as_str().unwrap() {
                "claim" => {
                    assert_eq!(msg, json!({"op":"claim","worker":WORKER,"card":CARD}));
                    self.calls.push("claim");
                    if self.claimant.is_some() {
                        return Ok(Value::Null);
                    }
                    self.claimant = Some(WORKER);
                    let mut inputs = self.inputs.clone();
                    if self.scenario == Scenario::ChangedInputs {
                        inputs[0].revision += 1;
                    }
                    Ok(
                        json!({"card":self.integration_card("Backlog",3),"job":self.job,"inputs":inputs,
                        "feature_criteria":self.criteria,"generation":2,"session":"private-session"}),
                    )
                }
                op => {
                    assert_eq!(
                        self.claimant,
                        Some(WORKER),
                        "must not touch the winning lease"
                    );
                    assert_eq!(msg["session"], "private-session");
                    match op {
                        "heartbeat" => {
                            self.calls.push("heartbeat");
                            Ok(json!({"expires_at":123456}))
                        }
                        "release" => {
                            self.calls.push("release");
                            assert_eq!(msg["blocked"], true);
                            self.claimant = None;
                            Ok(json!({"waiting":"retained"}))
                        }
                        "deliver" => {
                            self.calls.push("deliver");
                            assert!(msg["result"].get(scope::AUDIT).is_none());
                            let product = self.delivery(&msg["result"]);
                            self.product = Some(product.clone());
                            self.claimant = None;
                            if self.scenario == Scenario::LostDelivery {
                                bail!("reply lost after commit");
                            }
                            Ok(serde_json::to_value(product)?)
                        }
                        _ => panic!("unexpected operation {op}"),
                    }
                }
            },
            other => panic!("unexpected request {other:?}"),
        }
    }
}

fn offline(
    repo: &Repo,
    board: &mut Fixture,
    readiness: &Cell<usize>,
    audits: &Cell<usize>,
    valid: bool,
) -> Result<Product> {
    resume(
        &repo.target(),
        &[],
        &mut |request| board.request(request),
        &mut || {
            readiness.set(readiness.get() + 1);
            Ok(None)
        },
        &mut |path, commit, claim, checks, heartbeat| {
            assert!(checks.evidence.is_none());
            audits.set(audits.get() + 1);
            assert_eq!(readiness.get(), 1);
            assert_eq!(path, repo.path);
            assert_eq!(commit, repo.commit);
            heartbeat()?;
            let checks:Vec<_> = claim["feature_criteria"].as_array().unwrap().iter().map(|c| json!({
            "id":c["id"],"status":"covered","evidence":"Concrete verified behavior and test",
            "behavior":{"path":"evidence.txt","line":1,"excerpt":if valid { "behavior implemented" } else { "invented line" }},
            "verification":{"path":"evidence.txt","line":2,"excerpt":"targeted verification"}
        })).collect();
            Ok(
                json!({"summary":"Exact checkout audited","verdict":"delivered","commit":commit,"scope_checks":checks}),
            )
        },
    )
}

#[test]
fn unverified_diagnostic_evidence_leaves_board_and_marker_untouched() -> Result<()> {
    let repo = Repo::new(false)?;
    let mut board = Fixture::new(Scenario::Normal, &repo)?;
    let refs = git(&repo.repo, &["show-ref"])?;
    let err = resume(
        &repo.target(),
        &[],
        &mut |request| board.request(request),
        &mut || Err(hosted::HostedError::InvalidReceipt.into()),
        &mut |_, _, _, _, _| panic!("invalid diagnostic run cannot reach audit"),
    )
    .unwrap_err();
    assert!(matches!(
        err.downcast_ref(),
        Some(hosted::HostedError::InvalidReceipt)
    ));
    assert!(board.calls.is_empty());
    assert!(board.product.is_none());
    assert_eq!(fs::read(repo.marker())?, MARKER);
    assert_eq!(git(&repo.repo, &["show-ref"])?, refs);
    Ok(())
}

#[test]
fn confirms_one_delivery_then_archives_marker_without_moving_git() -> Result<()> {
    let repo = Repo::new(false)?;
    let mut board = Fixture::new(Scenario::Normal, &repo)?;
    let readiness = Cell::new(0);
    let audits = Cell::new(0);
    let refs = git(&repo.repo, &["show-ref"])?;
    let receipt = offline(&repo, &mut board, &readiness, &audits, true)?;
    assert_eq!(board.product, Some(receipt));
    assert_eq!(audits.get(), 1);
    assert_eq!(
        board.calls,
        [
            "update",
            "claim",
            "heartbeat",
            "heartbeat",
            "heartbeat",
            "deliver"
        ]
    );
    assert!(!repo.marker().exists());
    assert_eq!(
        fs::read(
            repo.home
                .join(format!("runner-pending-archive/60-2-{}", repo.commit))
        )?,
        MARKER
    );
    assert_eq!(git_line(&repo.path, &["rev-parse", "HEAD"])?, repo.commit);
    assert_eq!(git(&repo.repo, &["show-ref"])?, refs);
    Ok(())
}

#[test]
fn competing_claim_is_left_intact_after_reopen() -> Result<()> {
    let repo = Repo::new(false)?;
    let mut board = Fixture::new(Scenario::Competing, &repo)?;
    let audits = Cell::new(0);
    let err = offline(&repo, &mut board, &Cell::new(0), &audits, true).unwrap_err();
    assert!(
        err.to_string().contains("winning lease untouched"),
        "{err:#}"
    );
    assert_eq!(board.claimant, Some("winning competitor"));
    assert_eq!(board.calls, ["update", "claim"]);
    assert_eq!(audits.get(), 0);
    assert_eq!(fs::read(repo.marker())?, MARKER);
    Ok(())
}

#[test]
fn rejects_pin_drift_and_bad_citations_and_preserves_uncertain_delivery() -> Result<()> {
    for (scenario, valid, expected) in [
        (
            Scenario::ChangedInputs,
            true,
            vec!["update", "claim", "release"],
        ),
        (
            Scenario::Normal,
            false,
            vec![
                "update",
                "claim",
                "heartbeat",
                "heartbeat",
                "heartbeat",
                "release",
            ],
        ),
        (
            Scenario::LostDelivery,
            true,
            vec![
                "update",
                "claim",
                "heartbeat",
                "heartbeat",
                "heartbeat",
                "deliver",
            ],
        ),
    ] {
        let repo = Repo::new(false)?;
        let mut board = Fixture::new(scenario, &repo)?;
        let audits = Cell::new(0);
        let err = offline(&repo, &mut board, &Cell::new(0), &audits, valid).unwrap_err();
        assert!(
            err.to_string().contains("marker retained"),
            "{scenario:?}: {err:#}"
        );
        assert_eq!(board.calls, expected);
        assert_eq!(
            audits.get(),
            usize::from(scenario != Scenario::ChangedInputs)
        );
        assert_eq!(board.product.is_some(), scenario == Scenario::LostDelivery);
        assert_eq!(fs::read(repo.marker())?, MARKER);
        assert!(!repo.home.join("runner-pending-archive").exists());
    }
    Ok(())
}

#[test]
fn preflight_rejects_ambiguities_before_provider_or_mutation() -> Result<()> {
    for scenario in [
        Scenario::LiveAttempt,
        Scenario::PriorProduct,
        Scenario::Truncated,
        Scenario::OtherFeature,
    ] {
        let repo = Repo::new(false)?;
        let mut board = Fixture::new(scenario, &repo)?;
        let ready = Cell::new(0);
        assert!(
            offline(&repo, &mut board, &ready, &Cell::new(0), true).is_err(),
            "{scenario:?}"
        );
        assert_eq!(ready.get(), 0);
        assert!(board.calls.is_empty());
        assert_eq!(fs::read(repo.marker())?, MARKER);
    }
    let repo = Repo::new(true)?;
    let mut board = Fixture::new(Scenario::Normal, &repo)?;
    let ready = Cell::new(0);
    let err = offline(&repo, &mut board, &ready, &Cell::new(0), true).unwrap_err();
    assert!(
        err.to_string()
            .contains("not the exact nonempty implementation delta")
    );
    assert_eq!(ready.get(), 0);
    assert!(board.calls.is_empty());
    assert_eq!(fs::read(repo.marker())?, MARKER);
    Ok(())
}

#[test]
fn refuses_dirty_missing_or_wrong_workspace_and_conflicting_revision() -> Result<()> {
    let repo = Repo::new(false)?;
    let mut board = Fixture::new(Scenario::CasConflict, &repo)?;
    let readiness = Cell::new(0);
    let audits = Cell::new(0);
    assert!(offline(&repo, &mut board, &readiness, &audits, true).is_err());
    assert_eq!(board.calls, ["update"]);
    board.calls.clear();
    readiness.set(0);
    fs::write(repo.path.join("untracked"), "dirty")?;
    assert!(offline(&repo, &mut board, &readiness, &audits, true).is_err());
    assert_eq!(readiness.get(), 0);
    assert!(board.calls.is_empty());
    fs::remove_file(repo.path.join("untracked"))?;
    assert!(
        resume(
            &Target {
                commit: &repo.implementation,
                ..repo.target()
            },
            &[],
            &mut |req| board.request(req),
            &mut || panic!("wrong head cannot refresh"),
            &mut |_, _, _, _, _| panic!("wrong head cannot audit")
        )
        .is_err()
    );
    fs::remove_file(repo.marker())?;
    assert!(offline(&repo, &mut board, &readiness, &audits, true).is_err());
    assert_eq!(audits.get(), 0);
    assert!(board.calls.is_empty());
    Ok(())
}
