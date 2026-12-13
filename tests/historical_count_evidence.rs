//! Offline model-free exercise through the real server's delivery and ask paths.
use panda_board::Column;
use pandaemon::protocol::{Reply, Request};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

const COMMIT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const DIRECT: &str = "direct_committed_children";
const BLOCKED: &str = "explicitly_blocked_descendants";

struct Server {
    home: tempfile::TempDir,
    process: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Server {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let mut process = Command::new(env!("CARGO_BIN_EXE_panda-server"))
            .args(["--generation", "1"])
            .current_dir(home.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = process.stdin.take().unwrap();
        let output = BufReader::new(process.stdout.take().unwrap());
        let mut server = Self {
            home,
            process,
            input,
            output,
        };
        assert!(matches!(server.request(Request::Admit), Reply::Ok));
        server
    }

    fn request(&mut self, request: Request) -> Reply {
        writeln!(self.input, "{}", serde_json::to_string(&request).unwrap()).unwrap();
        self.input.flush().unwrap();
        let mut line = String::new();
        assert_ne!(self.output.read_line(&mut line).unwrap(), 0);
        serde_json::from_str(&line).unwrap()
    }

    fn value(&mut self, request: Request) -> Value {
        card(self.request(request))
    }

    fn claim(&mut self, id: i64) -> Value {
        self.value(Request::Agent(
            json!({"op":"claim", "card":id, "worker":"offline-test-verifier"}),
        ))
    }

    fn submit(&mut self, claim: &Value, result: Value) -> Reply {
        self.request(Request::Agent(
            json!({"op":"deliver", "session":claim["session"], "result":result}),
        ))
    }

    fn deliver(&mut self, id: i64, result: Value) -> Value {
        let claim = self.claim(id);
        card(self.submit(&claim, result))
    }

    fn add(&mut self, parent: i64, column: &str) -> Value {
        self.value(Request::Add {
            parent,
            title: "fixture".into(),
            actor: "test".into(),
            column: column.into(),
        })
    }

    fn update(&mut self, card: &Value, column: &str) -> Value {
        self.value(Request::Update {
            id: id(card),
            expected_revision: card["revision"].as_i64().unwrap(),
            title: None,
            pause: None,
            column: Some(column.into()),
            actor: "test".into(),
        })
    }

    fn row(&mut self, id: i64) -> Value {
        self.value(Request::Board)["cards"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == id)
            .unwrap()
            .clone()
    }

    fn ask(&mut self, id: i64) -> Value {
        self.value(Request::Ask {
            id,
            message: "Why did this historical descendant count?".into(),
        })["answer"]["payload"]
            .clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

fn card(reply: Reply) -> Value {
    match reply {
        Reply::Card(value) => value,
        other => panic!("expected card response, got {other:?}"),
    }
}

fn id(v: &Value) -> i64 {
    v["id"].as_i64().unwrap()
}
fn pins(v: &Value) -> Value {
    json!({"product_id":v["id"], "revision":v["revision"]})
}

struct Graph {
    definition: Value,
    review: Value,
    implementation: Value,
    integration: Value,
    verification: i64,
}

impl Graph {
    fn new(s: &mut Server) -> Self {
        let bootstrap = s.value(Request::Bootstrap);
        let plan = s.deliver(
            bootstrap["planning"].as_i64().unwrap(),
            json!({"summary":"plan"}),
        );
        let plan: Value = serde_json::from_str(plan["payload"].as_str().unwrap()).unwrap();
        let cards: Vec<i64> = serde_json::from_value(plan["created_cards"].clone()).unwrap();
        s.deliver(cards[0], json!({"summary":"draft"}));
        s.deliver(
            cards[1],
            json!({"summary":"Use exact cases", "verdict":"changes_requested"}),
        );
        let definition = s.deliver(cards[2], json!({"summary":"Count direct non-Ideas children and strict explicitly blocked descendants", "count_rules_v1":[DIRECT, BLOCKED]}));
        let review = s.deliver(
            cards[3],
            json!({"summary":"Reviewed both rules", "verdict":"approved"}),
        );
        let implementation = s.deliver(
            cards[4],
            json!({"summary":"implementation", "commit":COMMIT}),
        );
        let integration = s.deliver(cards[5], json!({"summary":"integration", "commit":COMMIT}));
        Self {
            definition,
            review,
            implementation,
            integration,
            verification: cards[6],
        }
    }

    fn case(
        &self,
        rule: &str,
        lineage: &[i64],
        column: Column,
        expected: Value,
        observed: Value,
    ) -> Value {
        json!({"rule":{"id":rule, "definition":pins(&self.definition), "review":pins(&self.review)},
               "lineage":lineage, "column":column, "expected":expected, "observed":observed})
    }

    fn implementation_card(&self) -> i64 {
        self.implementation["card_id"].as_i64().unwrap()
    }
}

fn verify(cases: Vec<Value>) -> Value {
    json!({"summary":"Fixed offline verification", "commit":COMMIT, "verdict":"passed", "count_cases_v1":cases})
}

#[test]
fn answer_reports_verifier_attested_observations_not_the_current_board() {
    let mut s = Server::new();
    let g = Graph::new(&mut s);
    // Single-subject fixture roots let the observed aggregate measure that
    // subject's contribution without computing it from the approved rule.
    let idea_root = id(&s.add(1, "backlog"));
    let idea = s.add(idea_root, "ideas");
    let branch_root = id(&s.add(1, "backlog"));
    let branch = id(&s.add(branch_root, "ideas"));
    let blocked = s.add(branch, "backlog");
    let blocked = s.update(&blocked, "blocked");
    let idea_row = s.row(idea_root);
    let branch_row = s.row(branch_root);
    let idea_column: Column = serde_json::from_value(idea["column"].clone()).unwrap();
    let blocked_column: Column = serde_json::from_value(blocked["column"].clone()).unwrap();
    let cases = vec![
        g.case(DIRECT, &[idea_root, id(&idea)], idea_column,
            json!({"completed":false, "committed":false}),
            json!({"completed":idea_row["completed_children"] == 1, "committed":idea_row["total_children"] == 1})),
        g.case(BLOCKED, &[branch_root, branch, id(&blocked)], blocked_column,
            json!({"blocked":true}), json!({"blocked":branch_row["blocked_descendants"] == 1})),
    ];
    for (case, subject) in cases.iter().zip([&idea, &blocked]) {
        // Round trip from actual wire card rows through the production enum,
        // delivery JSON, typed evidence and back onto the answer wire below.
        assert_eq!(case["column"], subject["column"]);
    }
    assert_eq!(idea_row["total_children"], 0);
    assert_eq!(idea_row["completed_children"], 0);
    assert_eq!(branch_row["blocked_descendants"], 1);
    let verification = s.deliver(g.verification, verify(cases.clone()));
    s.update(&idea, "backlog");
    s.update(&blocked, "backlog");
    assert_eq!(s.row(idea_root)["total_children"], 1);
    assert_eq!(s.row(branch_root)["blocked_descendants"], 0);
    let answer = s.ask(g.implementation_card());
    let path = &answer["trace"]["verifications"][0];
    assert_eq!(
        path["historical_count_evidence"],
        json!({"version":1,"provenance":"verifier_attested","cases":cases})
    );
    assert_eq!(path["verification"]["product_id"], verification["id"]);
    assert_eq!(path["verification"]["revision"], verification["revision"]);
    assert_eq!(path["integration"]["product_id"], g.integration["id"]);
    assert_eq!(path["integration"]["revision"], g.integration["revision"]);
    assert!(
        path["verification"]["result"]
            .get("count_cases_v1")
            .is_none()
    );
    let prose = answer["answer"].as_str().unwrap();
    assert!(prose.contains("excluded because it was in Ideas"));
    assert!(prose.contains("counted because it was a strict descendant in Blocked"));
    assert!(prose.contains("Verifier-attested expected and observed contributions agree"));
}

#[test]
fn publication_rejects_inconsistent_or_unpinned_cases_and_remains_retryable() {
    let mut s = Server::new();
    let g = Graph::new(&mut s);
    let claim = s.claim(g.verification);
    let excluded = json!({"completed":false,"committed":false});
    let idea = g.case(
        DIRECT,
        &[100, 200],
        Column::Ideas,
        excluded.clone(),
        excluded.clone(),
    );
    let second = |lineage: &[i64], column: Column| {
        let contribution = json!({"blocked": column == Column::Blocked});
        g.case(BLOCKED, lineage, column, contribution.clone(), contribution)
    };
    for (pointer, replacement) in [
        ("/column", json!("ideas")),
        ("/rule/id", json!("arbitrary rule")),
        ("/lineage", json!([100, 200, 100])),
        ("/lineage", json!([0, 200])),
        ("/lineage", json!([100, -200])),
        ("/lineage", json!([200])),
        ("/lineage", json!([1, 2, 3, 4, 5, 6, 7, 8, 9])),
        ("/observed/committed", json!(true)),
        ("/expected/committed", json!(true)),
        (
            "/observed",
            json!({"completed":false,"committed":false,"extra":"injected text"}),
        ),
        ("/rule/definition/product_id", g.integration["id"].clone()),
        (
            "/rule/review/revision",
            json!(g.review["revision"].as_i64().unwrap() + 1),
        ),
        (
            "/rule/review",
            json!({"product_id":1,"revision":1,"extra":"injected text"}),
        ),
    ] {
        let mut invalid = idea.clone();
        *invalid.pointer_mut(pointer).unwrap() = replacement;
        assert!(
            matches!(s.submit(&claim, verify(vec![invalid])), Reply::Error(_)),
            "accepted invalid {pointer}"
        );
    }
    for cases in [
        vec![idea.clone(), idea.clone()], // duplicate rule/root/subject
        vec![idea.clone(), second(&[100, 200], Column::Done)], // inconsistent subject columns
        vec![idea.clone(), second(&[300, 200], Column::Ideas)], // inconsistent parents
        vec![idea.clone(), second(&[200, 100], Column::Ideas)], // cycle across otherwise valid paths
        vec![idea.clone(); 9],
        vec![],
    ] {
        assert!(matches!(s.submit(&claim, verify(cases)), Reply::Error(_)));
    }
    let mut failed = verify(vec![idea.clone()]);
    failed["verdict"] = json!("failed");
    assert!(matches!(s.submit(&claim, failed), Reply::Error(_)));
    let mut wrong_sha = verify(vec![idea]);
    wrong_sha["commit"] = json!("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
    assert!(matches!(s.submit(&claim, wrong_sha), Reply::Error(_)));
    assert!(
        s.ask(g.implementation_card())["trace"]["verifications"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    // Compatibility: legacy verdict-only reporting still closes the attempt.
    card(s.submit(
        &claim,
        json!({"summary":"Suite passed, no case observation", "verdict":"passed", "commit":COMMIT}),
    ));
    let answer = s.ask(g.implementation_card());
    assert_eq!(
        answer["trace"]["verifications"][0]["verification"]["result"]["verdict"],
        "passed"
    );
    assert!(
        answer["trace"]["verifications"][0]
            .get("historical_count_evidence")
            .is_none()
    );
}

#[test]
fn readback_requires_real_product_pins_even_if_a_stored_payload_claims_a_case() {
    let mut s = Server::new();
    let g = Graph::new(&mut s);
    let excluded = json!({"completed":false,"committed":false});
    let valid = verify(vec![g.case(
        DIRECT,
        &[100, 200],
        Column::Ideas,
        excluded.clone(),
        excluded,
    )]);
    let delivered = s.deliver(g.verification, valid.clone());
    let db = rusqlite::Connection::open(s.home.path().join("board.sqlite")).unwrap();
    // Simulate an old producer or malformed stored evidence bypassing delivery.
    let mut injected = valid;
    injected["count_cases_v1"][0]["note"] = json!("do not echo this untyped data");
    db.execute(
        "UPDATE products SET payload=?1 WHERE id=?2",
        (injected.to_string(), id(&delivered)),
    )
    .unwrap();
    let answer = s.ask(g.implementation_card());
    assert_eq!(
        answer["trace"]["verifications"][0]["verification"]["product_id"],
        delivered["id"]
    );
    assert!(!answer.to_string().contains("do not echo"));
    assert!(
        answer["trace"]["verifications"][0]
            .get("historical_count_evidence")
            .is_none()
    );
    injected["count_cases_v1"][0]
        .as_object_mut()
        .unwrap()
        .remove("note");
    db.execute(
        "UPDATE products SET payload=?1 WHERE id=?2",
        (injected.to_string(), id(&delivered)),
    )
    .unwrap();
    db.execute(
        "UPDATE products SET payload=?1 WHERE id=?2",
        (
            json!({"summary":"Just prose without an approved typed rule"}).to_string(),
            id(&g.definition),
        ),
    )
    .unwrap();
    assert!(
        s.ask(g.implementation_card())["trace"]["verifications"][0]
            .get("historical_count_evidence")
            .is_none()
    );
    db.execute(
        "UPDATE products SET payload=?1 WHERE id=?2",
        (g.definition["payload"].as_str().unwrap(), id(&g.definition)),
    )
    .unwrap();
    assert_eq!(
        s.ask(g.implementation_card())["trace"]["verifications"][0]["historical_count_evidence"]["provenance"],
        "verifier_attested"
    );
    db.execute(
        "DELETE FROM product_inputs WHERE product_id=?1 AND input_id=?2",
        (id(&delivered), id(&g.review)),
    )
    .unwrap();
    let answer = s.ask(g.implementation_card());
    assert_eq!(
        answer["trace"]["verifications"][0]["verification"]["product_id"],
        delivered["id"]
    );
    assert!(
        answer["trace"]["verifications"][0]
            .get("historical_count_evidence")
            .is_none()
    );
}
