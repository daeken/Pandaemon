use panda_board::{
    Attribution, Board, CardContent, Column, ContentPatch, ContentUpdate::Set, Dependency,
};
use rusqlite::Connection;
use tempfile::tempdir;

const LEGACY_SCHEMA: &str = include_str!("legacy_schema.sql");

// Independently model what the shipped version-1 schema guard sees. In
// particular, an ordinary table addition fails this check even at version 1.
fn legacy_schema_objects(db: &Connection) -> anyhow::Result<Vec<(String, String, String)>> {
    let mut stmt = db.prepare(
        "SELECT type,name,sql FROM sqlite_master
         WHERE name NOT LIKE 'sqlite_%'
           AND NOT (name GLOB 'runtime_*' AND
                    (type='table' OR (type='index' AND tbl_name GLOB 'runtime_*')))
         ORDER BY type,name",
    )?;
    Ok(stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

#[test]
fn populated_legacy_databases_extend_without_rewriting_data_or_blocking_rollback()
-> anyhow::Result<()> {
    let dir = tempdir()?;
    for version in [0, 1] {
        let path = dir.path().join(format!("legacy-{version}.sqlite"));
        let db = Connection::open(&path)?;
        db.execute_batch(LEGACY_SCHEMA)?;
        db.pragma_update(None, "user_version", version)?;
        db.execute_batch(r#"
            INSERT INTO cards VALUES(1,NULL,'project','backlog','normal',1);
            INSERT INTO cards VALUES(2,1,'legacy child','backlog','inherit',2);
            INSERT INTO card_history VALUES(1,1,'{"id":1,"parent_id":null,"title":"project","column":"Backlog","pause":"Normal","revision":1}','writer',NULL,NULL);
            INSERT INTO card_history VALUES(2,1,'{"id":2,"parent_id":1,"title":"old title","column":"Backlog","pause":"Inherit","revision":1}','writer',NULL,NULL);
            INSERT INTO card_history VALUES(2,2,'{"id":2,"parent_id":1,"title":"legacy child","column":"Backlog","pause":"Inherit","revision":2}','editor','reason','origin');
            INSERT INTO dependencies VALUES(2,1,'completion','');
            INSERT INTO dependency_history VALUES(2,2,1,'completion','');
            INSERT INTO claims VALUES(2,1,'worker',2,100,10,10,1);
            INSERT INTO products VALUES(3,2,1,'out',1,'text','worker','payload','criteria');
            INSERT INTO outputs VALUES(2,'out',3);
            INSERT INTO output_history VALUES(2,1,'out',3);
            CREATE TABLE runtime_meta(card_id INTEGER PRIMARY KEY, job_key TEXT UNIQUE NOT NULL, job TEXT NOT NULL);
            INSERT INTO runtime_meta VALUES(2,'feature/f','{"feature":{"title":"original","acceptance_checks":["protected"]}}');
        "#)?;
        let original_schema = legacy_schema_objects(&db)?;
        let read_brief = || {
            db.query_row("SELECT job FROM runtime_meta WHERE card_id=2", [], |r| {
                r.get::<_, String>(0)
            })
        };
        let brief = read_brief()?;

        let mut board = Board::open(&path)?;
        let (child, content) = board.card_with_content(2)?;
        assert_eq!(content, CardContent::default());
        assert_eq!(child, board.get_card(2)?);
        assert_eq!(
            (
                child.title.as_str(),
                child.parent_id,
                child.column,
                child.revision
            ),
            ("legacy child", Some(1), Column::Backlog, 2)
        );
        assert_eq!(board.dependencies(2)?, vec![Dependency::Completion(1)]);
        let history = board.history(2)?;
        assert_eq!(history.len(), 2);
        assert_eq!(history[1].card, child);
        assert_eq!(history[1].dependencies, vec![Dependency::Completion(1)]);
        assert_eq!(history[1].attribution.reason.as_deref(), Some("reason"));
        assert_eq!(board.attempts(2)?[0].worker, "worker");
        let output = board.output(2, "out")?.unwrap();
        assert_eq!((output.id, output.payload.as_str()), (3, "payload"));
        assert_eq!(board.output_history(2, "out")?[0].product_id, 3);
        assert_eq!(read_brief()?, brief);

        let checks = vec!["second".into(), "first".into()];
        board.edit_card_content(
            2,
            child.revision,
            &ContentPatch {
                description: Set("new\nbody".into()),
                acceptance_checks: Set(checks.clone()),
            },
            &Attribution::new("writer"),
        )?;
        drop(board);
        assert_eq!(
            db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?,
            1
        );
        assert_eq!(legacy_schema_objects(&db)?, original_schema);
        drop(db);

        let board = Board::open(&path)?;
        let (card, content) = board.card_with_content(2)?;
        assert_eq!(card.revision, 3);
        assert_eq!(
            content,
            CardContent {
                description: "new\nbody".into(),
                acceptance_checks: checks
            }
        );
        assert_eq!(&board.history(2)?[..2], history);
        assert_eq!(board.output(2, "out")?, Some(output));
    }
    Ok(())
}

#[test]
fn conflicting_extension_is_rejected_without_mutation() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("conflict.sqlite");
    let db = Connection::open(&path)?;
    db.execute_batch(LEGACY_SCHEMA)?;
    db.execute_batch("CREATE TABLE runtime_board_card_content(value TEXT); INSERT INTO runtime_board_card_content VALUES('keep me');")?;
    assert_eq!(
        Board::open(&path).err().unwrap().to_string(),
        "incompatible board schema"
    );
    assert_eq!(
        db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?,
        0
    );
    assert_eq!(
        db.query_row("SELECT value FROM runtime_board_card_content", [], |r| {
            r.get::<_, String>(0)
        })?,
        "keep me"
    );
    Ok(())
}
