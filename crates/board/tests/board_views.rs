use panda_board::{
    Attribution, Board, Column, Dependency, Edit, Pause, SeedCard, SeedDependency,
    SeedDependencyKind, SeedParent, SeedTarget,
};
use rusqlite::Connection;
use tempfile::tempdir;

#[test]
fn graph_seed_views_status_and_pause_are_durable() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("board.sqlite");
    let actor = Attribution {
        actor: "Sera".into(),
        reason: Some("bootstrap".into()),
        origin: Some("planning card".into()),
    };
    let mut board = Board::open(&path)?;
    // New parent may appear later than its child; dependencies may cross subtrees.
    let cards = board.seed_graph(
        &[
            SeedCard {
                parent: SeedParent::New(2),
                title: "blocked under ideas".into(),
                column: Column::Blocked,
                pause: Pause::Inherit,
            },
            SeedCard {
                parent: SeedParent::New(3),
                title: "eligible".into(),
                column: Column::Backlog,
                pause: Pause::Inherit,
            },
            SeedCard {
                parent: SeedParent::New(3),
                title: "ideas branch".into(),
                column: Column::Ideas,
                pause: Pause::Paused,
            },
            SeedCard {
                parent: SeedParent::Root,
                title: "project".into(),
                column: Column::Backlog,
                pause: Pause::Normal,
            },
            SeedCard {
                parent: SeedParent::New(3),
                title: "waiting".into(),
                column: Column::Backlog,
                pause: Pause::Inherit,
            },
        ],
        &[SeedDependency {
            card: 4,
            target: SeedTarget::New(0),
            kind: SeedDependencyKind::Completion,
        }],
        &actor,
    )?;
    let root = cards[3].id;
    let blocked = cards[0].id;
    let waiting = cards[4].id;
    assert_eq!(board.cards()?, cards);
    assert_eq!(board.blocked_descendants(root)?, 1);
    assert_eq!(board.blocked_descendants(blocked)?, 0);
    assert_eq!(
        board.dependencies(waiting)?,
        vec![Dependency::Completion(blocked)]
    );
    assert!(board.eligible_cards(1)?.iter().any(|c| c.id == cards[1].id));
    assert!(!board.eligible_cards(1)?.iter().any(|c| c.id == waiting));
    assert_eq!(board.history(waiting)?[0].attribution, actor);
    assert_eq!(
        board.history(waiting)?[0].dependencies,
        vec![Dependency::Completion(blocked)]
    );
    let e = Edit {
        title: cards[1].title.clone(),
        parent_id: cards[1].parent_id,
        column: Column::Blocked,
        pause: Pause::Paused,
    };
    let status_actor = Attribution {
        actor: "worker".into(),
        reason: Some("missing input".into()),
        origin: Some("attempt".into()),
    };
    board.edit_card(cards[1].id, cards[1].revision, &e, &status_actor)?;
    assert_eq!(board.blocked_descendants(root)?, 2);
    assert_eq!(board.history(cards[1].id)?[1].attribution, status_actor);
    drop(board);
    let board = Board::open(path)?;
    assert_eq!(board.blocked_descendants(root)?, 2);
    assert_eq!(board.get_card(cards[1].id)?.pause, Pause::Paused);
    Ok(())
}

#[test]
fn invalid_graph_seeds_are_atomic() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let mut board = Board::open(dir.path().join("b.sqlite"))?;
    let actor = Attribution::new("planner");
    let root = board.create_project("root", &actor)?;
    let seed = vec![
        SeedCard {
            parent: SeedParent::Existing(root.id),
            title: "one".into(),
            column: Column::Backlog,
            pause: Pause::Inherit,
        },
        SeedCard {
            parent: SeedParent::New(0),
            title: "two".into(),
            column: Column::Backlog,
            pause: Pause::Inherit,
        },
    ];
    let cycle = vec![
        SeedDependency {
            card: 0,
            target: SeedTarget::New(1),
            kind: SeedDependencyKind::Completion,
        },
        SeedDependency {
            card: 1,
            target: SeedTarget::New(0),
            kind: SeedDependencyKind::Completion,
        },
    ];
    assert!(board.seed_graph(&seed, &cycle, &actor).is_err());
    assert_eq!(board.cards()?, vec![root.clone()]);
    let bad = vec![SeedCard {
        parent: SeedParent::Existing(root.id + 1),
        ..seed[0].clone()
    }];
    assert!(board.seed_graph(&bad, &[], &actor).is_err());
    assert_eq!(board.cards()?, vec![root.clone()]);
    let graph = board.seed_graph(
        &seed,
        &[SeedDependency {
            card: 1,
            target: SeedTarget::Existing(root.id),
            kind: SeedDependencyKind::Delivery("output".into()),
        }],
        &actor,
    )?;
    assert_eq!(
        board.dependencies(graph[1].id)?,
        vec![Dependency::Delivery {
            card_id: root.id,
            name: "output".into()
        }]
    );
    Ok(())
}

#[test]
fn storage_versions_accept_known_legacy_and_reject_unknown_without_changes() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("legacy.sqlite");
    let mut board = Board::open(&path)?;
    let root = board.create_project("existing", &Attribution::new("user"))?;
    drop(board);
    let conn = Connection::open(&path)?;
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    assert_eq!(version, 1);
    conn.pragma_update(None, "user_version", 0)?;
    drop(conn);
    let board = Board::open(&path)?;
    assert_eq!(board.get_card(root.id)?.title, "existing");
    drop(board);
    let conn = Connection::open(&path)?;
    assert_eq!(
        conn.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?,
        1
    );
    conn.pragma_update(None, "user_version", 9)?;
    drop(conn);
    assert!(Board::open(&path).is_err());
    let conn = Connection::open(&path)?;
    assert_eq!(
        conn.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?,
        9
    );
    conn.pragma_update(None, "user_version", 0)?;
    conn.execute_batch("CREATE TABLE unexpected (value TEXT);")?;
    drop(conn);
    assert!(Board::open(&path).is_err());
    let conn = Connection::open(&path)?;
    assert_eq!(
        conn.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?,
        0
    );
    let value: String = conn.query_row("SELECT title FROM cards WHERE id=?1", [root.id], |r| {
        r.get(0)
    })?;
    assert_eq!(value, "existing");
    Ok(())
}
