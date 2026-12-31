use super::*;

#[test]
fn references_are_reversible_and_delimiter_safe() {
    for id in 1..=LIMIT {
        let bytes = reference(id);
        assert_eq!(parse_id(&bytes).unwrap(), Some(id));
    }
    assert!(parse_id(&[MARK, 1]).is_err());
    assert!(parse_id(&[MARK, 1, 0]).is_err());
    assert!(parse_id(&[MARK, b';', 1]).is_err());
    assert_eq!(parse_id("名前".as_bytes()).unwrap(), None);
}

#[test]
fn gc_distinguishes_references_from_line_gaps_and_reuses_holes() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(include_str!("../schema.sql"))?;
    db.execute_batch(
        "INSERT INTO scope_names VALUES (1,'Receiver'),(2,'Unused'),(3,'Result'),(4,'step');",
    )?;
    db.execute(
        "INSERT INTO deferred VALUES('G#1.Build',1,?)",
        [[&reference(3)[..], &[0]].concat()],
    )?;
    // A valid three-byte gap happens to match the marker and two digits.
    let recipe = [&b";"[..], &reference(4), &[0, MARK, 129, 1, 0]].concat();
    db.execute("INSERT INTO deferred VALUES('r-run',2,?)", [recipe])?;
    gc(&db)?;
    assert_eq!(
        db.query_row("SELECT count(*) FROM scope_names", [], |r| r
            .get::<_, usize>(0))?,
        3
    );
    assert_eq!(
        go_alternate(&db, "Receiver.Build")?.as_deref(),
        Some("G#1.Build")
    );
    let mut read = Reader::default();
    assert_eq!(read.decode(&db, &reference(3), false)?, "Result");
    assert_eq!(read.decode(&db, &reference(4), true)?, "step");
    assert!(read.decode(&db, &reference(2), true).is_err());
    let mut writer = Writer::default();
    for i in 0..10 {
        writer.store(
            &db,
            Link::Deferred {
                blob: 3,
                key: format!("G+VeryLongNewOwner.M{i}"),
                data: vec![0],
            },
        )?;
    }
    writer.flush(&db)?;
    assert_eq!(
        go_alternate(&db, "VeryLongNewOwner.M1")?.as_deref(),
        Some("G#2.M1")
    );
    Ok(())
}

#[test]
fn gc_tracks_site_keys_and_sources_independently() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(include_str!("../schema.sql"))?;
    db.execute_batch(
        "INSERT INTO scope_names VALUES(1,'LongReceiver'),(2,'../module.js'),(3,'unused')",
    )?;
    let key = site_alternate(&db, "LongReceiver.実行")?.unwrap();
    db.execute(
        "INSERT INTO ts_scopes VALUES(?,0,1,?,1)",
        rusqlite::params![key, reference(2)],
    )?;
    gc(&db)?;
    assert_eq!(lookup(&db, "unused")?, None);
    assert_eq!(site_alternate(&db, "LongReceiver.実行")?, Some(key));
    assert_eq!(lookup(&db, "../module.js")?, Some(2));
    db.execute("DELETE FROM ts_scopes", [])?;
    gc(&db)?;
    assert_eq!(lookup(&db, "LongReceiver")?, None);
    assert_eq!(lookup(&db, "../module.js")?, None);
    Ok(())
}

#[test]
fn full_dictionary_keeps_new_values_literal() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(include_str!("../schema.sql"))?;
    db.execute_batch(
        "WITH RECURSIVE ids(id) AS (VALUES(1) UNION ALL SELECT id+1 FROM ids WHERE id<64516)
            INSERT INTO scope_names SELECT id,'reserved'||id FROM ids;",
    )?;
    let mut writer = Writer::default();
    for i in 0..10 {
        writer.store(
            &db,
            Link::Deferred {
                blob: 1,
                key: format!("G+LongReceiverName.M{i}"),
                data: b"LongResultName\0".to_vec(),
            },
        )?;
    }
    writer.flush(&db)?;
    assert_eq!(
        db.query_row(
            "SELECT data FROM deferred WHERE symbol='G+LongReceiverName.M0'",
            [],
            |r| r.get::<_, Vec<u8>>(0)
        )?,
        b"LongResultName\0"
    );
    Ok(())
}

#[test]
fn record_formats_share_promotion_and_keep_each_others_ids_live() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(include_str!("../schema.sql"))?;
    // Two occurrences per format are too few to promote this name alone.
    let name = "CrossLanguageReceiverName";
    let mut writer = Writer::default();
    for i in 0..2 {
        writer.store(
            &db,
            Link::ScopeSite {
                intern: true,
                blob: 1,
                symbol: format!("{name}.use{i}"),
                def: true,
                source: String::new(),
                lines: vec![1],
            },
        )?;
        writer.store(
            &db,
            Link::Deferred {
                blob: 2,
                key: format!("G+{name}.Use{i}"),
                data: vec![0],
            },
        )?;
    }
    writer.flush(&db)?;
    let id = lookup(&db, name)?.unwrap();
    let key = site_alternate(&db, &format!("{name}.use0"))?.unwrap();
    assert_eq!(&key[..3], &reference(id));
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM ts_scopes WHERE symbol=?",
            [key],
            |r| r.get::<_, usize>(0)
        )?,
        1
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM deferred WHERE symbol=?",
            [format!("G#{id}.Use1")],
            |r| r.get::<_, usize>(0)
        )?,
        1
    );
    db.execute("DELETE FROM deferred", [])?;
    gc(&db)?;
    assert_eq!(lookup(&db, name)?, Some(id));
    db.execute("DELETE FROM ts_scopes", [])?;
    gc(&db)?;
    assert_eq!(lookup(&db, name)?, None);
    Ok(())
}
